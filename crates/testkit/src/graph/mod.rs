//! A Microsoft 365 on a local port, as strict as the real one (G-98). What it does not know, it
//! refuses: an unknown path, query option, filter or body field never passes silently.

// axum handlers are async, also the ones that wait for nothing.
#![allow(clippy::unused_async)]

mod mailbox;

use std::{
    collections::{HashMap, HashSet},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    Form, Router,
    body::{Body, Bytes, HttpBody, to_bytes},
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use emaigrator_connectors::BaseUrls;
use http_body::Frame;
use percent_encoding::percent_decode_str;
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use tokio::net::TcpListener;

use self::mailbox::{
    ATTACHMENT_FIELDS, Attachment, FOLDER_FIELDS, Filter, Folder, MESSAGE_FIELDS, Mailbox, Message,
    PURGES, expanded, new_id, parse_date, stamp,
};
use crate::Fault;

/// A write request of Graph ends here.
const BODY_LIMIT: usize = 4_000_000;
/// Smaller files have no upload session. The real limit is "3 MB"; this one is lower, so that a
/// test can try both ways at one size.
const SESSION_MINIMUM: u64 = 2_900_000;
/// 150 MiB (learn.microsoft.com/graph/outlook-large-attachments).
const SESSION_MAXIMUM: u64 = 157_286_400;
const JSON: &str = "application/json";

#[derive(Clone, Debug)]
pub struct StoredMessage {
    /// The immutable id.
    pub id: String,
    pub internet_message_id: Option<String>,
    pub mime: Vec<u8>,
    pub read: bool,
    pub received: Option<String>,
    pub attachments: Vec<String>,
    /// What `attachments` names, in the same order.
    pub files: Vec<StoredFile>,
    pub migration_key: Option<String>,
    pub is_draft: bool,
}

#[derive(Clone, Debug)]
pub struct StoredFile {
    pub name: String,
    pub content_type: Option<String>,
    pub content_id: Option<String>,
    pub inline: bool,
    /// Decoded.
    pub bytes: Vec<u8>,
}

#[derive(Clone)]
pub struct FakeGraph {
    shared: Arc<Shared>,
}

type Act = Box<dyn FnOnce(&FakeGraph) + Send>;

struct Shared {
    base: String,
    state: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    /// By address in lower case.
    mailboxes: HashMap<String, Mailbox>,
    log: Vec<Entry>,
    faults: Vec<(String, usize, Fault)>,
    acts: Vec<(String, usize, Act)>,
    tokens: HashSet<String>,
    uploads: HashMap<String, Upload>,
    open: usize,
    most_open: usize,
}

struct Entry {
    method: String,
    path: String,
    line: String,
    json: Option<Value>,
}

struct Upload {
    /// The token of the upload address.
    token: String,
    address: String,
    message: String,
    attachment: Attachment,
    size: u64,
    /// Said when the session opened, and not moved by a part.
    expires: String,
}

/// An error answer of Graph.
struct Oops {
    status: u16,
    code: &'static str,
    what: String,
}

fn oops(status: u16, code: &'static str, what: impl Into<String>) -> Oops {
    Oops {
        status,
        code,
        what: what.into(),
    }
}

fn bad(what: &str) -> Oops {
    oops(400, "ErrorInvalidRequest", what)
}

fn missing(what: &str) -> Oops {
    oops(404, "ErrorItemNotFound", format!("{what} was not found"))
}

/// A text that must never leave the connector: it names the tenant and a secret word.
fn leaky(what: &str) -> String {
    format!("tenant {}: {what} (hunter2)", FakeGraph::TENANT)
}

impl IntoResponse for Oops {
    fn into_response(self) -> Response {
        let body = json!({"error": {"code": self.code, "message": leaky(&self.what)}});
        reply(self.status, &body)
    }
}

type Reply = Result<Response, Oops>;
type Options = Query<HashMap<String, String>>;

fn reply(status: u16, body: &Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, [(header::CONTENT_TYPE, JSON)], body.to_string()).into_response()
}

fn done(status: u16) -> Response {
    let mut response = Response::default();
    *response.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
    response
}

/// A test that names what is not there must fail, not pass on an empty answer.
#[expect(
    clippy::panic,
    reason = "a fake that is used wrongly must fail the test"
)]
fn sure<T>(found: Option<T>, what: &str) -> T {
    found.unwrap_or_else(|| panic!("FakeGraph: {what}"))
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn with<T>(
        &self,
        user: &str,
        act: impl FnOnce(&mut Mailbox) -> Result<T, Oops>,
    ) -> Result<T, Oops> {
        let mut state = self.lock();
        let mailbox = state
            .mailboxes
            .get_mut(&user.to_lowercase())
            .ok_or_else(|| oops(404, "ErrorInvalidUser", "the user is invalid"))?;
        act(mailbox)
    }
}

impl FakeGraph {
    pub const TENANT: &str = "11111111-2222-3333-4444-555555555555";
    pub const CLIENT: &str = "66666666-7777-8888-9999-000000000000";
    /// With signs that a form must encode.
    pub const SECRET: &str = "fake~client+secret&1=";

    pub async fn start() -> Self {
        let bound = TcpListener::bind("127.0.0.1:0").await.ok();
        let listener = sure(bound, "no local port is free");
        let address = sure(listener.local_addr().ok(), "the port has no address");
        let shared = Arc::new(Shared {
            base: format!("http://{address}"),
            state: Mutex::default(),
        });
        let router = router(shared.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Self { shared }
    }

    pub fn urls(&self) -> BaseUrls {
        let base = &self.shared.base;
        // Google too: no test may reach the real one by accident.
        BaseUrls {
            graph: base.clone(),
            graph_login: base.clone(),
            google: base.clone(),
            google_token: base.clone(),
        }
    }

    pub fn add_mailbox(&self, address: &str) {
        self.shared
            .lock()
            .mailboxes
            .entry(address.to_lowercase())
            .or_insert_with(Mailbox::new);
    }

    fn mailbox<T>(&self, address: &str, act: impl FnOnce(&mut Mailbox) -> T) -> T {
        let mut state = self.shared.lock();
        let mailbox = state.mailboxes.get_mut(&address.to_lowercase());
        act(sure(mailbox, "no such mailbox"))
    }

    /// Makes the parents too. Returns the id.
    pub fn add_folder(&self, address: &str, path: &[&str]) -> String {
        self.mailbox(address, |mailbox| mailbox.ensure(path))
    }

    pub fn rename(&self, address: &str, well_known: &str, name: &str) {
        let renamed = self.mailbox(address, |mailbox| mailbox.rename(well_known, name));
        sure(renamed.then_some(()), "no folder has this fixed name");
    }

    /// The folder keeps its id and its mail.
    pub fn rename_folder(&self, address: &str, path: &[&str], name: &str) {
        let renamed = self.mailbox(address, |mailbox| mailbox.rename_at(path, name));
        sure(renamed.then_some(()), "no such folder");
    }

    pub fn folders(&self, address: &str) -> Vec<Vec<String>> {
        self.mailbox(address, |mailbox| mailbox.paths())
    }

    /// No list shows it any more, unless it is asked for hidden folders.
    pub fn hide(&self, address: &str, path: &[&str]) {
        let hidden = self.mailbox(address, |mailbox| mailbox.hide(path));
        sure(hidden.then_some(()), "no such folder");
    }

    /// `size`: what the server reports, in place of the real length. Below 0 it reports none.
    pub fn add_message(
        &self,
        address: &str,
        path: &[&str],
        mime: &[u8],
        received: &str,
        size: i32,
    ) -> String {
        let received = stamp(sure(parse_date(received), "received is no date"));
        self.mailbox(address, |mailbox| {
            let folder = mailbox.ensure(path);
            let drafts = mailbox.folder("drafts").is_ok_and(|f| f.id == folder);
            let message = Message::new(mime.to_vec(), folder, received, drafts, size);
            let id = message.id.clone();
            mailbox.messages.push(message);
            id
        })
    }

    pub fn add_search_folder(&self, address: &str, name: &str, message_ids: &[&str]) {
        self.mailbox(address, |mailbox| {
            mailbox.add_search_folder(name, message_ids);
        });
    }

    pub fn remove(&self, address: &str, path: &[&str], message_id: &str) {
        self.mailbox(address, |mailbox| {
            let folder = sure(mailbox.find(path), "no such folder").id.clone();
            let at = mailbox.messages.iter().position(|m| {
                m.folder == folder && (m.id == message_id || m.shown_id(false) == message_id)
            });
            mailbox
                .messages
                .remove(sure(at, "no such message in the folder"));
        });
    }

    /// As a person does it.
    pub fn mark_read(&self, address: &str, message_id: &str) {
        self.mailbox(address, |mailbox| {
            let at = sure(mailbox.position(message_id, true).ok(), "no such message");
            mailbox.messages[at].read = true;
        });
    }

    /// As a person does it. Makes the folder `to` when it is not there.
    pub fn move_message(&self, address: &str, message_id: &str, to: &[&str]) {
        self.mailbox(address, |mailbox| {
            let to = mailbox.ensure(to);
            let at = sure(mailbox.position(message_id, true).ok(), "no such message");
            sure(mailbox.move_to(at, &to).ok(), "no such folder");
        });
    }

    /// The JSON bodies of the matching requests, in order.
    pub fn json_bodies(&self, matching: &str) -> Vec<Value> {
        let state = self.shared.lock();
        state
            .log
            .iter()
            .filter(|entry| matches(matching, &entry.method, &entry.path))
            .filter_map(|entry| entry.json.clone())
            .collect()
    }

    /// The next `times` requests that match "METHOD path-suffix" get this fault. `*` is one path
    /// segment, `*` alone is every request. Faults of one pattern are used in the order given.
    /// Of several patterns that match, the one added first is used, one per request. A pattern
    /// is compared with the path after percent-decoding. `Delay` waits, then does the request,
    /// also when the client has left.
    pub fn fault(&self, matching: &str, times: usize, fault: Fault) {
        let capitals = |(method, _): (&str, &str)| method.bytes().all(|b| b.is_ascii_uppercase());
        let known = matching == "*" || matching.split_once(' ').is_some_and(capitals);
        sure(
            known.then_some(()),
            "a pattern is `*` or `METHOD path`, the method in capitals",
        );
        if let Fault::StatusWithRetryAfter(_, after) | Fault::ApplyThenStatus(_, after) = &fault {
            let value = HeaderValue::from_str(after).ok();
            sure(value, "Retry-After is no header value");
        }
        self.shared
            .lock()
            .faults
            .push((matching.to_owned(), times, fault));
    }

    /// Takes back the faults that nobody has met yet.
    pub fn heal(&self) {
        self.shared.lock().faults.clear();
    }

    /// Changes the mailbox when a matching request arrives, before its answer. `after`: how many
    /// matching ones pass first.
    pub fn before(&self, matching: &str, after: usize, act: impl FnOnce(&Self) + Send + 'static) {
        let act: Act = Box::new(act);
        let mut state = self.shared.lock();
        state.acts.push((matching.to_owned(), after, act));
    }

    pub fn folder(&self, address: &str, path: &[&str]) -> Vec<StoredMessage> {
        self.mailbox(address, |mailbox| {
            let folder = sure(mailbox.find(path), "no such folder");
            mailbox.messages_in(folder).map(Message::stored).collect()
        })
    }

    /// Method and path with query of each request, never a token or a body. The path is
    /// percent-decoded, the query is as it was sent.
    pub fn requests(&self) -> Vec<String> {
        let state = self.shared.lock();
        state.log.iter().map(|entry| entry.line.clone()).collect()
    }

    pub fn most_open_requests(&self) -> usize {
        self.shared.lock().most_open
    }
}

pub(crate) fn matches(pattern: &str, method: &str, path: &str) -> bool {
    let Some((wanted, suffix)) = pattern.split_once(' ') else {
        return pattern == "*";
    };
    let mut segments = path.rsplit('/');
    wanted == method
        && suffix
            .rsplit('/')
            .filter(|s| !s.is_empty())
            .all(|s| segments.next().is_some_and(|got| s == "*" || s == got))
}

/// Counts a request as open until its answer is sent or given up.
struct Open(Arc<Shared>);

impl Open {
    fn new(shared: Arc<Shared>) -> Self {
        let mut state = shared.lock();
        state.open += 1;
        state.most_open = state.most_open.max(state.open);
        drop(state);
        Self(shared)
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.0.lock().open -= 1;
    }
}

/// The body of every answer. A cut one ends in an error: the client sees a lost connection and
/// no status.
struct Answer {
    body: Body,
    cut: bool,
    _open: Open,
}

impl HttpBody for Answer {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        if self.cut {
            let lost = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
            return Poll::Ready(Some(Err(axum::Error::new(lost))));
        }
        Pin::new(&mut self.body).poll_frame(context)
    }
}

/// Notes the request, does what a test wants done before it, and takes the next fault that matches it.
fn note(shared: &Arc<Shared>, request: &axum::http::request::Parts, body: &[u8]) -> Option<Fault> {
    let method = request.method.as_str();
    // Decoded here, once, for the patterns and for the log.
    let path = percent_decode_str(request.uri.path()).decode_utf8_lossy();
    let line = match request.uri.query() {
        // The query of an upload address is its token.
        Some(_) if path.starts_with("/upload/") => format!("{method} {path}?authtoken=***"),
        Some(query) => format!("{method} {path}?{query}"),
        None => format!("{method} {path}"),
    };
    let kind = request.headers.get(header::CONTENT_TYPE);
    let json = kind
        .and_then(|k| k.to_str().ok())
        .filter(|k| k.starts_with(JSON))
        .and_then(|_| serde_json::from_slice(body).ok());
    let mut state = shared.lock();
    state.log.push(Entry {
        method: method.to_owned(),
        path: path.clone().into_owned(),
        line,
        json,
    });
    let mut due = Vec::new();
    for (pattern, after, act) in std::mem::take(&mut state.acts) {
        match (matches(&pattern, method, &path), after) {
            (true, 0) => due.push(act),
            (true, after) => state.acts.push((pattern, after - 1, act)),
            (false, after) => state.acts.push((pattern, after, act)),
        }
    }
    drop(state);
    let fake = FakeGraph {
        shared: Arc::clone(shared),
    };
    for act in due {
        act(&fake);
    }
    let mut state = shared.lock();
    let (_, times, fault) = state
        .faults
        .iter_mut()
        .find(|(pattern, times, _)| *times > 0 && matches(pattern, method, &path))?;
    *times -= 1;
    Some(fault.clone())
}

fn fault_reply(status: u16) -> Response {
    let code = match status {
        400 => "ErrorInvalidRequest",
        401 => "InvalidAuthenticationToken",
        403 => "ErrorAccessDenied",
        404 => "ErrorItemNotFound",
        413 => "RequestEntityTooLarge",
        429 => "ApplicationThrottled",
        500 => "InternalServerError",
        502 => "BadGateway",
        503 => "ServiceUnavailable",
        504 => "GatewayTimeout",
        507 => "ErrorQuotaExceeded",
        _ => "UnknownError",
    };
    oops(status, code, "a scripted fault").into_response()
}

fn put_off(status: u16, after: &str) -> Response {
    let mut response = fault_reply(status);
    if let Ok(after) = HeaderValue::from_str(after) {
        response.headers_mut().insert(header::RETRY_AFTER, after);
    }
    response
}

/// What Graph checks before it looks at the path.
fn refuse(shared: &Shared, request: &axum::http::request::Parts, size: usize) -> Result<(), Oops> {
    let path = request.uri.path();
    if path.starts_with("/upload/") {
        return Ok(());
    }
    if !path.ends_with("/oauth2/v2.0/token") {
        let token = request.headers.get(header::AUTHORIZATION);
        let token = token
            .and_then(|t| t.to_str().ok())
            .and_then(|t| t.strip_prefix("Bearer "));
        if !token.is_some_and(|t| shared.lock().tokens.contains(t)) {
            return Err(oops(401, "InvalidAuthenticationToken", "no valid token"));
        }
    }
    // No write of this program takes a query option, so none passes unseen.
    if request.method != Method::GET && request.uri.query().is_some() {
        return Err(bad("this call takes no query option"));
    }
    if size > BODY_LIMIT {
        return Err(oops(
            413,
            "RequestEntityTooLarge",
            "the request is too large",
        ));
    }
    Ok(())
}

async fn front(State(shared): State<Arc<Shared>>, request: Request, next: Next) -> Response {
    let open = Open::new(shared.clone());
    let (parts, body) = request.into_parts();
    // A client that leaves in the middle of its body asked for nothing.
    let Ok(body) = to_bytes(body, usize::MAX).await else {
        return done(400);
    };
    let fault = note(&shared, &parts, &body);
    let cut = matches!(fault, Some(Fault::DropConnection | Fault::ApplyThenDrop));
    // A task of its own: a server goes on with a request whose client has left.
    let work = tokio::spawn(answer(shared, parts, body, fault, next));
    let mut response = work.await.unwrap_or_else(|_| done(500));
    // A 204 has no body to break off, so the lost answer is always a 200.
    if cut {
        *response.status_mut() = StatusCode::OK;
    }
    response.map(|body| {
        Body::new(Answer {
            body,
            cut,
            _open: open,
        })
    })
}

async fn answer(
    shared: Arc<Shared>,
    parts: axum::http::request::Parts,
    body: Bytes,
    fault: Option<Fault>,
    next: Next,
) -> Response {
    match fault {
        Some(Fault::DropConnection) => done(200),
        Some(Fault::Status(status)) => fault_reply(status),
        Some(Fault::StatusWithRetryAfter(status, after)) => put_off(status, &after),
        other => {
            if let Some(Fault::Delay(wait)) = other {
                tokio::time::sleep(wait).await;
            }
            let response = match refuse(&shared, &parts, body.len()) {
                Ok(()) => next.run(Request::from_parts(parts, Body::from(body))).await,
                Err(refused) => refused.into_response(),
            };
            match other {
                Some(Fault::ApplyThenStatus(status, after)) => put_off(status, &after),
                _ => response,
            }
        }
    }
}

/// Each path is one route, so that later tasks can add theirs.
fn router(shared: Arc<Shared>) -> Router {
    const USER: &str = "/v1.0/users/{user}";
    let at = |path: &str| format!("{USER}{path}");
    Router::new()
        .route("/{tenant}/oauth2/v2.0/token", post(token))
        .route(&at("/mailFolders"), get(list_top).post(create_top))
        .route(&at("/mailFolders/{folder}"), get(get_folder))
        .route(
            &at("/mailFolders/{folder}/childFolders"),
            get(list_children).post(create_child),
        )
        .route(
            &at("/mailFolders/{folder}/messages"),
            get(list_messages).post(mime_into_folder),
        )
        .route(&at("/messages"), post(create_message))
        .route(
            &at("/messages/{id}"),
            get(get_message).patch(patch_message).delete(delete_message),
        )
        .route(&at("/messages/{id}/$value"), get(message_value))
        // A route is matched before the path is decoded.
        .route(&at("/messages/{id}/%24value"), get(message_value))
        .route(&at("/messages/{id}/move"), post(move_message))
        .route(
            &at("/messages/{id}/permanentDelete"),
            post(permanent_delete),
        )
        .route(
            &at("/mailFolders/{folder}/messages/{id}/permanentDelete"),
            post(permanent_delete_in),
        )
        .route(
            &at("/messages/{id}/attachments"),
            get(list_attachments).post(add_attachment),
        )
        .route(
            &at("/messages/{id}/attachments/createUploadSession"),
            post(create_upload_session),
        )
        .route("/upload/{session}", put(upload))
        .fallback(unknown)
        .method_not_allowed_fallback(unknown)
        .layer(DefaultBodyLimit::disable())
        .layer(middleware::from_fn_with_state(shared.clone(), front))
        .with_state(shared)
}

async fn unknown() -> Oops {
    oops(404, "ResourceNotFound", "the fake has no such call")
}

async fn token(
    State(shared): State<Arc<Shared>>,
    Path(tenant): Path<String>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let is = |key: &str, value: &str| form.get(key).is_some_and(|v| v == value);
    let refused = |status, error: &str| {
        let body = json!({"error": error, "error_description": leaky("no token")});
        reply(status, &body)
    };
    if !is("grant_type", "client_credentials") {
        return refused(400, "unsupported_grant_type");
    }
    if !is("scope", "https://graph.microsoft.com/.default") {
        return refused(400, "invalid_scope");
    }
    if tenant != FakeGraph::TENANT
        || !is("client_id", FakeGraph::CLIENT)
        || !is("client_secret", FakeGraph::SECRET)
    {
        return refused(401, "invalid_client");
    }
    let token = new_id("Token");
    shared.lock().tokens.insert(token.clone());
    reply(
        200,
        &json!({"token_type": "Bearer", "expires_in": 3599, "access_token": token}),
    )
}

/// Refuses every query option that the call does not know.
fn options(query: &HashMap<String, String>, known: &[&str]) -> Result<(), Oops> {
    match query.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(bad(&format!("the query option {key} is not known"))),
        None => Ok(()),
    }
}

/// `$select` as a list of known names.
struct Select(Option<Vec<String>>);

impl Select {
    fn parse(query: &HashMap<String, String>, known: &[&str]) -> Result<Self, Oops> {
        let names: Option<Vec<String>> = query
            .get("$select")
            .map(|names| names.split(',').map(|n| n.trim().to_owned()).collect());
        if names.iter().flatten().any(|n| !known.contains(&n.as_str())) {
            return Err(bad("this fake does not know a property of $select"));
        }
        Ok(Self(names))
    }

    /// The asked properties, with the id and what Graph always adds.
    fn keep(&self, mut item: Map<String, Value>) -> Value {
        if let Some(names) = &self.0 {
            item.retain(|key, _| {
                key == "id"
                    || key.starts_with('@')
                    || key == "singleValueExtendedProperties"
                    || names.iter().any(|n| n == key)
            });
        }
        Value::Object(item)
    }
}

/// One page: `$top` items, 10 without it, and a link to the next one on this host.
///
/// With `$filter` and without `$skip` the page is empty and links to the hits:
/// learn.microsoft.com/graph/paging says a page may hold no item, so a caller that reads an
/// empty first page as "not there" must fail its test.
fn page(shared: &Shared, uri: &Uri, query: &HashMap<String, String>, items: &[Value]) -> Reply {
    let number = |key: &str, default: usize| match query.get(key) {
        Some(value) => value.parse().map_err(|_| bad("a number is wanted")),
        None => Ok(default),
    };
    let top = number("$top", 10)?;
    if !(1..=1000).contains(&top) {
        return Err(bad("$top is from 1 to 1000"));
    }
    let skip = number("$skip", 0)?;
    let empty = query.contains_key("$filter") && !query.contains_key("$skip");
    let take = if empty { 0 } else { top };
    let shown: Vec<&Value> = items.iter().skip(skip).take(take).collect();
    let mut body = json!({ "value": shown });
    let next = skip.saturating_add(take);
    if empty || next < items.len() {
        let mut pairs: Vec<&str> = uri
            .query()
            .unwrap_or_default()
            .split('&')
            .filter(|p| !p.is_empty() && !p.starts_with("$skip=") && !p.starts_with("%24skip="))
            .collect();
        let skip = format!("%24skip={next}");
        pairs.push(&skip);
        body["@odata.nextLink"] =
            format!("{}{}?{}", shared.base, uri.path(), pairs.join("&")).into();
    }
    Ok(reply(200, &body))
}

fn folder_list(
    shared: &Shared,
    user: &str,
    parent: Option<&str>,
    query: &HashMap<String, String>,
    uri: &Uri,
) -> Reply {
    options(query, &["$select", "$top", "$skip", "includeHiddenFolders"])?;
    let select = Select::parse(query, &FOLDER_FIELDS)?;
    let hidden = match query.get("includeHiddenFolders").map(String::as_str) {
        Some("true") => true,
        Some("false") | None => false,
        Some(_) => return Err(bad("includeHiddenFolders is true or false")),
    };
    let items = shared.with(user, |mailbox| {
        let parent = match parent {
            Some(id) => mailbox.folder(id)?.id.clone(),
            None => mailbox.root().to_owned(),
        };
        Ok(mailbox
            .children(&parent)
            .filter(|f| hidden || !Mailbox::is_hidden(f))
            .map(|f| select.keep(mailbox.folder_json(f)))
            .collect::<Vec<_>>())
    })?;
    page(shared, uri, query, &items)
}

async fn list_top(
    State(shared): State<Arc<Shared>>,
    Path(user): Path<String>,
    Query(query): Options,
    uri: Uri,
) -> Reply {
    folder_list(&shared, &user, None, &query, &uri)
}

async fn list_children(
    State(shared): State<Arc<Shared>>,
    Path((user, folder)): Path<(String, String)>,
    Query(query): Options,
    uri: Uri,
) -> Reply {
    folder_list(&shared, &user, Some(&folder), &query, &uri)
}

async fn get_folder(
    State(shared): State<Arc<Shared>>,
    Path((user, folder)): Path<(String, String)>,
    Query(query): Options,
) -> Reply {
    options(&query, &["$select"])?;
    let select = Select::parse(&query, &FOLDER_FIELDS)?;
    shared.with(&user, |mailbox| {
        let folder: &Folder = mailbox.folder(&folder)?;
        Ok(reply(200, &select.keep(mailbox.folder_json(folder))))
    })
}

/// A JSON object with no other than the known fields.
fn fields(value: Value, known: &[&str]) -> Result<Map<String, Value>, Oops> {
    let Value::Object(object) = value else {
        return Err(bad("a JSON object is wanted"));
    };
    match object.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(bad(&format!("the field {key} is not known"))),
        None => Ok(object),
    }
}

fn content_type_is(headers: &HeaderMap, wanted: &str) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|k| k.to_str().ok())
        .is_some_and(|k| k.to_ascii_lowercase().starts_with(wanted))
}

fn json_object(
    headers: &HeaderMap,
    body: &[u8],
    known: &[&str],
) -> Result<Map<String, Value>, Oops> {
    let value = content_type_is(headers, JSON)
        .then(|| serde_json::from_slice(body).ok())
        .flatten()
        .ok_or_else(|| {
            oops(
                400,
                "UnableToDeserializePostBody",
                "the body is not JSON with its Content-Type",
            )
        })?;
    fields(value, known)
}

fn text<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, Oops> {
    object
        .get(key)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| bad(&format!("{key} is wanted")))
}

/// `null` and a missing field are the same.
fn optional<'a, T>(
    object: &'a Map<String, Value>,
    key: &str,
    read: impl Fn(&'a Value) -> Option<T>,
) -> Result<Option<T>, Oops> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => read(value)
            .map(Some)
            .ok_or_else(|| bad(&format!("{key} has the wrong type"))),
    }
}

fn create_folder(
    shared: &Shared,
    user: &str,
    parent: Option<&str>,
    headers: &HeaderMap,
    body: &[u8],
) -> Reply {
    let object = json_object(headers, body, &["displayName", "isHidden"])?;
    let name = text(&object, "displayName")?;
    let hidden = optional(&object, "isHidden", Value::as_bool)?.unwrap_or(false);
    shared.with(user, |mailbox| {
        let parent = parent.map_or_else(|| mailbox.root().to_owned(), str::to_owned);
        let id = mailbox.create(&parent, name, hidden)?;
        let folder = mailbox.folder(&id)?;
        Ok(reply(201, &Value::Object(mailbox.folder_json(folder))))
    })
}

async fn create_top(
    State(shared): State<Arc<Shared>>,
    Path(user): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    create_folder(&shared, &user, None, &headers, &body)
}

async fn create_child(
    State(shared): State<Arc<Shared>>,
    Path((user, folder)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    create_folder(&shared, &user, Some(&folder), &headers, &body)
}

/// learn.microsoft.com/graph/outlook-immutable-id: the header counts only for its own request.
fn immutable(headers: &HeaderMap) -> bool {
    headers.get_all("prefer").iter().any(|v| {
        v.to_str()
            .is_ok_and(|v| v.contains("IdType=\"ImmutableId\""))
    })
}

async fn list_messages(
    State(shared): State<Arc<Shared>>,
    Path((user, folder)): Path<(String, String)>,
    Query(query): Options,
    headers: HeaderMap,
    uri: Uri,
) -> Reply {
    let known = ["$select", "$top", "$skip", "$filter", "$expand", "$orderby"];
    options(&query, &known)?;
    let select = Select::parse(&query, &MESSAGE_FIELDS)?;
    let filter = Filter::parse(query.get("$filter"))?;
    let (is_ordered, is_newest_first) = match query.get("$orderby").map(String::as_str) {
        None => (false, false),
        Some("receivedDateTime" | "receivedDateTime asc") => (true, false),
        Some("receivedDateTime desc") => (true, true),
        Some(_) => return Err(bad("this $orderby is not known")),
    };
    // learn.microsoft.com/graph/api/user-list-messages: what `$orderby` names must come first in
    // `$filter`.
    if is_ordered && !filter.begins_with_received() {
        let what = "The restriction or sort order is too complex for this operation.";
        return Err(oops(400, "InefficientFilter", what));
    }
    let expand = expanded(&query)?;
    let immutable = immutable(&headers);
    let items = shared.with(&user, |mailbox| {
        let folder = mailbox.folder(&folder)?;
        let found = mailbox.messages_in(folder).filter(|m| filter.holds(m));
        let mut found: Vec<_> = found.collect();
        if is_ordered {
            // The texts are all of one form, so their order is the order of the times.
            found.sort_by(|a, b| a.received.cmp(&b.received));
        }
        if is_newest_first {
            found.reverse();
        }
        Ok(found
            .into_iter()
            .map(|m| select.keep(m.json(immutable, expand.as_deref())))
            .collect::<Vec<_>>())
    })?;
    page(&shared, &uri, &query, &items)
}

/// MIME goes to `/messages` only; a live tenant refuses it here (GRAPH-24).
async fn mime_into_folder() -> Oops {
    oops(
        400,
        "UnableToDeserializePostBody",
        "the body cannot be read at this path",
    )
}

async fn create_message(
    State(shared): State<Arc<Shared>>,
    Path(user): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    if !content_type_is(&headers, "text/plain") {
        return Err(bad("this fake makes a draft from MIME only"));
    }
    // learn.microsoft.com/graph/api/user-post-messages gives this code.
    let mime = STANDARD.decode(&body).ok().filter(|m| !m.is_empty());
    let mime = mime.ok_or_else(|| {
        oops(
            400,
            "ErrorMimeContentInvalidBase64String",
            "invalid base64 string for MIME content",
        )
    })?;
    shared.with(&user, |mailbox| {
        let drafts = mailbox.folder("drafts")?.id.clone();
        let size = i32::try_from(mime.len()).unwrap_or(i32::MAX);
        let now = stamp(OffsetDateTime::now_utc());
        let message = Message::new(mime, drafts, now, true, size);
        let shown = message.json(immutable(&headers), None);
        mailbox.messages.push(message);
        Ok(reply(201, &Value::Object(shown)))
    })
}

async fn get_message(
    State(shared): State<Arc<Shared>>,
    Path((user, id)): Path<(String, String)>,
    Query(query): Options,
    headers: HeaderMap,
) -> Reply {
    options(&query, &["$select", "$expand"])?;
    let select = Select::parse(&query, &MESSAGE_FIELDS)?;
    let expand = expanded(&query)?;
    let immutable = immutable(&headers);
    shared.with(&user, |mailbox| {
        let shown = mailbox.known(&id, immutable)?;
        let shown = shown.json(immutable, expand.as_deref());
        Ok(reply(200, &select.keep(shown)))
    })
}

/// Sets one field of a PATCH.
fn change(message: &mut Message, key: &str, value: &Value) -> Result<(), Oops> {
    let wrong = || bad(&format!("{key} has a wrong value"));
    match key {
        "isRead" => message.read = value.as_bool().ok_or_else(wrong)?,
        "flag" => {
            let flag = fields(value.clone(), &["flagStatus"])?;
            let status = text(&flag, "flagStatus")?;
            if !["notFlagged", "flagged", "complete"].contains(&status) {
                return Err(wrong());
            }
            status.clone_into(&mut message.flag);
        }
        "categories" => {
            let list = value.as_array().ok_or_else(wrong)?;
            message.categories = list
                .iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<_>>()
                .ok_or_else(wrong)?;
        }
        "singleValueExtendedProperties" => {
            // From 31 December 2026 this needs Mail-Advanced.ReadWrite.All on anything but a
            // draft.
            if !message.draft {
                return Err(oops(403, "ErrorAccessDenied", "the message is no draft"));
            }
            for item in value.as_array().ok_or_else(wrong)? {
                set_property(message, item.clone())?;
            }
        }
        _ => return Err(bad(&format!("the field {key} is not known"))),
    }
    Ok(())
}

fn set_property(message: &mut Message, item: Value) -> Result<(), Oops> {
    let item = fields(item, &["id", "value"])?;
    let id = text(&item, "id")?;
    // Values are JSON strings, for every type.
    let value = item.get("value").and_then(Value::as_str);
    let value = value.ok_or_else(|| bad("a property value is a string"))?;
    if !["SystemTime ", "String ", "Integer "]
        .iter()
        .any(|kind| id.starts_with(kind))
    {
        return Err(bad("the property id has no known type"));
    }
    if id.eq_ignore_ascii_case("SystemTime 0x0E06") {
        let at = parse_date(value).ok_or_else(|| bad("the value is no date"))?;
        message.received = stamp(at);
    }
    message
        .properties
        .retain(|(has, _)| !has.eq_ignore_ascii_case(id));
    message.properties.push((id.to_owned(), value.to_owned()));
    Ok(())
}

async fn patch_message(
    State(shared): State<Arc<Shared>>,
    Path((user, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let object = json_object(
        &headers,
        &body,
        &[
            "isRead",
            "flag",
            "categories",
            "singleValueExtendedProperties",
        ],
    )?;
    let immutable = immutable(&headers);
    shared.with(&user, |mailbox| {
        let at = mailbox.position(&id, immutable)?;
        // On a copy, so that a wrong field changes nothing.
        let mut message = mailbox.messages[at].clone();
        for (key, value) in &object {
            change(&mut message, key, value)?;
        }
        let shown = message.json(immutable, None);
        mailbox.messages[at] = message;
        Ok(reply(200, &Value::Object(shown)))
    })
}

/// Moves to Deleted Items. Only `permanentDelete` is documented as permanent.
async fn delete_message(
    State(shared): State<Arc<Shared>>,
    Path((user, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Reply {
    shared.with(&user, |mailbox| {
        let at = mailbox.position(&id, immutable(&headers))?;
        mailbox.move_to(at, "deleteditems")?;
        Ok(done(204))
    })
}

async fn permanent_delete(
    State(shared): State<Arc<Shared>>,
    Path((user, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    // learn.microsoft.com/graph/api/message-permanentdelete: no request body.
    purge(&shared, &user, None, &id, &headers, &body)
}

async fn permanent_delete_in(
    State(shared): State<Arc<Shared>>,
    Path((user, folder, id)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    purge(&shared, &user, Some(&folder), &id, &headers, &body)
}

fn purge(
    shared: &Shared,
    user: &str,
    folder: Option<&str>,
    id: &str,
    headers: &HeaderMap,
    body: &Bytes,
) -> Reply {
    if !body.is_empty() {
        return Err(bad("this call takes no body"));
    }
    shared.with(user, |mailbox| {
        let at = mailbox.position(id, immutable(headers))?;
        // Assumed: the page lists this address, and does not say that the folder is checked.
        if let Some(folder) = folder
            && mailbox.folder(folder)?.id != mailbox.messages[at].folder
        {
            return Err(missing("the message"));
        }
        // The page: "places it in the purges folder". No page says that its id is unknown then.
        PURGES.clone_into(&mut mailbox.messages[at].folder);
        Ok(done(204))
    })
}

async fn message_value(
    State(shared): State<Arc<Shared>>,
    Path((user, id)): Path<(String, String)>,
    Query(query): Options,
    headers: HeaderMap,
) -> Reply {
    options(&query, &[])?;
    shared.with(&user, |mailbox| {
        let at = mailbox.position(&id, immutable(&headers))?;
        // shortcut: the bytes as imported, without attachments added later; write MIME anew when
        // a test reads such a message back.
        let mime = mailbox.messages[at].mime.clone();
        Ok(([(header::CONTENT_TYPE, "text/plain")], mime).into_response())
    })
}

async fn move_message(
    State(shared): State<Arc<Shared>>,
    Path((user, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let object = json_object(&headers, &body, &["destinationId"])?;
    let destination = text(&object, "destinationId")?;
    let immutable = immutable(&headers);
    shared.with(&user, |mailbox| {
        let at = mailbox.position(&id, immutable)?;
        mailbox.move_to(at, destination)?;
        let shown = mailbox.messages[at].json(immutable, None);
        Ok(reply(201, &Value::Object(shown)))
    })
}

async fn list_attachments(
    State(shared): State<Arc<Shared>>,
    Path((user, id)): Path<(String, String)>,
    Query(query): Options,
    headers: HeaderMap,
    uri: Uri,
) -> Reply {
    options(&query, &["$select", "$top", "$skip"])?;
    let select = Select::parse(&query, &ATTACHMENT_FIELDS)?;
    let items = shared.with(&user, |mailbox| {
        let at = mailbox.position(&id, immutable(&headers))?;
        Ok(mailbox.messages[at]
            .attachments
            .iter()
            .map(|a| select.keep(a.json()))
            .collect::<Vec<_>>())
    })?;
    page(&shared, &uri, &query, &items)
}

/// The fields that both ways of adding a file share.
fn attachment(object: &Map<String, Value>, bytes: Vec<u8>) -> Result<Attachment, Oops> {
    let owned = |v: &str| v.to_owned();
    Ok(Attachment {
        id: new_id("Att"),
        name: text(object, "name")?.to_owned(),
        content_type: optional(object, "contentType", Value::as_str)?.map(owned),
        content_id: optional(object, "contentId", Value::as_str)?.map(owned),
        inline: optional(object, "isInline", Value::as_bool)?.unwrap_or(false),
        item: false,
        bytes,
    })
}

async fn add_attachment(
    State(shared): State<Arc<Shared>>,
    Path((user, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let known = [
        "@odata.type",
        "name",
        "contentType",
        "isInline",
        "contentId",
        "contentBytes",
    ];
    let object = json_object(&headers, &body, &known)?;
    if text(&object, "@odata.type")? != "#microsoft.graph.fileAttachment" {
        return Err(bad("this fake adds a file attachment only"));
    }
    let bytes = object.get("contentBytes").and_then(Value::as_str);
    let bytes = STANDARD.decode(bytes.ok_or_else(|| bad("contentBytes is wanted"))?);
    let added = attachment(
        &object,
        bytes.map_err(|_| bad("contentBytes is no base64"))?,
    )?;
    shared.with(&user, |mailbox| {
        let at = mailbox.position(&id, immutable(&headers))?;
        let shown = added.json();
        mailbox.messages[at].attachments.push(added);
        Ok(reply(201, &Value::Object(shown)))
    })
}

async fn create_upload_session(
    State(shared): State<Arc<Shared>>,
    Path((user, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let mut object = json_object(&headers, &body, &["AttachmentItem"])?;
    let item = object.remove("AttachmentItem").unwrap_or_default();
    let known = [
        "attachmentType",
        "name",
        "size",
        "contentType",
        "isInline",
        "contentId",
    ];
    let item = fields(item, &known)?;
    if text(&item, "attachmentType")? != "file" {
        return Err(bad("this fake uploads a file only"));
    }
    let size = item.get("size").and_then(Value::as_u64);
    let size = size.ok_or_else(|| bad("size is wanted"))?;
    if size < SESSION_MINIMUM {
        return Err(oops(
            400,
            "ErrorAttachmentSizeShouldNotBeLessThanMinimumSize",
            "the file is too small for an upload session",
        ));
    }
    if size > SESSION_MAXIMUM {
        return Err(bad("the file is too large"));
    }
    let attachment = attachment(&item, Vec::new())?;
    let message = shared.with(&user, |mailbox| {
        let at = mailbox.position(&id, immutable(&headers))?;
        Ok(mailbox.messages[at].id.clone())
    })?;
    let (session, token) = (new_id("Session"), new_id("Key"));
    let expires = stamp(OffsetDateTime::now_utc() + Duration::from_secs(3600));
    // The real address carries its own token in the query, and is to be used as given.
    let url = format!("{}/upload/{session}?authtoken={token}", shared.base);
    shared.lock().uploads.insert(
        session,
        Upload {
            token,
            address: user.to_lowercase(),
            message,
            attachment,
            size,
            expires: expires.clone(),
        },
    );
    Ok(reply(
        201,
        &json!({"uploadUrl": url, "expirationDateTime": expires, "nextExpectedRanges": ["0-"]}),
    ))
}

/// learn.microsoft.com/graph/outlook-large-attachments: no `Authorization`, the ranges in order.
async fn upload(
    State(shared): State<Arc<Shared>>,
    Path(session): Path<String>,
    Query(query): Options,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    if headers.contains_key(header::AUTHORIZATION) {
        return Err(bad("an upload takes no Authorization header"));
    }
    let mut state = shared.lock();
    let Inner {
        uploads, mailboxes, ..
    } = &mut *state;
    let upload = uploads
        .get_mut(&session)
        .ok_or_else(|| missing("the upload session"))?;
    if query.get("authtoken") != Some(&upload.token) {
        return Err(oops(401, "InvalidAuthenticationToken", "no valid token"));
    }
    let start = upload.attachment.bytes.len() as u64;
    let end = start + body.len() as u64;
    let range = headers
        .get(header::CONTENT_RANGE)
        .and_then(|r| r.to_str().ok());
    let wanted = format!("bytes {start}-{}/{}", end.saturating_sub(1), upload.size);
    if body.is_empty()
        || !headers.contains_key(header::CONTENT_LENGTH)
        || body.len() > BODY_LIMIT
        || end > upload.size
        || range != Some(wanted.as_str())
        || !content_type_is(&headers, "application/octet-stream")
    {
        return Err(bad("the part, its size or its range is wrong"));
    }
    upload.attachment.bytes.extend_from_slice(&body);
    if end < upload.size {
        let body =
            json!({"expirationDateTime": upload.expires, "nextExpectedRanges": [end.to_string()]});
        return Ok(reply(200, &body));
    }
    let upload = uploads
        .remove(&session)
        .ok_or_else(|| missing("the upload session"))?;
    let mailbox = mailboxes
        .get_mut(&upload.address)
        .ok_or_else(|| missing("the mailbox"))?;
    let at = mailbox.position(&upload.message, true)?;
    let message = &mut mailbox.messages[at];
    let location = format!(
        "{}/api/v2.0/Messages('{}')/Attachments('{}')",
        shared.base, upload.message, upload.attachment.id
    );
    message.attachments.push(upload.attachment);
    Ok((StatusCode::CREATED, [(header::LOCATION, location)]).into_response())
}
