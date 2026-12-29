//! A job before its first run: made, listed, set up and thrown away.
//! The store holds the rules. A route checks what the store cannot name, and gives each refusal its field.

use std::{collections::HashMap, time::Duration};

use axum::{
    Json,
    extract::{
        DefaultBodyLimit, FromRequest, FromRequestParts, Multipart, Path, Query, Request, State,
        multipart::MultipartError,
    },
    http::{
        StatusCode,
        header::{CONTENT_TYPE, LOCATION},
        request::Parts,
    },
    response::IntoResponse,
};
use emaigrator_connectors::{ConnectionSpec, FieldErrors, ProviderInfo, providers};
use emaigrator_core::{
    Access, Action, AuthMethod, FolderPath, JobStatus, ProviderId, Side, allowed_from,
};
use emaigrator_engine::{
    NewConnection, Page, Pair, Scope, StoreError, User,
    secrets::{keeps_secret, takes_new_secret},
};
use secrecy::ExposeSecret;
use serde::{
    Deserialize,
    de::{IntoDeserializer, value},
};
use time::{OffsetDateTime, UtcOffset};
use tokio::time::timeout;
use uuid::Uuid;

use crate::{
    AppState,
    error::{ApiError, ApiJson, Code, JobId},
    pairs_csv::{MOST_ERRORS, MOST_PAIRS, RawPair, check, read_csv},
    session::{Session, SignedIn},
    wire::{
        self, ApiErrorBody, ConnectionRequest, ConnectionTestResult, MailboxProgress, Migration,
        PageOf, ScopeForm, ScopeRequest, SetEndpointsRequest, SetModeRequest, SourceConnection,
    },
};

/// The largest file of an upload, and the largest JSON with pairs.
const FILE: usize = 5 * 1024 * 1024;
/// The largest part `scope` of an upload, which needs no pairs.
const SCOPE: usize = 1024 * 1024;
/// How much of an upload is read, kept or not.
const UPLOAD: usize = 10 * 1024 * 1024;
/// For a whole upload.
const UPLOAD_TIME: Duration = Duration::from_secs(120);
/// Of each list of folders. Every list of jobs sends them back.
const MOST_FOLDERS: usize = 1000;
const OTHER_SOURCE: &str = "The source connection has changed. Type the passwords again.";
/// In bytes, of both lists together.
const FOLDER_NAMES: usize = 64 * 1024;

pub(crate) type Shown = Result<Json<Migration>, ApiError>;

pub(crate) fn access(user: &User) -> Access {
    Access::Tenant(user.tenant)
}

pub(crate) async fn shown(app: &AppState, access: Access, id: Uuid) -> Shown {
    Ok(Json(app.store.view(access, id).await?.into()))
}

pub(crate) fn wrong_fields(fields: FieldErrors) -> ApiError {
    ApiError {
        fields,
        ..ApiError::new(Code::ValidationFailed)
    }
}

/// The part `{side}` of a path.
pub(crate) struct OneSide(Side);

impl<S: Send + Sync> FromRequestParts<S> for OneSide {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        #[derive(Deserialize)]
        struct Named {
            side: Side,
        }
        match Path::from_request_parts(parts, state).await {
            Ok(Path(Named { side })) => Ok(Self(side)),
            Err(_) => Err(ApiError::new(Code::InvalidSide)),
        }
    }
}

#[utoipa::path(post, path = "/api/v1/migrations", responses(
    (status = 201, body = Migration, headers(("Location" = String))), (status = 401, body = ApiErrorBody),
))]
pub(crate) async fn create(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
) -> Result<impl IntoResponse, ApiError> {
    let job = app.store.create_job(user.tenant, Some(user.id)).await?;
    let place = [(LOCATION, format!("/api/v1/migrations/{}", job.id))];
    let made = shown(&app, access(&user), job.id).await?;
    Ok((StatusCode::CREATED, place, made))
}

/// 100 without a `limit`.
pub(crate) fn page_limit(limit: Option<&str>, wrong: &mut impl FnMut(&str, &str)) -> u16 {
    match limit.map(str::parse) {
        None => 100,
        Some(Ok(limit @ 1..=500)) => limit,
        Some(_) => {
            wrong("limit", "Use a number from 1 to 500.");
            0
        }
    }
}

/// As text, so that a wrong one has a name.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListQuery {
    status: Option<String>,
    q: Option<String>,
    after: Option<String>,
    limit: Option<String>,
}

/// Newest first. `q` looks into the addresses of the mailboxes.
#[utoipa::path(get, path = "/api/v1/migrations", params(
    ("status" = Option<JobStatus>, Query), ("q" = Option<String>, Query), ("after" = Option<Uuid>, Query),
    ("limit" = Option<u16>, Query, minimum = 1, maximum = 500, description = "100 when it is left out"),
), responses(
    (status = 200, body = PageOf<Migration>), (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody),
))]
pub(crate) async fn list(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Json<PageOf<Migration>>, ApiError> {
    let mut fields = FieldErrors::new();
    let mut wrong = |name: &str, text: &str| {
        fields.insert(name.to_owned(), vec![text.to_owned()]);
    };
    let status = query.status.and_then(|text| {
        let text = IntoDeserializer::<value::Error>::into_deserializer(text);
        let status = JobStatus::deserialize(text).ok();
        if status.is_none() {
            wrong("status", "No migration has this status.");
        }
        status
    });
    let limit = page_limit(query.limit.as_deref(), &mut wrong);
    if query
        .after
        .as_deref()
        .is_some_and(|id| Uuid::parse_str(id).is_err())
    {
        wrong("after", "Use the nextAfter of the page before.");
    }
    if query.q.as_deref().is_some_and(|text| text.contains('\0')) {
        wrong("q", "No address holds a NUL character.");
    }
    if !fields.is_empty() {
        return Err(wrong_fields(fields));
    }
    let page = Page {
        after: query.after,
        limit: Some(limit),
    };
    let (access, search) = (access(&user), query.q.as_deref());
    let views = app.store.views(access, status, search, page).await?;
    let full = views.len() == usize::from(limit);
    let last = views
        .last()
        .filter(|_| full)
        .map(|view| view.job.id.to_string());
    Ok(Json(PageOf {
        items: views.into_iter().map(Into::into).collect(),
        next_after: last,
    }))
}

#[utoipa::path(get, path = "/api/v1/migrations/{id}", params(("id" = Uuid, Path)), responses(
    (status = 200, body = Migration), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
))]
pub(crate) async fn show(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Shown {
    shown(&app, access(&user), id).await
}

/// A draft goes with all its rows. A job that has begun is cancelled.
#[utoipa::path(delete, path = "/api/v1/migrations/{id}", params(("id" = Uuid, Path)), responses(
    (status = 204), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
    (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn discard(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Result<StatusCode, ApiError> {
    app.store.discard(access(&user), id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(patch, path = "/api/v1/migrations/{id}/endpoints", params(("id" = Uuid, Path)),
    request_body = SetEndpointsRequest, responses(
    (status = 200, body = Migration), (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody),
    (status = 404, body = ApiErrorBody), (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn set_endpoints(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
    ApiJson(body): ApiJson<SetEndpointsRequest>,
) -> Shown {
    let fits = |id: ProviderId, side: fn(&ProviderInfo) -> bool| {
        providers().iter().any(|info| info.id == id && side(info))
    };
    let mut fields = FieldErrors::new();
    if !fits(body.from, |info| info.can_be_source) {
        let text = "Mail cannot be copied from this provider yet.";
        fields.insert("from".to_owned(), vec![text.to_owned()]);
    }
    if !fits(body.to, |info| info.can_be_destination) {
        let text = "Mail cannot be copied to this provider yet.";
        fields.insert("to".to_owned(), vec![text.to_owned()]);
    }
    if !fields.is_empty() {
        return Err(wrong_fields(fields));
    }
    let access = access(&user);
    app.store
        .set_providers(access, id, body.from, body.to)
        .await?;
    shown(&app, access, id).await
}

#[utoipa::path(patch, path = "/api/v1/migrations/{id}/mode", params(("id" = Uuid, Path)),
    request_body = SetModeRequest, responses(
    (status = 200, body = Migration), (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody),
    (status = 404, body = ApiErrorBody), (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn set_mode(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
    ApiJson(body): ApiJson<SetModeRequest>,
) -> Shown {
    let access = access(&user);
    app.store.set_mode(access, id, body.mode).await?;
    shown(&app, access, id).await
}

/// Without a `secret` the stored one stays, as long as provider, method, host and account are the same.
/// A finished job takes only a new secret, for exactly the connection that it has.
#[utoipa::path(put, path = "/api/v1/migrations/{id}/connection/{side}", params(("id" = Uuid, Path), ("side" = Side, Path)),
    request_body = ConnectionRequest, responses(
    (status = 200, body = Migration), (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody),
    (status = 404, body = ApiErrorBody), (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn set_connection(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
    OneSide(side): OneSide,
    ApiJson(body): ApiJson<ConnectionRequest>,
) -> Shown {
    let access = access(&user);
    let job = app.store.job(access, id).await?;
    let (name, provider) = match side {
        Side::From => ("from", job.from),
        Side::To => ("to", job.to),
    };
    let provider = provider.ok_or_else(|| ApiError::field(name, "Choose the provider first."))?;
    let auth = body.auth;
    let spec = ConnectionSpec::parse(provider, auth, &body.settings).map_err(wrong_fields)?;
    let secret = body.secret.filter(|text| !text.expose_secret().is_empty());
    let needed = || {
        let text = "Type the password or secret. A saved one is used only for the same server and account.";
        ApiError::field("secret", text)
    };
    let connection = NewConnection {
        side,
        auth,
        spec: spec.clone(),
        secret: secret.clone(),
    };
    match app.store.set_connection(access, id, connection).await {
        Ok(_) => {}
        Err(StoreError::NotReady("VALIDATION_FAILED")) if secret.is_none() => return Err(needed()),
        Err(StoreError::InvalidState(status)) => {
            // The connection of a finished job never changes, so this read cannot be out of date.
            let view = app.store.view(access, id).await?;
            takes_new_secret(&view.job)?;
            let mut stored = view.connections.iter();
            let same = stored.any(|old| old.side == side && old.auth == auth && old.spec == spec);
            if !same {
                return Err(StoreError::InvalidState(status).into());
            }
            let secret = secret.ok_or_else(needed)?;
            app.store
                .renew_secret(access, id, side, None, secret)
                .await?;
        }
        Err(error) => return Err(error.into()),
    }
    shown(&app, access, id).await
}

/// Signs in with the saved connection. A refusal of the mail server is an answer too.
#[utoipa::path(post, path = "/api/v1/migrations/{id}/connection/{side}/test", params(("id" = Uuid, Path), ("side" = Side, Path)),
    responses(
    (status = 200, body = ConnectionTestResult), (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody),
    (status = 404, body = ApiErrorBody), (status = 409, body = ApiErrorBody),
))]
pub(crate) async fn test_connection(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
    OneSide(side): OneSide,
) -> Result<Json<ConnectionTestResult>, ApiError> {
    let tested = app.engine.test_connection(access(&user), id, side).await;
    let tested = tested.map_err(|error| match error {
        StoreError::NotReady("CONNECTION_NOT_TESTED") => ApiError {
            message: "Save this connection first.".to_owned(),
            ..ApiError::new(Code::NotFound)
        },
        error => error.into(),
    })?;
    Ok(Json(match tested {
        Ok(probe) => ConnectionTestResult {
            ok: true,
            folder_count: probe.folders,
            message_count: probe.messages,
            error: None,
        },
        Err(code) => ConnectionTestResult {
            ok: false,
            folder_count: 0,
            message_count: None,
            error: Some(wire::explained(&code)),
        },
    }))
}

#[utoipa::path(get, path = "/api/v1/migrations/{id}/mailboxes", params(("id" = Uuid, Path)), responses(
    (status = 200, body = [MailboxProgress]), (status = 401, body = ApiErrorBody), (status = 404, body = ApiErrorBody),
))]
pub(crate) async fn mailboxes(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
) -> Result<Json<Vec<MailboxProgress>>, ApiError> {
    let access = access(&user);
    let own = app.store.own_secrets(access, id).await?;
    let all = app.store.mailboxes(access, id).await?;
    let shown = all.iter().map(|row| MailboxProgress {
        has_secret: Some(own.contains(&row.id)),
        ..wire::mailbox(row)
    });
    Ok(Json(shown.collect()))
}

/// The body of `PUT scope`: JSON, or a form with a file.
pub(crate) enum ScopeBody {
    Json(ScopeRequest),
    Csv {
        file: Vec<u8>,
        scope: Option<ScopeRequest>,
    },
}

impl ScopeBody {
    /// The pairs with their rows, and the code of a mistake in them.
    fn parts(self) -> (ScopeRequest, Result<Vec<RawPair>, Vec<String>>, Code) {
        match self {
            Self::Json(mut scope) => {
                let pairs = std::mem::take(&mut scope.pairs);
                let pairs = (1..).zip(pairs).map(|(row, pair)| RawPair {
                    row,
                    source: pair.source_mailbox,
                    dest: pair.dest_mailbox,
                    secret: Some(pair.source_secret.unwrap_or_default()),
                });
                (scope, Ok(pairs.collect()), Code::ValidationFailed)
            }
            Self::Csv { file, scope } => {
                let scope = ScopeRequest {
                    is_batch: true,
                    ..scope.unwrap_or_default()
                };
                (scope, read_csv(&file), Code::InvalidCsv)
            }
        }
    }
}

/// What came of a form so far.
#[derive(Default)]
struct Form {
    file: Option<Vec<u8>>,
    scope: Option<Vec<u8>>,
    /// A part was over its limit. The rest is still read: a client that is cut off while it sends may never see the answer.
    too_large: bool,
    /// Another part, or one that came twice.
    strange: bool,
}

impl Form {
    async fn read(&mut self, mut form: Multipart) -> Result<(), MultipartError> {
        while let Some(mut part) = form.next_field().await? {
            let (place, limit) = match part.name() {
                Some("file") => (&mut self.file, FILE),
                Some("scope") => (&mut self.scope, SCOPE),
                _ => {
                    self.strange = true;
                    continue;
                }
            };
            self.strange |= place.is_some();
            let kept = place.insert(Vec::new());
            while let Some(piece) = part.chunk().await? {
                if kept.len() + piece.len() > limit {
                    self.too_large = true;
                    *kept = Vec::new();
                }
                if !self.too_large {
                    kept.extend_from_slice(&piece);
                }
            }
        }
        Ok(())
    }
}

fn no_file(message: &str) -> ApiError {
    ApiError {
        message: message.to_owned(),
        ..ApiError::new(Code::InvalidCsv)
    }
}

impl<S: Send + Sync> FromRequest<S> for ScopeBody {
    type Rejection = ApiError;

    async fn from_request(mut request: Request, state: &S) -> Result<Self, ApiError> {
        const FORM: &str = "Send a form with one part file, and at most one part scope.";
        let kind = request.headers().get(CONTENT_TYPE);
        let kind = kind.and_then(|kind| kind.to_str().ok()?.split(';').next());
        if !kind.is_some_and(|kind| kind.trim().eq_ignore_ascii_case("multipart/form-data")) {
            DefaultBodyLimit::max(FILE).apply(&mut request);
            let ApiJson(scope) = ApiJson::from_request(request, state).await?;
            return Ok(Self::Json(scope));
        }
        DefaultBodyLimit::max(UPLOAD).apply(&mut request);
        let session = request.extensions_mut().remove::<Session>();
        let parts = Multipart::from_request(request, state).await;
        let parts = parts.map_err(|_| no_file(FORM))?;
        let mut form = Form::default();
        let ended = timeout(UPLOAD_TIME, form.read(parts)).await;
        let over = |error: &MultipartError| error.status() == StatusCode::PAYLOAD_TOO_LARGE;
        if form.too_large || matches!(&ended, Ok(Err(error)) if over(error)) {
            return Err(ApiError {
                message: "The upload is too large. A file may have 5 MiB.".to_owned(),
                ..ApiError::new(Code::TooLarge)
            });
        }
        match ended {
            Err(_) => return Err(no_file("The file took too long to arrive.")),
            Ok(Err(_)) => return Err(no_file(FORM)),
            Ok(Ok(())) if form.strange => return Err(no_file(FORM)),
            Ok(Ok(())) => {}
        }
        Session::is_open(session).await?;
        let file = form.file.ok_or_else(|| no_file(FORM))?;
        let scope = form.scope.map(|text| Json::from_bytes(&text));
        let scope = scope
            .transpose()
            .map_err(|_| ApiError::new(Code::InvalidJson))?;
        let scope = scope.map(|Json(scope)| scope);
        Ok(Self::Csv { file, scope })
    }
}

/// The mailboxes, and what of them is copied. Replaces the mailboxes that the job had.
/// A finished job takes only new passwords, for exactly the mailboxes that it has.
#[utoipa::path(put, path = "/api/v1/migrations/{id}/scope", params(("id" = Uuid, Path)),
    request_body(content((ScopeRequest = "application/json"), (ScopeForm = "multipart/form-data"))), responses(
    (status = 200, body = Migration), (status = 400, body = ApiErrorBody), (status = 401, body = ApiErrorBody),
    (status = 404, body = ApiErrorBody), (status = 409, body = ApiErrorBody), (status = 413, body = ApiErrorBody),
))]
pub(crate) async fn set_scope(
    SignedIn { user, .. }: SignedIn,
    State(app): State<AppState>,
    JobId(id): JobId,
    body: ScopeBody,
) -> Shown {
    let access = access(&user);
    let (scope, pairs, code) = body.parts();
    if pairs.as_ref().is_ok_and(|pairs| pairs.len() > MOST_PAIRS) {
        return Err(ApiError {
            message: "One migration takes at most 10,000 pairs of mailboxes.".to_owned(),
            ..ApiError::new(Code::TooLarge)
        });
    }
    let job = app.store.job(access, id).await?;
    let finished = allowed_from(Action::RenewSecret).contains(&job.status);
    let mut fields = FieldErrors::new();
    if !finished {
        fields = wrong_filters(&scope);
    }
    let rows = pairs
        .as_ref()
        .map(|pairs| pairs.iter().map(|pair| pair.row).collect::<Vec<_>>());
    let rows = rows.unwrap_or_default();
    let pairs = match pairs {
        Ok(pairs) if finished => check(pairs, None, None),
        Ok(pairs) if scope.is_batch && pairs.is_empty() => {
            Err(vec!["at least one mailbox pair is required".to_owned()])
        }
        Ok(pairs) if !scope.is_batch && pairs.len() > 1 => {
            Err(vec!["Only a batch takes more than one pair.".to_owned()])
        }
        Ok(pairs) => {
            let with_secret = app.store.accounts_with_secret(access, id).await?;
            let connections = app.store.view(access, id).await?.connections;
            let to = connections.iter().find(|one| one.side == Side::To);
            let to = to.filter(|to| to.auth.one_secret_per_mailbox());
            let only_dest = to.and_then(|to| to.spec.default_account());
            check(pairs, with_secret.as_deref(), only_dest)
        }
        Err(errors) => Err(errors),
    };
    let pairs = pairs.unwrap_or_else(|errors| {
        fields.insert("pairs".to_owned(), errors);
        Vec::new()
    });
    if !fields.is_empty() {
        let code = if fields.contains_key("pairs") {
            code
        } else {
            Code::ValidationFailed
        };
        return Err(ApiError {
            fields,
            ..ApiError::new(code)
        });
    }
    let typed_for = match scope.source_connection {
        None => None,
        Some(source) => typed_for(job.from, source)?,
    };
    if finished {
        let pairs = rows.into_iter().zip(pairs).collect();
        return renew_passwords(&app, access, id, pairs, typed_for, code).await;
    }
    // The store takes the accounts of the two connections.
    let without_pair = pairs.is_empty();
    let with_password = pairs.iter().any(|pair| pair.source_secret.is_some());
    let scope = Scope {
        is_batch: scope.is_batch,
        pairs,
        include: scope.include_folders,
        exclude: scope.exclude_folders,
        since: scope.since,
        before: scope.before,
        store_subjects: scope.store_subjects,
        keep_secrets_until: scope.keep_secrets_until,
        typed_for,
    };
    match app.store.set_scope(access, id, scope).await {
        Err(StoreError::NotReady("VALIDATION_FAILED")) if without_pair => {
            let text = "connect both the source and destination (with an account email) before setting scope";
            Err(ApiError::field("connection", text))
        }
        Err(StoreError::NotReady("VALIDATION_FAILED")) if with_password => {
            Err(ApiError::field("pairs", OTHER_SOURCE))
        }
        Err(error) => Err(error.into()),
        Ok(_) => shown(&app, access, id).await,
    }
}

/// `PUT scope` of a finished job. `pairs`: with the row of each. Nothing is stored before all of it is right.
async fn renew_passwords(
    app: &AppState,
    access: Access,
    id: Uuid,
    pairs: Vec<(u64, Pair)>,
    typed_for: Option<(ConnectionSpec, AuthMethod)>,
    code: Code,
) -> Shown {
    // The connection and the mailboxes of a finished job never change, so these reads cannot be out of date.
    let view = app.store.view(access, id).await?;
    if pairs.iter().all(|(_, pair)| pair.source_secret.is_none()) {
        return Err(StoreError::InvalidState(view.job.status).into());
    }
    let own: HashMap<_, _> = (app.store.mailboxes(access, id).await?.into_iter())
        .map(|own| (own.source.as_str().to_ascii_lowercase(), own.dest))
        .collect();
    let strange = pairs.iter().filter_map(|(row, Pair { source, dest, .. })| {
        let (source, dest) = (source.as_str(), dest.as_str());
        match own.get(&source.to_ascii_lowercase()) {
            None => Some(format!(
                "'{source}' is not a mailbox of this migration at row {row}."
            )),
            Some(own) if !own.as_str().eq_ignore_ascii_case(dest) => Some(format!(
                "'{source}' has another destination in this migration at row {row}."
            )),
            Some(_) => None,
        }
    });
    let strange: Vec<_> = strange.take(MOST_ERRORS).collect();
    if !strange.is_empty() {
        return Err(ApiError {
            fields: [("pairs".to_owned(), strange)].into(),
            ..ApiError::new(code)
        });
    }
    let source = view.connections.iter().find(|one| one.side == Side::From);
    let same = source.zip(typed_for).is_some_and(|(stored, (spec, auth))| {
        keeps_secret((&stored.spec, stored.auth), (&spec, auth))
    });
    if !same {
        return Err(ApiError::field("pairs", OTHER_SOURCE));
    }
    let typed = pairs.into_iter().filter_map(|(_, pair)| {
        let secret = pair.source_secret?;
        Some((Side::From, Some(pair.source), secret))
    });
    app.store.renew_secrets(access, id, typed.collect()).await?;
    shown(app, access, id).await
}

/// The dates and the folders.
fn wrong_filters(scope: &ScopeRequest) -> FieldErrors {
    let mut fields = FieldErrors::new();
    let mut wrong = |name: &str, text: &str| {
        fields.insert(name.to_owned(), vec![text.to_owned()]);
    };
    for (name, at) in [("since", scope.since), ("before", scope.before)] {
        // Every answer shows it in UTC, where it can be of the year before or after.
        let year = |at: OffsetDateTime| {
            at.checked_to_offset(UtcOffset::UTC)
                .map(OffsetDateTime::year)
        };
        if at.is_some_and(|at| !year(at).is_some_and(|year| (1..=9998).contains(&year))) {
            wrong(name, "Use a year from 1 to 9998.");
        }
    }
    let range = scope.since.zip(scope.before);
    if range.is_some_and(|(since, before)| since >= before) {
        wrong("before", "Choose a time after “Only mail since”.");
    }
    let now = OffsetDateTime::now_utc();
    let fits = |until| until > now && until <= now + time::Duration::days(14);
    if scope.keep_secrets_until.is_some_and(|until| !fits(until)) {
        wrong("keepSecretsUntil", "Use a time within the next 14 days.");
    }
    let lists = [&scope.include_folders, &scope.exclude_folders];
    let names: [usize; 2] =
        lists.map(|paths| paths.iter().flat_map(|path| &path.0).map(String::len).sum());
    let over = |list: usize| lists[list].len() > MOST_FOLDERS || names[list] > FOLDER_NAMES;
    let (mut include, mut exclude) = (over(0), over(1));
    if !include && !exclude && names[0] + names[1] > FOLDER_NAMES {
        (include, exclude) = (names[1] == 0, names[1] > 0);
    }
    for (name, over) in [("includeFolders", include), ("excludeFolders", exclude)] {
        if over {
            wrong(
                name,
                "Use at most 1,000 folders, with 64 KiB of names together.",
            );
        }
    }
    // PostgreSQL takes no NUL.
    let bad = |name: &String| name.is_empty() || name.contains('\0');
    let bad = |path: &FolderPath| path.0.is_empty() || path.0.iter().any(bad);
    for (name, paths) in [
        ("includeFolders", &scope.include_folders),
        ("excludeFolders", &scope.exclude_folders),
    ] {
        if paths.iter().any(bad) {
            wrong(
                name,
                "A folder has an empty name, or one with a NUL character.",
            );
        }
    }
    fields
}

/// `None`: the job has another provider by now, so the passwords were typed for another connection.
fn typed_for(
    provider: Option<ProviderId>,
    source: SourceConnection,
) -> Result<Option<(ConnectionSpec, AuthMethod)>, ApiError> {
    let SourceConnection { auth, settings } = source;
    let Some(provider) = provider else {
        return Ok(None);
    };
    match ConnectionSpec::parse(provider, auth, &settings) {
        Ok(spec) => Ok(Some((spec, auth))),
        Err(fields) if fields.contains_key("auth") => Ok(None),
        Err(fields) => {
            let texts = fields
                .iter()
                .flat_map(|(key, texts)| texts.iter().map(move |text| format!("{key}: {text}")));
            let fields = [("sourceConnection".to_owned(), texts.collect())];
            Err(wrong_fields(fields.into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use axum::body::Body;
    use futures_util::stream;
    use tokio::time::{Instant, sleep};

    use super::*;

    const HEAD: &str = "--cut\r\nContent-Disposition: form-data; name=\"file\"\r\n\r\n";
    const END: &str = "\r\n--cut--\r\n";

    /// Sends the pieces, each after a wait, and then nothing more, without an end when `open`.
    async fn upload(
        pieces: Vec<Vec<u8>>,
        wait: Duration,
        open: bool,
    ) -> (Result<ScopeBody, ApiError>, u64) {
        let pieces = stream::unfold(pieces.into_iter(), move |mut pieces| async move {
            sleep(wait).await;
            match pieces.next() {
                Some(piece) => Some((Ok::<_, io::Error>(piece), pieces)),
                None if open => std::future::pending().await,
                None => None,
            }
        });
        let request = Request::builder().header(CONTENT_TYPE, "Multipart/Form-Data; boundary=cut");
        let request = request.body(Body::from_stream(pieces)).unwrap();
        let since = Instant::now();
        let read = ScopeBody::from_request(request, &()).await;
        (read, since.elapsed().as_secs())
    }

    fn pieces(size: usize, count: usize) -> Vec<Vec<u8>> {
        let mut all = vec![HEAD.into()];
        all.extend(std::iter::repeat_n(vec![b'n'; size], count));
        all
    }

    #[tokio::test(start_paused = true)]
    async fn an_upload_has_2_minutes() {
        let second = Duration::from_secs(1);
        let mut whole = pieces(10, 100);
        whole.push(END.into());
        let (read, took) = upload(whole, second, false).await;
        assert!(matches!(read, Ok(ScopeBody::Csv { file, scope: None }) if file.len() == 1000));
        assert_eq!(took, 102);

        // One byte now and then, or a stop: the whole has the limit, not each piece.
        for (sent, wait) in [(pieces(1, 500), second), (pieces(1, 1), Duration::ZERO)] {
            let (read, took) = upload(sent, wait, true).await;
            let error = read.err().unwrap();
            assert_eq!(took, 120);
            assert_eq!(error.code, Code::InvalidCsv);
            assert_eq!(error.message, "The file took too long to arrive.");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_upload_that_is_too_large_is_read_to_its_end_up_to_10_mib() {
        const MIB: usize = 1024 * 1024;
        let second = Duration::from_secs(1);
        let ended = |count| {
            let mut all = pieces(MIB, count);
            all.push(END.into());
            all
        };
        for (sent, open, expected) in [
            // To the end: 1 for the head, 9 for the file, 1 for the last line.
            (ended(9), false, 11),
            // The tenth is over, together with the head.
            (pieces(MIB, 100), true, 11),
            // It stops, and never ends.
            (pieces(MIB, 6), true, 120),
        ] {
            let (read, took) = upload(sent, second, open).await;
            assert_eq!(read.err().unwrap().code, Code::TooLarge);
            assert_eq!(took, expected);
        }
        let (read, _) = upload(ended(5), second, false).await;
        assert!(matches!(read, Ok(ScopeBody::Csv { file, .. }) if file.len() == 5 * MIB));
        // The other part has the limit of any JSON.
        let scope = HEAD.replace("file", "scope").into_bytes();
        let sent = vec![scope, vec![b' '; MIB + 1], END.into()];
        let (read, _) = upload(sent, second, false).await;
        assert_eq!(read.err().unwrap().code, Code::TooLarge);
    }
}
