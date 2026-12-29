//! One shape for every answer that is an error, whichever layer it comes from.

use std::{collections::BTreeMap, time::Duration};

use axum::{
    Json,
    extract::{FromRequest, FromRequestParts, MatchedPath, Path, Request},
    http::{HeaderValue, Method, StatusCode, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use emaigrator_core::JobStatus;
use emaigrator_engine::{StoreError, sql_state};
use serde::{
    Deserialize, Serialize,
    de::{DeserializeOwned, IntoDeserializer, value},
};
use tokio::time::timeout;
use tracing::Instrument;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{session::Session, wire::ApiErrorBody};

/// For a whole JSON body, not for each piece of it.
const BODY_TIME: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[schema(as = ErrorCode)]
pub enum Code {
    ValidationFailed,
    InvalidJson,
    InvalidCsv,
    InvalidSide,
    InvalidFormat,
    Unauthenticated,
    InvalidCredentials,
    RegistrationClosed,
    Forbidden,
    NotFound,
    InvalidState,
    DataDeleted,
    ConnectionNotTested,
    NoMailboxes,
    PlanChanged,
    UnresolvedIssues,
    EmailTaken,
    OwnAccount,
    TooLarge,
    RateLimited,
    Internal,
}

impl Code {
    fn status(self) -> StatusCode {
        match self {
            Self::ValidationFailed
            | Self::InvalidJson
            | Self::InvalidCsv
            | Self::InvalidSide
            | Self::InvalidFormat => StatusCode::BAD_REQUEST,
            Self::Unauthenticated | Self::InvalidCredentials => StatusCode::UNAUTHORIZED,
            Self::RegistrationClosed | Self::Forbidden => StatusCode::FORBIDDEN,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::InvalidState
            | Self::DataDeleted
            | Self::ConnectionNotTested
            | Self::NoMailboxes
            | Self::PlanChanged
            | Self::UnresolvedIssues
            | Self::EmailTaken
            | Self::OwnAccount => StatusCode::CONFLICT,
            Self::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// For an answer that no code of ours made.
    fn of(status: StatusCode) -> Self {
        match status {
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => Self::NotFound,
            StatusCode::PAYLOAD_TOO_LARGE => Self::TooLarge,
            status if status.is_client_error() => Self::ValidationFailed,
            _ => Self::Internal,
        }
    }

    /// For people. A handler that knows more sets its own text.
    fn text(self) -> &'static str {
        match self {
            Self::ValidationFailed => "Check the highlighted fields.",
            Self::InvalidJson => "The request does not have the form that the server expects.",
            Self::InvalidCsv => "The file has mistakes. Correct it, then choose it again.",
            Self::InvalidSide => "The side of a connection is from or to.",
            Self::InvalidFormat => "The format of a report is csv or pdf.",
            Self::Unauthenticated => "Sign in first.",
            Self::InvalidCredentials => "The email address or the password is wrong.",
            Self::RegistrationClosed => "Registration is closed. Ask an admin for an invite link.",
            Self::Forbidden => "This request is not allowed.",
            Self::NotFound => "There is nothing at this address.",
            Self::InvalidState => "This is not possible at this point of the migration.",
            Self::DataDeleted => "The records of this migration were deleted. Start a new one.",
            // The store has one code for both.
            Self::ConnectionNotTested => {
                "A connection must be tested again, or its password typed again. Passwords are deleted \
                 when a run ends, and after 30 days in a job that waits. After a change of the \
                 master key they open again only with the old key."
            }
            Self::NoMailboxes => "Choose at least one mailbox first.",
            Self::PlanChanged => {
                "The folders were scanned again after you opened this page. Look at the new result, then start."
            }
            Self::UnresolvedIssues => "Choose an action for every problem first.",
            Self::EmailTaken => "This email address is already in use.",
            Self::OwnAccount => {
                "This is your own account. Another admin can remove it or take its admin right."
            }
            Self::TooLarge => "The request is too large.",
            Self::RateLimited => "Too many tries. Wait a moment, then try again.",
            Self::Internal => {
                "Something went wrong on the server. If it happens again, report it with the trace id under Technical details."
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct ApiError {
    pub code: Code,
    pub message: String,
    pub fields: BTreeMap<String, Vec<String>>,
    /// With `InvalidState`.
    pub job: Option<JobStatus>,
    pub retry_after: Option<Duration>,
}

impl ApiError {
    pub fn new(code: Code) -> Self {
        Self {
            code,
            message: code.text().to_owned(),
            fields: BTreeMap::new(),
            job: None,
            retry_after: None,
        }
    }

    /// `VALIDATION_FAILED` for one field. `name` as in the JSON.
    pub fn field(name: &str, text: impl Into<String>) -> Self {
        let fields = BTreeMap::from([(name.to_owned(), vec![text.into()])]);
        Self {
            fields,
            ..Self::new(Code::ValidationFailed)
        }
    }
}

/// Without a body: `answer` writes it, because only that knows the trace id.
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = self.code.status().into_response();
        if let Some(wait) = self.retry_after {
            let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
        }
        response.extensions_mut().insert(self);
        response
    }
}

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        let code = match &error {
            StoreError::NotFound => Code::NotFound,
            StoreError::InvalidState(status) => {
                return Self {
                    job: Some(*status),
                    ..Self::new(Code::InvalidState)
                };
            }
            // A code that only a start or `/health` can meet is none of ours.
            StoreError::NotReady(name) => {
                let name = IntoDeserializer::<value::Error>::into_deserializer(*name);
                Code::deserialize(name).unwrap_or(Code::Internal)
            }
            StoreError::Database(_) | StoreError::Secret(_) => Code::Internal,
        };
        if code == Code::Internal {
            // The cause. `answer` logs the answer.
            tracing::error!(code = sql_state(&error), "a request failed: {error}");
        }
        if matches!(error, StoreError::Secret(_)) {
            return Self {
                message: "The key service did not work, so nothing was saved. Try again in a few minutes. If it happens again, the reason is in the log of the program.".to_owned(),
                ..Self::new(code)
            };
        }
        Self::new(code)
    }
}

/// Any other word is a method too, whatever its length. The log and the trace export call it `OTHER`.
const METHODS: [Method; 9] = [
    Method::GET,
    Method::HEAD,
    Method::OPTIONS,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::TRACE,
    Method::CONNECT,
];

/// The outermost layer. Gives the request its trace id, and writes the body of every error.
pub(crate) async fn answer(request: Request, next: Next) -> Response {
    let trace_id = format!("{:016x}", getrandom::u64().unwrap_or_default());
    // Not the address: what somebody asks for can hold a mailbox name or a code.
    let route = request.extensions().get().map(MatchedPath::as_str);
    let known = METHODS.iter().find(|known| *known == request.method());
    let method = known.map_or("OTHER", Method::as_str);
    let span = tracing::info_span!("request", trace_id, method, route);
    let answered = next.run(request).instrument(span.clone()).await;
    let (mut parts, mut body) = answered.into_parts();
    // For the log. The one that goes out can be another.
    let status = parts.status.as_u16();
    if parts.status.is_client_error() || parts.status.is_server_error() {
        let error = parts.extensions.remove::<ApiError>().unwrap_or_else(|| {
            let error = ApiError::new(Code::of(parts.status));
            parts.status = error.code.status();
            error
        });
        if parts.status.is_server_error() {
            tracing::error!(parent: &span, status, "the answer is an error");
        }
        let text = Json(ApiErrorBody {
            code: error.code,
            message: error.message,
            trace_id: trace_id.clone(),
            fields: error.fields,
            status: error.job,
        });
        let (json, text) = text.into_response().into_parts();
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.extend(json.headers);
        body = text;
    }
    if let Ok(trace_id) = HeaderValue::try_from(trace_id) {
        parts.headers.insert("x-trace-id", trace_id);
    }
    Response::from_parts(parts, body)
}

/// A JSON body. The refusals of `axum` have statuses of their own and repeat pieces of the input.
pub struct ApiJson<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned + Send> FromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(mut request: Request, state: &S) -> Result<Self, ApiError> {
        let session = request.extensions_mut().remove::<Session>();
        let read = match timeout(BODY_TIME, Json::from_request(request, state)).await {
            Ok(Ok(Json(body))) => Ok(Self(body)),
            Ok(Err(refused)) if refused.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                Err(ApiError::new(Code::TooLarge))
            }
            Ok(Err(_)) => Err(ApiError::new(Code::InvalidJson)),
            Err(_) => Err(ApiError {
                message: "The request took too long to arrive.".to_owned(),
                ..ApiError::new(Code::InvalidJson)
            }),
        }?;
        Session::is_open(session).await?;
        Ok(read)
    }
}

/// The part `{id}` of a path, also when the path has other parts.
pub struct JobId(pub Uuid);

impl<S: Send + Sync> FromRequestParts<S> for JobId {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        #[derive(Deserialize)]
        struct Named {
            id: Uuid,
        }
        match Path::from_request_parts(parts, state).await {
            Ok(Path(Named { id })) => Ok(Self(id)),
            Err(_) => Err(ApiError::new(Code::NotFound)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
    };

    use axum::{
        Router,
        body::{Body, to_bytes},
        extract::DefaultBodyLimit,
        http::{HeaderMap, header::CONTENT_TYPE},
        routing::{any, get, post, put},
    };
    use emaigrator_engine::SecretError;
    use futures_util::stream;
    use serde_json::{Value, json};
    use tokio::time::{Instant, sleep};
    use tower::ServiceExt;
    use utoipa::PartialSchema;

    use super::*;
    use crate::{
        router::layers,
        wire::{ApproveRequest, LoginRequest, ScopeRequest},
    };

    const JSON: Option<&str> = Some("application/json");

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);

    impl Write for Log {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The layers of the whole server around a few small routes. What a request holds, and what an error
    /// knows, is marked with `hunter2`, and may come back in no answer and no line of the log.
    async fn ask(
        method: Method,
        path: &str,
        kind: Option<&str>,
        body: Body,
    ) -> (u16, HeaderMap, Value) {
        async fn takes<T>(_: ApiJson<T>) {}
        async fn limited() -> ApiError {
            ApiError {
                retry_after: Some(Duration::from_millis(1_200)),
                ..ApiError::new(Code::RateLimited)
            }
        }
        let routes = Router::new()
            .route("/login", post(takes::<LoginRequest>))
            .route("/approve", post(takes::<ApproveRequest>))
            .route("/scope", put(takes::<ScopeRequest>))
            .route("/x/{id}", get(async |JobId(id)| id.to_string()))
            .route("/x/{id}/{side}", get(async |JobId(id)| id.to_string()))
            .route("/panic", get(async || -> () { panic!("hunter2") }))
            .route(
                "/teapot",
                get(async || (StatusCode::IM_A_TEAPOT, "hunter2")),
            )
            .route(
                "/gateway",
                get(async || (StatusCode::BAD_GATEWAY, "hunter2")),
            )
            .route(
                "/field",
                get(async || ApiError::field("password", "Too short.")),
            )
            .route("/limited", get(limited))
            .route(
                "/code/{code}",
                get(async |Path(code): Path<Code>| ApiError::new(code)),
            )
            .route("/any", any(async || StatusCode::INTERNAL_SERVER_ERROR))
            .route(
                "/store",
                get(async || {
                    let secret = SecretError::Config("hunter2".into());
                    ApiError::from(StoreError::Secret(secret))
                }),
            )
            .route(
                "/state",
                get(async || ApiError::from(StoreError::InvalidState(JobStatus::Running))),
            )
            .route(
                "/file",
                post(async |_: String| ()).layer(DefaultBodyLimit::max(2 << 20)),
            );
        let settings = json!({ "database": { "url": "postgres://localhost/none" }, "secrets": {} });
        let settings = serde_json::from_value(settings).unwrap();
        // What the log has to name, whatever goes out.
        let status = if path == "/gateway" { 502 } else { 500 };
        let known = method.as_str() != "hunter2";
        let name = if known { method.as_str() } else { "OTHER" };
        let named = [format!("method=\"{name}\""), format!(" status={status}")];
        let mut request = Request::builder().method(method).uri(path);
        if let Some(kind) = kind {
            request = request.header(CONTENT_TYPE, kind);
        }
        let request = request.body(body).unwrap();
        let log = Log::default();
        let writer = log.clone();
        let lines = tracing_subscriber::fmt().with_writer(move || writer.clone());
        let caught = tracing::subscriber::set_default(lines.finish());
        let answer = layers(routes, &settings).oneshot(request).await.unwrap();
        drop(caught);
        let (parts, body) = answer.into_parts();
        let text = to_bytes(body, usize::MAX).await.unwrap();
        assert!(!text.windows(7).any(|part| part == b"hunter2"));
        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(!log.contains("hunter2"), "{log}");
        assert_eq!(
            log.contains("a request failed: secret store"),
            path == "/store"
        );
        // The caller is asked to report the trace id, so there is something to find.
        let trace = parts.headers["x-trace-id"].to_str().unwrap();
        let errors = log.lines().filter(|line| line.contains("ERROR"));
        let own = errors
            .filter(|line| line.contains(trace) && named.iter().all(|part| line.contains(part)));
        let failed = usize::from(parts.status.is_server_error());
        assert_eq!(own.count(), failed, "{path}: {log}");
        let value = serde_json::from_slice(&text).unwrap_or_default();
        (parts.status.as_u16(), parts.headers, value)
    }

    fn has_the_shape((status, headers, body): &(u16, HeaderMap, Value), expected: u16, code: &str) {
        assert_eq!((*status, &body["code"]), (expected, &json!(code)), "{body}");
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(headers["x-trace-id"], *body["traceId"].as_str().unwrap());
        assert_eq!(headers["x-frame-options"], "DENY");
        assert_ne!(body["message"].as_str().unwrap(), "");
    }

    #[tokio::test]
    async fn api_new_13_bad_bodies_are_400_not_500() {
        let null = r#"{"email":null,"password":"hunter2"}"#;
        let good = r#"{"email":"a@example.com","password":"hunter2"}"#;
        for (method, path, kind, body) in [
            (Method::POST, "/login", JSON, null),
            (Method::POST, "/approve", JSON, "{}"),
            (Method::PUT, "/scope", JSON, r#"{"isBatch":"#),
            (Method::POST, "/login", None, good),
            (Method::POST, "/login", Some("text/plain"), good),
            (Method::POST, "/login", JSON, ""),
            (
                Method::POST,
                "/login",
                JSON,
                r#"{"email":"a@example.com","password":"p","hunter2":1}"#,
            ),
            (
                Method::PUT,
                "/scope",
                JSON,
                r#"{"isBatch":false,"pairs":[],"excludeFoldesr":[["hunter2"]]}"#,
            ),
            (
                Method::POST,
                "/login",
                JSON,
                r#"{"email":"a","email":"b","password":"hunter2"}"#,
            ),
        ] {
            let answer = ask(method, path, kind, Body::from(body)).await;
            has_the_shape(&answer, 400, "INVALID_JSON");
        }
        for kind in ["application/json", "application/json; charset=utf-8"] {
            let (status, ..) = ask(Method::POST, "/login", Some(kind), Body::from(good)).await;
            assert_eq!(status, 200);
        }
    }

    #[tokio::test]
    async fn a_body_over_the_limit_is_413() {
        const LIMIT: usize = 1024 * 1024;
        // Spaces are JSON too, so only the size is wrong.
        let body = |length: usize| {
            let mut text = br#"{"email":"a@example.com","password":"p"}"#.to_vec();
            text.resize(length, b' ');
            text
        };
        let chunked = |text: Vec<u8>| {
            let parts: Vec<_> = text.chunks(100_000).map(<[u8]>::to_vec).collect();
            Body::from_stream(stream::iter(parts.into_iter().map(Ok::<_, std::io::Error>)))
        };
        for over in [Body::from(body(LIMIT + 1)), chunked(body(LIMIT + 1))] {
            let answer = ask(Method::POST, "/login", JSON, over).await;
            has_the_shape(&answer, 413, "TOO_LARGE");
        }
        for fits in [Body::from(body(LIMIT)), chunked(body(LIMIT))] {
            assert_eq!(ask(Method::POST, "/login", JSON, fits).await.0, 200);
        }
        // A route may have a limit of its own, and that of `axum` is no error of ours.
        let answer = ask(Method::POST, "/file", None, Body::from(body(LIMIT + 1))).await;
        assert_eq!(answer.0, 200);
        let answer = ask(Method::POST, "/file", None, Body::from(body(2 * LIMIT + 1))).await;
        has_the_shape(&answer, 413, "TOO_LARGE");
    }

    #[tokio::test]
    async fn an_id_that_is_no_uuid_is_404() {
        for path in ["/x/nope", "/x/%ff", "/x/nope/from", "/x/1"] {
            let answer = ask(Method::GET, path, None, Body::empty()).await;
            has_the_shape(&answer, 404, "NOT_FOUND");
        }
        let id = "0193e7a0-0000-7000-8000-000000000001";
        for path in [format!("/x/{id}"), format!("/x/{id}/from")] {
            assert_eq!(ask(Method::GET, &path, None, Body::empty()).await.0, 200);
        }
    }

    #[tokio::test]
    async fn every_layer_ends_in_the_one_shape() {
        for (path, status, code) in [
            ("/panic", 500, "INTERNAL"),
            ("/gateway", 500, "INTERNAL"),
            ("/store", 500, "INTERNAL"),
            ("/teapot", 400, "VALIDATION_FAILED"),
            ("/login", 404, "NOT_FOUND"),
            ("/nope", 404, "NOT_FOUND"),
        ] {
            let answer = ask(Method::GET, path, None, Body::empty()).await;
            has_the_shape(&answer, status, code);
        }
        let method = Method::from_bytes(b"hunter2").unwrap();
        let answer = ask(method, "/any", None, Body::empty()).await;
        has_the_shape(&answer, 500, "INTERNAL");
        assert_eq!(
            answer.2["message"],
            "Something went wrong on the server. If it happens again, report it with the trace id under Technical details."
        );
        for method in "GET HEAD OPTIONS POST PUT PATCH DELETE TRACE CONNECT".split(' ') {
            let method = Method::from_bytes(method.as_bytes()).unwrap();
            assert_eq!(ask(method, "/any", None, Body::empty()).await.0, 500);
        }

        let field = ask(Method::GET, "/field", None, Body::empty()).await;
        has_the_shape(&field, 400, "VALIDATION_FAILED");
        assert_eq!(field.2["fields"], json!({ "password": ["Too short."] }));
        assert!(field.2.get("status").is_none());

        let state = ask(Method::GET, "/state", None, Body::empty()).await;
        has_the_shape(&state, 409, "INVALID_STATE");
        assert_eq!(state.2["status"], "Running");
        assert!(state.2.get("fields").is_none());

        let limited = ask(Method::GET, "/limited", None, Body::empty()).await;
        has_the_shape(&limited, 429, "RATE_LIMITED");
        // Rounded up: a caller that comes back after it is not refused again.
        assert_eq!(limited.1["retry-after"], "2");
    }

    #[tokio::test]
    async fn every_code_has_the_status_of_the_contract() {
        let table = [
            (400, "VALIDATION_FAILED"),
            (400, "INVALID_JSON"),
            (400, "INVALID_CSV"),
            (400, "INVALID_SIDE"),
            (400, "INVALID_FORMAT"),
            (401, "UNAUTHENTICATED"),
            (401, "INVALID_CREDENTIALS"),
            (403, "REGISTRATION_CLOSED"),
            (403, "FORBIDDEN"),
            (404, "NOT_FOUND"),
            (409, "INVALID_STATE"),
            (409, "DATA_DELETED"),
            (409, "CONNECTION_NOT_TESTED"),
            (409, "NO_MAILBOXES"),
            (409, "PLAN_CHANGED"),
            (409, "UNRESOLVED_ISSUES"),
            (409, "EMAIL_TAKEN"),
            (409, "OWN_ACCOUNT"),
            (413, "TOO_LARGE"),
            (429, "RATE_LIMITED"),
            (500, "INTERNAL"),
        ];
        for (status, code) in table {
            let answer = ask(Method::GET, &format!("/code/{code}"), None, Body::empty()).await;
            has_the_shape(&answer, status, code);
        }
        // A new code needs a line above.
        let all = serde_json::to_value(Code::schema()).unwrap();
        assert_eq!(all["enum"], json!(table.map(|(_, code)| code)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_that_does_not_end_is_refused_after_30_s() {
        let drops = stream::unfold((), async |()| {
            sleep(Duration::from_secs(2)).await;
            Some((Ok::<_, io::Error>(" "), ()))
        });
        let since = Instant::now();
        let answer = ask(Method::POST, "/login", JSON, Body::from_stream(drops)).await;
        assert_eq!(since.elapsed().as_secs(), 30);
        has_the_shape(&answer, 400, "INVALID_JSON");
        assert_eq!(answer.2["message"], "The request took too long to arrive.");
    }

    #[test]
    fn an_error_of_the_store_has_the_code_of_its_name() {
        // Every name that the engine uses, and the two that no request can meet.
        for (name, code) in [
            ("CONNECTION_NOT_TESTED", Code::ConnectionNotTested),
            ("DATA_DELETED", Code::DataDeleted),
            ("NO_MAILBOXES", Code::NoMailboxes),
            ("PLAN_CHANGED", Code::PlanChanged),
            ("UNRESOLVED_ISSUES", Code::UnresolvedIssues),
            ("VALIDATION_FAILED", Code::ValidationFailed),
            ("EMAIL_TAKEN", Code::EmailTaken),
            ("FORBIDDEN", Code::Forbidden),
            ("OWN_ACCOUNT", Code::OwnAccount),
            ("DOTNET_DATABASE", Code::Internal),
            ("SCHEMA_OUT_OF_DATE", Code::Internal),
        ] {
            assert_eq!(
                ApiError::from(StoreError::NotReady(name)).code,
                code,
                "{name}"
            );
        }
        assert_eq!(ApiError::from(StoreError::NotFound).code, Code::NotFound);
        let secret = ApiError::from(StoreError::Secret(SecretError::Config("hunter2".into())));
        assert_eq!(secret.code, Code::Internal);
        assert!(!secret.message.contains("hunter2"));
        assert!(secret.message.contains("key service"));
        let secret = ApiError::from(StoreError::Secret(SecretError::Unavailable));
        assert!(secret.message.contains("key service"));
        assert!(secret.message.contains("nothing was saved"));
    }
}
