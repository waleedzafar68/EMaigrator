//! One Gmail mailbox on a local port, with the token server of Google. What it does not know, it
//! refuses: an unknown path, query option or search word never passes silently.

use std::{
    collections::HashMap,
    fmt::Write as _,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    task::{Context, Poll},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use aws_lc_rs::{
    encoding::{AsDer, Pkcs8V1Der, PublicKeyX509Der},
    rsa::{KeyPair, KeySize},
    signature::KeyPair as _,
};
use axum::{
    Router,
    body::{Body, Bytes, HttpBody, to_bytes},
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE},
};
use emaigrator_connectors::BaseUrls;
use http_body::Frame;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use mail_parser::MessageParser;
use percent_encoding::percent_decode_str;
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;

use crate::{Fault, graph::matches};

const ISSUER: &str = "mover@project.iam.gserviceaccount.com";
const KEY_ID: &str = "key-1";
const AUDIENCE: &str = "https://oauth2.googleapis.com/token";
const READ_SCOPE: &str = "https://www.googleapis.com/auth/gmail.readonly";
/// What Google shows in every mailbox.
const SYSTEM_LABELS: [&str; 13] = [
    "CHAT",
    "SENT",
    "INBOX",
    "IMPORTANT",
    "TRASH",
    "DRAFT",
    "SPAM",
    "CATEGORY_FORUMS",
    "CATEGORY_UPDATES",
    "CATEGORY_PERSONAL",
    "CATEGORY_PROMOTIONS",
    "STARRED",
    "UNREAD",
];

#[derive(Clone, Debug)]
pub struct GmailMessage {
    pub id: String,
    pub labels: Vec<String>,
    pub internal_ms: i64,
    pub raw: Vec<u8>,
}

#[derive(Clone)]
pub struct FakeGmail {
    shared: Arc<Shared>,
}

struct Shared {
    base: String,
    address: String,
    /// PEM.
    private_key: String,
    public_key: DecodingKey,
    state: Mutex<Inner>,
}

type Act = Box<dyn FnOnce(&FakeGmail) + Send>;

#[derive(Default)]
struct Inner {
    /// Id and name.
    labels: Vec<(String, String)>,
    /// Newest first, as Google lists them.
    messages: Vec<Stored>,
    made: u64,
    log: Vec<String>,
    scopes: Vec<String>,
    /// Scope by token.
    tokens: HashMap<String, String>,
    troubles: Vec<(String, usize, Trouble)>,
    /// Pattern, how many matching requests pass before it, and what happens then.
    acts: Vec<(String, usize, Act)>,
    pages: Vec<usize>,
    /// How many pages were given. It makes each token a new one.
    given: usize,
    same_token: bool,
}

struct Stored {
    message: GmailMessage,
    number: u64,
}

impl Stored {
    fn order(&self) -> (i64, u64) {
        (self.message.internal_ms, self.number)
    }

    fn has(&self, label: &str) -> bool {
        self.message.labels.iter().any(|l| l == label)
    }
}

#[derive(Clone)]
enum Trouble {
    Fault(Fault),
    Refuse(u16, String),
    Answer(u16, String),
}

/// Status and reason.
struct Oops(u16, String);

fn oops(status: u16, reason: &str) -> Oops {
    Oops(status, reason.to_owned())
}

type Answer = Result<Value, Oops>;

/// A test that names what is not there must fail, not pass on an empty answer.
#[expect(
    clippy::panic,
    reason = "a fake that is used wrongly must fail the test"
)]
fn sure<T>(found: Option<T>, what: &str) -> T {
    found.unwrap_or_else(|| panic!("FakeGmail: {what}"))
}

/// The label is built from parts, so that no search for keys in the repository stops here.
fn pem(label: &str, der: &[u8]) -> String {
    let text = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for (at, letter) in text.chars().enumerate() {
        out.push(letter);
        if at % 64 == 63 {
            out.push('\n');
        }
    }
    let _ = write!(out, "\n-----END {label}-----\n");
    out
}

/// One pair for the whole program: a new one takes a moment.
static KEYS: OnceLock<(String, DecodingKey)> = OnceLock::new();

fn keys() -> (String, DecodingKey) {
    let pair = sure(KeyPair::generate(KeySize::Rsa2048).ok(), "no RSA key");
    let private: Pkcs8V1Der<'_> = sure(pair.as_der().ok(), "no private key");
    let public: PublicKeyX509Der<'_> = sure(pair.public_key().as_der().ok(), "no public key");
    let public = pem("PUBLIC KEY", public.as_ref());
    let public = DecodingKey::from_rsa_pem(public.as_bytes()).ok();
    let public = sure(public, "the public key cannot be read");
    (pem("PRIVATE KEY", private.as_ref()), public)
}

impl FakeGmail {
    /// `address`: the only mailbox. Every other `sub` is refused.
    pub async fn start(address: &str) -> Self {
        let (private_key, public_key) = KEYS.get_or_init(keys).clone();
        let bound = TcpListener::bind("127.0.0.1:0").await.ok();
        let listener = sure(bound, "no local port is free");
        let port = sure(listener.local_addr().ok(), "the port has no address");
        let shared = Arc::new(Shared {
            base: format!("http://{port}"),
            address: address.to_owned(),
            private_key,
            public_key,
            state: Mutex::default(),
        });
        shared.lock().labels = SYSTEM_LABELS
            .iter()
            .map(|id| ((*id).to_owned(), (*id).to_owned()))
            .collect();
        let router = Router::new().fallback(front).with_state(shared.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self { shared }
    }

    pub fn urls(&self) -> BaseUrls {
        let base = &self.shared.base;
        // Microsoft too: no test may reach the real one by accident.
        BaseUrls {
            graph: base.clone(),
            graph_login: base.clone(),
            google: base.clone(),
            google_token: format!("{base}/token"),
        }
    }

    /// The service-account file, with an RSA key made at run time (G-91).
    pub fn key_file(&self) -> Value {
        json!({
            "type": "service_account",
            "project_id": "project",
            "private_key_id": KEY_ID,
            "private_key": self.shared.private_key,
            "client_email": ISSUER,
            "client_id": "100000000000000000001",
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": AUDIENCE,
        })
    }

    pub fn add_label(&self, id: &str, name: &str) {
        let mut state = self.shared.lock();
        let new = !state.labels.iter().any(|(known, _)| known == id);
        sure(new.then_some(()), "this label is there already");
        state.labels.push((id.to_owned(), name.to_owned()));
    }

    /// Every message loses it, as at Google.
    pub fn remove_label(&self, id: &str) {
        let mut state = self.shared.lock();
        let at = state.labels.iter().position(|(known, _)| known == id);
        state.labels.remove(sure(at, "no such label"));
        for stored in &mut state.messages {
            stored.message.labels.retain(|label| label != id);
        }
    }

    pub fn rename_label(&self, id: &str, name: &str) {
        let mut state = self.shared.lock();
        let label = state.labels.iter_mut().find(|(known, _)| known == id);
        name.clone_into(&mut sure(label, "no such label").1);
    }

    /// Returns the id.
    pub fn add_message(&self, labels: &[&str], internal_ms: i64, raw: &[u8]) -> String {
        let mut state = self.shared.lock();
        state.made += 1;
        let number = state.made;
        let id = format!("{:016x}", 0x18f0_bb33_0000_0000 + number * 0x1_0001);
        let stored = Stored {
            message: GmailMessage {
                id: id.clone(),
                labels: owned(labels),
                internal_ms,
                raw: raw.to_vec(),
            },
            number,
        };
        let order = stored.order();
        let at = state.messages.partition_point(|m| m.order() > order);
        state.messages.insert(at, stored);
        id
    }

    pub fn remove_message(&self, id: &str) {
        let mut state = self.shared.lock();
        let at = state.messages.iter().position(|m| m.message.id == id);
        state.messages.remove(sure(at, "no such message"));
    }

    /// As a person does it: these are all its labels from now on.
    pub fn relabel(&self, id: &str, labels: &[&str]) {
        let mut state = self.shared.lock();
        let stored = state.messages.iter_mut().find(|m| m.message.id == id);
        sure(stored, "no such message").message.labels = owned(labels);
    }

    /// Newest first.
    pub fn messages(&self) -> Vec<GmailMessage> {
        let state = self.shared.lock();
        state.messages.iter().map(|m| m.message.clone()).collect()
    }

    /// The next `times` requests that match "METHOD path-suffix" get this fault. `*` is one path
    /// segment, `*` alone is every request. `Status` comes with Google's reason: 401 `authError`,
    /// 403 `domainPolicy`, 404 `notFound`, 429 `userRateLimitExceeded`, 5xx `backendError`.
    pub fn fault(&self, matching: &str, times: usize, fault: Fault) {
        self.trouble(matching, times, Trouble::Fault(fault));
    }

    /// The next matching request gets this status and this reason. One queue with `fault`, in the
    /// order of the calls.
    pub fn refuse(&self, matching: &str, status: u16, reason: &str) {
        self.trouble(matching, 1, Trouble::Refuse(status, reason.to_owned()));
    }

    /// The next matching request gets this status and this body, whatever it asked for.
    pub fn answer(&self, matching: &str, status: u16, body: &str) {
        self.trouble(matching, 1, Trouble::Answer(status, body.to_owned()));
    }

    fn trouble(&self, matching: &str, times: usize, trouble: Trouble) {
        let mut state = self.shared.lock();
        state
            .troubles
            .push((checked(matching).to_owned(), times, trouble));
    }

    /// Takes back the faults and answers that nobody has met yet.
    pub fn heal(&self) {
        self.shared.lock().troubles.clear();
    }

    /// Changes the mailbox when a matching request arrives, before its answer. `after`: how many
    /// matching ones pass first.
    pub fn before(
        &self,
        matching: &str,
        after: usize,
        act: impl FnOnce(&FakeGmail) + Send + 'static,
    ) {
        let mut state = self.shared.lock();
        state
            .acts
            .push((checked(matching).to_owned(), after, Box::new(act)));
    }

    /// How many messages the next pages of a list hold. Then `maxResults` counts again.
    pub fn page_sizes(&self, sizes: &[usize]) {
        self.shared.lock().pages = sizes.to_vec();
    }

    /// Every page of a list points to itself from now on.
    pub fn repeat_pages(&self) {
        self.shared.lock().same_token = true;
    }

    /// Every token is refused from now on, as after a change of the password.
    pub fn forget_tokens(&self) {
        self.shared.lock().tokens.clear();
    }

    /// Method, path and query of each request, in order, percent-decoded. Never a token.
    pub fn requests(&self) -> Vec<String> {
        self.shared.lock().log.clone()
    }

    /// `scope` of each signed token request.
    pub fn scopes(&self) -> Vec<String> {
        self.shared.lock().scopes.clone()
    }
}

fn owned(labels: &[&str]) -> Vec<String> {
    labels.iter().map(|label| (*label).to_owned()).collect()
}

fn checked(matching: &str) -> &str {
    let capitals = |(method, _): (&str, &str)| method.bytes().all(|b| b.is_ascii_uppercase());
    let known = matching == "*" || matching.split_once(' ').is_some_and(capitals);
    sure(
        known.then_some(matching),
        "a pattern is `*` or `METHOD path`, the method in capitals",
    )
}

/// Breaks off: the client sees a lost connection.
struct Cut;

impl HttpBody for Cut {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, std::io::Error>>> {
        Poll::Ready(Some(Err(std::io::ErrorKind::ConnectionReset.into())))
    }
}

async fn front(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap_or_default();
    let (acts, trouble) = shared.note(&parts);
    for act in acts {
        act(&FakeGmail {
            shared: shared.clone(),
        });
    }
    let fault = match trouble {
        Some(Trouble::Refuse(status, reason)) => {
            return shared.refused(&parts, &Oops(status, reason));
        }
        Some(Trouble::Answer(status, body)) => return json_reply(status, body),
        Some(Trouble::Fault(fault)) => Some(fault),
        None => None,
    };
    let scripted = |status| shared.refused(&parts, &oops(status, reason_of(status)));
    let with_wait = |status, after: &str| {
        let mut response = scripted(status);
        let after = sure(
            HeaderValue::from_str(after).ok(),
            "Retry-After is no header value",
        );
        response.headers_mut().insert(header::RETRY_AFTER, after);
        response
    };
    match &fault {
        Some(Fault::DropConnection) => return Response::new(Body::new(Cut)),
        Some(Fault::Status(status)) => return scripted(*status),
        Some(Fault::StatusWithRetryAfter(status, after)) => return with_wait(*status, after),
        Some(Fault::Delay(wait)) => tokio::time::sleep(*wait).await,
        _ => {}
    }
    let response = match shared.answer(&parts, &body) {
        Ok(body) => json_reply(200, body.to_string()),
        Err(refused) => shared.refused(&parts, &refused),
    };
    match &fault {
        Some(Fault::ApplyThenDrop) => Response::new(Body::new(Cut)),
        Some(Fault::ApplyThenStatus(status, after)) => with_wait(*status, after),
        _ => response,
    }
}

fn json_reply(status: u16, body: String) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let kind = [(header::CONTENT_TYPE, "application/json; charset=UTF-8")];
    (status, kind, body).into_response()
}

fn reason_of(status: u16) -> &'static str {
    match status {
        401 => "authError",
        403 => "domainPolicy",
        404 => "notFound",
        429 => "userRateLimitExceeded",
        500.. => "backendError",
        _ => "badRequest",
    }
}

type Options = HashMap<String, String>;

fn pairs(text: &str) -> Options {
    let plain = |text: &str| {
        let text = text.replace('+', " ");
        percent_decode_str(&text).decode_utf8_lossy().into_owned()
    };
    text.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (plain(key), plain(value)))
        .collect()
}

/// Refuses every option that the call does not know.
fn options(parts: &Parts, known: &[&str]) -> Result<Options, Oops> {
    let options = pairs(parts.uri.query().unwrap_or_default());
    let all = options.keys().all(|key| known.contains(&key.as_str()));
    all.then_some(options)
        .ok_or_else(|| oops(400, "invalidParameter"))
}

fn flag(options: &Options, name: &str) -> Result<bool, Oops> {
    match options.get(name).map(String::as_str) {
        Some("true") => Ok(true),
        Some("false") | None => Ok(false),
        Some(_) => Err(oops(400, "invalidParameter")),
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes the request, and says what must happen before its answer.
    fn note(&self, parts: &Parts) -> (Vec<Act>, Option<Trouble>) {
        let method = parts.method.as_str();
        let path = percent_decode_str(parts.uri.path())
            .decode_utf8_lossy()
            .into_owned();
        let query = parts.uri.query().map(|query| percent_decode_str(query));
        let query = query.map_or_else(String::new, |q| format!("?{}", q.decode_utf8_lossy()));
        let mut state = self.lock();
        state.log.push(format!("{method} {path}{query}"));
        // `GET /messages/*?format=raw`: only with this in the query.
        let fits = |pattern: &str| {
            let (pattern, wanted) = pattern.split_once('?').unwrap_or((pattern, ""));
            matches(pattern, method, &path) && query.contains(wanted)
        };
        let mut due = Vec::new();
        for (pattern, after, act) in std::mem::take(&mut state.acts) {
            match (fits(&pattern), after) {
                (true, 0) => due.push(act),
                (true, after) => state.acts.push((pattern, after - 1, act)),
                (false, after) => state.acts.push((pattern, after, act)),
            }
        }
        let trouble = state
            .troubles
            .iter_mut()
            .find(|(pattern, times, _)| *times > 0 && fits(pattern));
        let trouble = trouble.map(|(_, times, trouble)| {
            *times -= 1;
            trouble.clone()
        });
        (due, trouble)
    }

    /// The texts name the mailbox and a secret word: neither may ever leave the connector.
    fn refused(&self, parts: &Parts, Oops(status, reason): &Oops) -> Response {
        let text = format!("{reason} for {} (hunter2)", self.address);
        let body = if parts.uri.path() == "/token" {
            json!({"error": reason, "error_description": text})
        } else {
            let one = json!({"message": text, "domain": "global", "reason": reason});
            json!({"error": {"code": status, "message": text, "errors": [one]}})
        };
        json_reply(*status, body.to_string())
    }

    fn answer(&self, parts: &Parts, body: &[u8]) -> Answer {
        let path: Vec<&str> = parts.uri.path().split('/').skip(1).collect();
        if parts.method == Method::POST && path == ["token"] {
            return self.token(body);
        }
        let token = parts.headers.get(header::AUTHORIZATION);
        let token = token
            .and_then(|t| t.to_str().ok())
            .and_then(|t| t.strip_prefix("Bearer "));
        let scope = token.and_then(|token| self.lock().tokens.get(token).cloned());
        let scope = scope.ok_or_else(|| oops(401, "authError"))?;
        let ["gmail", "v1", "users", user, rest @ ..] = &path[..] else {
            return Err(oops(404, "notFound"));
        };
        let user = percent_decode_str(user).decode_utf8_lossy();
        if user != "me" && !user.eq_ignore_ascii_case(&self.address) {
            return Err(oops(403, "forbidden"));
        }
        if parts.method != Method::GET {
            return Err(oops(404, "notFound"));
        }
        if !scope.split(' ').any(|scope| scope == READ_SCOPE) {
            return Err(oops(403, "insufficientPermissions"));
        }
        match rest {
            ["profile"] => {
                options(parts, &[])?;
                let total = self.lock().messages.len();
                Ok(json!({
                    "emailAddress": self.address,
                    "messagesTotal": total,
                    "threadsTotal": total,
                    "historyId": "1",
                }))
            }
            ["labels"] => {
                options(parts, &[])?;
                let state = self.lock();
                let labels = state.labels.iter().map(|(id, name)| {
                    let system = SYSTEM_LABELS.contains(&id.as_str());
                    json!({"id": id, "name": name, "type": if system { "system" } else { "user" }})
                });
                Ok(json!({ "labels": labels.collect::<Vec<_>>() }))
            }
            ["messages"] => self.list(parts),
            ["messages", id] => self.get(id, parts),
            _ => Err(oops(404, "notFound")),
        }
    }

    fn token(&self, body: &[u8]) -> Answer {
        let form = pairs(&String::from_utf8_lossy(body));
        let grant = form.get("grant_type").map(String::as_str);
        if grant != Some("urn:ietf:params:oauth:grant-type:jwt-bearer") {
            return Err(oops(400, "unsupported_grant_type"));
        }
        let refused = || oops(400, "invalid_grant");
        let signed = form.get("assertion").ok_or_else(refused)?;
        let mut rules = Validation::new(Algorithm::RS256);
        rules.set_audience(&[AUDIENCE]);
        rules.set_issuer(&[ISSUER]);
        let key = decode_header(signed).ok().and_then(|header| header.kid);
        let claims = decode::<Value>(signed, &self.public_key, &rules)
            .ok()
            .filter(|_| key.as_deref() == Some(KEY_ID))
            .ok_or_else(refused)?
            .claims;
        let number = |name: &str| claims[name].as_u64().ok_or_else(refused);
        let (from, until) = (number("iat")?, number("exp")?);
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        // Google allows one hour, and a clock that is a little wrong.
        let now = now.unwrap_or(Duration::ZERO).as_secs();
        if until > from + 3600 || from > now + 60 || claims["sub"] != json!(self.address) {
            return Err(refused());
        }
        let scope = claims["scope"].as_str().filter(|scope| !scope.is_empty());
        let scope = scope.ok_or_else(|| oops(400, "invalid_scope"))?;
        let mut state = self.lock();
        state.scopes.push(scope.to_owned());
        let token = format!("ya29.fake-token-{}", state.scopes.len());
        state.tokens.insert(token.clone(), scope.to_owned());
        Ok(json!({"access_token": token, "expires_in": 3599, "token_type": "Bearer"}))
    }

    fn list(&self, parts: &Parts) -> Answer {
        const KNOWN: [&str; 5] = [
            "labelIds",
            "q",
            "maxResults",
            "includeSpamTrash",
            "pageToken",
        ];
        let options = options(parts, &KNOWN)?;
        let bad = || oops(400, "invalidArgument");
        let everywhere = flag(&options, "includeSpamTrash")?;
        let wanted = options.get("q").map_or("", String::as_str);
        let wanted: Vec<Word> = wanted
            .split_whitespace()
            .map(Word::parse)
            .collect::<Option<_>>()
            .ok_or_else(bad)?;
        let most = options.get("maxResults").map_or(Ok(100), |most| {
            let most = most.parse().ok().filter(|most| (1..=500).contains(most));
            most.ok_or_else(bad)
        })?;
        // The last one that was shown, so that a change in between moves nothing.
        let after = options.get("pageToken").map(|token| {
            let mut parts = token.split('.');
            let (ms, number) = (parts.next()?, parts.next()?);
            Some((ms.parse::<i64>().ok()?, number.parse::<u64>().ok()?))
        });
        let after = after.map(|after| after.ok_or_else(bad)).transpose()?;

        let mut state = self.lock();
        let label = options.get("labelIds");
        if label.is_some_and(|label| !state.labels.iter().any(|(id, _)| id == label)) {
            return Err(bad());
        }
        let size = if state.pages.is_empty() {
            most
        } else {
            state.pages.remove(0).min(most)
        };
        let mut hits = state
            .messages
            .iter()
            .filter(|m| after.is_none_or(|after| m.order() < after))
            .filter(|m| everywhere || !(m.has("SPAM") || m.has("TRASH")))
            .filter(|m| label.is_none_or(|label| m.has(label)))
            .filter(|m| wanted.iter().all(|word| word.hits(&m.message)))
            .peekable();
        let mut shown = Vec::new();
        let mut last = after.unwrap_or((i64::MAX, u64::MAX));
        for hit in hits.by_ref().take(size) {
            last = hit.order();
            shown.push(json!({"id": hit.message.id, "threadId": hit.message.id}));
        }
        let more = hits.peek().is_some();
        state.given += 1;
        let mut body = Map::new();
        // Google leaves the field out when there is nothing.
        if !shown.is_empty() {
            body.insert("messages".into(), shown.into());
        }
        if state.same_token {
            body.insert("nextPageToken".into(), format!("{}.0", i64::MAX).into());
        } else if more {
            body.insert(
                "nextPageToken".into(),
                format!("{}.{}.{}", last.0, last.1, state.given).into(),
            );
        }
        body.insert("resultSizeEstimate".into(), 1.into());
        Ok(body.into())
    }

    fn get(&self, id: &str, parts: &Parts) -> Answer {
        let options = options(parts, &["format"])?;
        let state = self.lock();
        let stored = state.messages.iter().find(|m| m.message.id == id);
        let message = &stored.ok_or_else(|| oops(404, "notFound"))?.message;
        let mut body = Map::new();
        body.insert("id".into(), message.id.clone().into());
        body.insert("threadId".into(), message.id.clone().into());
        if !message.labels.is_empty() {
            body.insert("labelIds".into(), message.labels.clone().into());
        }
        body.insert("snippet".into(), "the beginning of the text".into());
        body.insert(
            "internalDate".into(),
            message.internal_ms.to_string().into(),
        );
        body.insert("sizeEstimate".into(), message.raw.len().into());
        match options.get("format").map(String::as_str) {
            Some("metadata") => {
                body.insert(
                    "payload".into(),
                    json!({"partId": "", "headers": headers(&message.raw)}),
                );
            }
            Some("raw") => {
                body.insert("raw".into(), URL_SAFE.encode(&message.raw).into());
            }
            _ => return Err(oops(400, "invalidArgument")),
        }
        Ok(body.into())
    }
}

/// Name and value of each field. A folded value keeps its line ends.
fn headers(raw: &[u8]) -> Vec<Value> {
    let text = String::from_utf8_lossy(raw);
    let block = text.split_once("\r\n\r\n").map_or(&*text, |(head, _)| head);
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in block.split("\r\n") {
        match (line.starts_with([' ', '\t']), fields.last_mut()) {
            (true, Some((_, value))) => {
                let _ = write!(value, "\r\n{line}");
            }
            _ => {
                if let Some((name, value)) = line.split_once(':') {
                    let value = value.strip_prefix(' ').unwrap_or(value);
                    fields.push((name.to_owned(), value.to_owned()));
                }
            }
        }
    }
    fields
        .into_iter()
        .map(|(name, value)| json!({"name": name, "value": value}))
        .collect()
}

/// One word of a search.
enum Word {
    /// Both in seconds, and the second itself is out: the caller must ask wider than it needs.
    After(i64),
    Before(i64),
    MessageId(String),
}

impl Word {
    fn parse(text: &str) -> Option<Self> {
        let (name, value) = text.split_once(':')?;
        Some(match name {
            "after" => Self::After(value.parse().ok()?),
            "before" => Self::Before(value.parse().ok()?),
            "rfc822msgid" => Self::MessageId(value.trim_matches(['<', '>']).to_owned()),
            _ => return None,
        })
    }

    fn hits(&self, message: &GmailMessage) -> bool {
        let second = message.internal_ms.div_euclid(1000);
        match self {
            Self::After(from) => second > *from,
            Self::Before(until) => second < *until,
            Self::MessageId(id) => MessageParser::new()
                .parse(&message.raw[..])
                .is_some_and(|parsed| parsed.message_id() == Some(id)),
        }
    }
}
