//! Writing mail to Microsoft 365, against the fake one: complete in its folder, or not there.

#![expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::{
    fmt::Write as _,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use axum::{
    Router,
    body::Bytes,
    extract::DefaultBodyLimit,
    http::{HeaderMap, Method, StatusCode, Uri},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use emaigrator_connectors::{
    BaseUrls, ConnectionSpec, Credential, Endpoint, Pacer, Rates,
    graph::{GraphMailbox, Tokens},
    http::Http,
};
use emaigrator_core::{
    Account, Attachments, Attempt, AuthMethod, DestEntry, DestId, ErrorClass, ErrorCode, Flags,
    Folder, FolderPath, FolderRole, IdentityKey, ItemKind, MailDestination, MailError, MessageMeta,
    MigrationKey, Part, RawMessage, SourceRef, WriteJournal, WriteRequest, Written, utc_seconds,
};
use emaigrator_testkit::{FakeGraph, Fault, StoredMessage, message};
use futures_util::TryStreamExt as _;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::{net::TcpListener, time::sleep};

const USER: &str = "user@new.example.com";
const MID: &str = "<m1@example.com>";
const RECEIVED: &str = "2026-05-01T09:30:00Z";
const TARGET: [&str; 2] = ["Inbox", "Projects"];
const KEY: &str = "String {3b74794e-38b4-45dd-850a-9732dc65db17} Name MigrationKey";
const BIG: usize = 6_000_000;
const TRANSIENT: ErrorClass = ErrorClass::Transient { retry_after: None };

fn open(urls: &BaseUrls, timeout: Duration) -> GraphMailbox {
    let http = Http::new(urls, timeout).unwrap();
    let tokens = Tokens::new(Arc::clone(&http), urls.graph_login.clone());
    // Only the number of open requests is limited, so that no test waits.
    let pacer = Pacer::new(Rates {
        requests_per_second: f64::INFINITY,
        burst: f64::INFINITY,
        bytes_per_second: f64::INFINITY,
        byte_burst: f64::INFINITY,
        open: 4,
    });
    let at = Endpoint {
        spec: ConnectionSpec::Graph {
            tenant_id: FakeGraph::TENANT.into(),
            client_id: FakeGraph::CLIENT.into(),
            account: None,
        },
        credential: Credential {
            auth: AuthMethod::GraphAppOAuth,
            secret: FakeGraph::SECRET.into(),
        },
        mailbox: Account::parse(USER).unwrap(),
    };
    GraphMailbox::new(http, tokens, pacer, urls, &at).unwrap()
}

struct Setup {
    fake: FakeGraph,
    mailbox: GraphMailbox,
    to: Folder,
}

impl Setup {
    async fn new() -> Self {
        Self::with_timeout(Duration::from_secs(30)).await
    }

    /// For a test with a paused clock. The clock jumps to the next timer while a request is on the wire, so
    /// one of 1 ms keeps it from jumping over `SHORT`.
    async fn short() -> Self {
        tokio::spawn(async {
            loop {
                sleep(Duration::from_millis(1)).await;
            }
        });
        Self::with_timeout(SHORT).await
    }

    async fn with_timeout(timeout: Duration) -> Self {
        let fake = FakeGraph::start().await;
        fake.add_mailbox(USER);
        fake.add_folder(USER, &TARGET);
        let mailbox = open(&fake.urls(), timeout);
        let to = mailbox.ensure_folder(&path(&TARGET)).await.unwrap();
        Self { fake, mailbox, to }
    }

    async fn write(&self, mail: &Mail, attempt: Attempt, notes: &Notes) -> Done {
        write(&self.mailbox, &self.to, mail, attempt, notes).await
    }

    async fn first(&self, mail: &Mail) -> Done {
        self.write(mail, Attempt::First, &Notes::default()).await
    }

    fn target(&self) -> Vec<StoredMessage> {
        self.fake.folder(USER, &TARGET)
    }

    fn drafts(&self) -> Vec<StoredMessage> {
        self.fake.folder(USER, &["Drafts"])
    }

    /// The requests from number `from` on, without the address of the mailbox.
    fn requests(&self, from: usize) -> Vec<String> {
        let all = self.fake.requests();
        all[from..]
            .iter()
            .map(|line| line.replace(&format!("/v1.0/users/{USER}"), ""))
            .collect()
    }

    fn mark(&self) -> usize {
        self.fake.requests().len()
    }

    /// Nothing half done is left, and nothing went to Deleted Items.
    #[track_caller]
    fn assert_clean(&self, messages: usize) {
        assert_eq!(self.target().len(), messages, "in the folder");
        assert_eq!(self.drafts().len(), 0, "in Drafts");
        self.assert_nothing_deleted();
    }

    #[track_caller]
    fn assert_nothing_deleted(&self) {
        let deleted = self.fake.folder(USER, &["Deleted Items"]);
        assert_eq!(deleted.len(), 0, "in Deleted Items");
        let requests = self.requests(0);
        let is_bad = |line: &&String| {
            line.starts_with("DELETE ")
                || line.starts_with("POST /mailFolders/") && line.ends_with("/messages")
        };
        assert_eq!(requests.iter().find(is_bad), None);
    }
}

type Done = Result<Written, MailError>;

async fn write(
    mailbox: &GraphMailbox,
    to: &Folder,
    mail: &Mail,
    attempt: Attempt,
    notes: &Notes,
) -> Done {
    let request = WriteRequest {
        meta: &mail.meta,
        raw: RawMessage(mail.raw.clone()),
        key: mail.key,
        attempt,
        taken: &[],
    };
    MailDestination::write(mailbox, to, request, notes).await
}

/// Keeps the last id it got, as the ledger does.
#[derive(Default)]
struct Notes {
    last: Mutex<Option<DestId>>,
    fails: Option<ErrorClass>,
}

impl Notes {
    fn last(&self) -> Option<DestId> {
        self.last.lock().unwrap().clone()
    }

    fn repeat(&self) -> Attempt {
        Attempt::Repeat { draft: self.last() }
    }
}

#[async_trait]
impl WriteJournal for Notes {
    async fn draft_created(&self, id: &DestId) -> Result<(), MailError> {
        if let Some(class) = self.fails {
            let code = ErrorCode::new("engine:test");
            return Err(MailError { class, code });
        }
        *self.last.lock().unwrap() = Some(id.clone());
        Ok(())
    }
}

struct Mail {
    raw: Bytes,
    meta: MessageMeta,
    key: MigrationKey,
}

impl Mail {
    fn new(raw: Vec<u8>, message_id: Option<&str>) -> Self {
        let from_id = message_id.and_then(IdentityKey::from_message_id);
        let identity = from_id.unwrap_or_else(|| IdentityKey::stored("h2:0".into()));
        let received = httpdate::parse_http_date("Fri, 01 May 2026 09:30:00 GMT").unwrap();
        Self {
            raw: raw.into(),
            key: MigrationKey::new(&identity, &path(&["Projects"]), 1),
            meta: MessageMeta {
                at: SourceRef("1:1".into()),
                identity,
                message_id: message_id.map(str::to_owned),
                received_at: Some(received.into()),
                subject: None,
                flags: Flags::default(),
                labels: Vec::new(),
                size: None,
                attachments: Attachments::Unknown,
                kind: ItemKind::Mail,
            },
        }
    }

    /// With one attachment of that size, or none.
    fn with_file(size: Option<usize>) -> Self {
        let files: Vec<_> = size.map(|size| ("big.bin", size)).into_iter().collect();
        Self::new(message(Some(MID), "s", "hello", &files), Some(MID))
    }

    fn small() -> Self {
        Self::with_file(None)
    }

    /// The same Message-ID from another source folder.
    fn elsewhere(mut self) -> Self {
        self.key = MigrationKey::new(&self.meta.identity, &path(&["Other"]), 1);
        self
    }
}

fn path(names: &[&str]) -> FolderPath {
    FolderPath(names.iter().map(|name| (*name).to_owned()).collect())
}

/// Bytes that are no text, so that a wrong cut or order shows.
fn noise(size: usize) -> Vec<u8> {
    let next = |at: &mut u32| {
        *at = at.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        Some(at.to_be_bytes()[0])
    };
    std::iter::repeat_with({
        let mut at = 7;
        move || next(&mut at).unwrap()
    })
    .take(size)
    .collect()
}

fn base64_lines(bytes: &[u8]) -> String {
    let mut text = String::new();
    for line in bytes.chunks(57) {
        _ = write!(text, "{}\r\n", STANDARD.encode(line));
    }
    text
}

fn count(requests: &[String], start: &str) -> usize {
    requests
        .iter()
        .filter(|line| line.starts_with(start))
        .count()
}

/// The method and the last part of the path of each request.
fn calls(requests: &[String]) -> Vec<String> {
    let short = |line: &String| {
        let (method, path) = line.split_once(' ').unwrap();
        let path = path.split('?').next().unwrap();
        let last = path.rsplit('/').next().unwrap();
        // An id.
        let last = if last.starts_with("AAMk") { "*" } else { last };
        format!("{method} {last}")
    };
    requests.iter().map(short).collect()
}

#[track_caller]
fn assert_error<T>(result: Result<T, MailError>, code: &str, class: ErrorClass) {
    let error = result.err().unwrap();
    assert_eq!((error.code.as_str(), error.class), (code, class));
}

#[track_caller]
fn created(done: Done) -> DestId {
    match done.unwrap() {
        Written::Created(id) => id,
        Written::AlreadyThere(id) => panic!("{id:?} was there already"),
    }
}

async fn entries(setup: &Setup) -> Vec<DestEntry> {
    let mailbox: &dyn MailDestination = &setup.mailbox;
    mailbox.list_entries(&setup.to).try_collect().await.unwrap()
}

/// The entries, and then the files of each one.
async fn entries_with_files(setup: &Setup) -> Vec<DestEntry> {
    let mut listed = entries(setup).await;
    let mailbox: &dyn MailDestination = &setup.mailbox;
    for entry in &mut listed {
        let files = mailbox.attachments_of(&setup.to, &entry.id).await;
        entry.attachments = files.unwrap();
    }
    listed
}

fn attachment_names(entry: &DestEntry) -> Vec<&str> {
    let Attachments::Known(files) = &entry.attachments else {
        panic!("not asked for");
    };
    files.iter().map(|f| f.name.as_deref().unwrap()).collect()
}

const IMPORT: &str = "POST /messages";
const SESSION: &str = "POST /attachments/createUploadSession";
const FILE: &str = "POST /attachments";
const PUT: &str = "PUT *";
const PATCH: &str = "PATCH /messages/*";
const MOVE: &str = "POST /move";

#[tokio::test]
async fn a_small_message_costs_three_requests() {
    let setup = Setup::new().await;
    let before = setup.mark();
    let id = created(setup.first(&Mail::small()).await);
    let requests = setup.requests(before);
    assert_eq!(calls(&requests), ["POST messages", "PATCH *", "POST move"]);
    assert_eq!(setup.target()[0].id, id.0);
    setup.assert_clean(1);
}

#[tokio::test]
async fn g28_a_repeat_after_any_lost_call_leaves_one_copy() {
    let mail = Mail::with_file(Some(BIG));
    for call in [IMPORT, SESSION, PUT, PATCH, MOVE] {
        for fault in [Fault::ApplyThenDrop, Fault::DropConnection] {
            let case = format!("{call} {fault:?}");
            let setup = Setup::new().await;
            setup.fake.fault(call, 1, fault);
            let notes = Notes::default();
            if let Err(error) = setup.write(&mail, Attempt::First, &notes).await {
                assert_eq!(error.class, TRANSIENT, "{case}");
                setup.write(&mail, notes.repeat(), &notes).await.unwrap();
            }
            let there = setup.target();
            assert_eq!(there.len(), 1, "{case}");
            assert_eq!(there[0].attachments, ["big.bin"], "{case}");
            assert_eq!(there[0].migration_key, Some(mail.key.to_hex()), "{case}");
            assert_eq!(there[0].received.as_deref(), Some(RECEIVED), "{case}");
            setup.assert_clean(1);
        }
    }

    // Nobody can save the id, so the draft goes at once.
    let setup = Setup::new().await;
    let before = setup.mark();
    let notes = Notes {
        fails: Some(ErrorClass::Interrupted),
        ..Notes::default()
    };
    let done = setup.write(&mail, Attempt::First, &notes).await;
    assert_error(done, "engine:test", ErrorClass::Interrupted);
    let requests = calls(&setup.requests(before));
    assert_eq!(requests, ["POST messages", "POST permanentDelete"]);
    setup.assert_clean(0);

    let id = created(setup.first(&mail).await);
    let before = setup.mark();
    let repeat = Attempt::Repeat { draft: None };
    let done = setup.write(&mail, repeat, &Notes::default()).await;
    assert_eq!(done, Ok(Written::AlreadyThere(id)));
    assert_eq!(count(&setup.requests(before), "POST "), 0);
    setup.assert_clean(1);
}

#[tokio::test]
async fn a_lost_import_goes_on_with_its_own_draft() {
    let setup = Setup::new().await;
    let notes = Notes::default();
    setup.fake.fault(IMPORT, 1, Fault::ApplyThenDrop);
    let id = created(setup.write(&Mail::small(), Attempt::First, &notes).await);
    assert_eq!(notes.last(), Some(id));
    assert_eq!(count(&setup.requests(0), "POST /messages"), 2);
    setup.assert_clean(1);

    // Without a Message-ID nobody can look for it.
    let setup = Setup::new().await;
    setup.fake.fault(IMPORT, 1, Fault::DropConnection);
    let before = setup.mark();
    let nameless = Mail::new(message(None, "s", "hello", &[]), None);
    let done = setup.first(&nameless).await;
    assert_error(done, "graph:connection-lost", TRANSIENT);
    assert_eq!(calls(&setup.requests(before)), ["POST messages"]);
}

#[tokio::test]
async fn a_message_id_with_a_quote_is_found() {
    // Vector 15: no brackets, and a single quote.
    let setup = Setup::new().await;
    let raw = message(Some("<o'brien@x.com>"), "s", "hello", &[]);
    setup.fake.fault(IMPORT, 1, Fault::ApplyThenDrop);
    let mail = Mail::new(raw, Some("o'brien@x.com"));
    created(setup.first(&mail).await);
    let filter = "$filter=internetMessageId%20eq%20%27%3Co%27%27brien%40x.com%3E%27&";
    assert!(setup.requests(0).iter().any(|line| line.contains(filter)));
    setup.assert_clean(1);
}

/// The user drags a message to another folder.
async fn user_moves(setup: &Setup, id: &str, folder: &str) {
    let base = setup.fake.urls().graph;
    let post = |url: String, kind: &str, body: String| {
        let request = reqwest::Client::new().post(url).body(body);
        request.header("content-type", kind)
    };
    let form = format!(
        "grant_type=client_credentials&scope=https%3A%2F%2Fgraph.microsoft.com%2F.default\
         &client_id={}&client_secret=fake~client%2Bsecret%261%3D",
        FakeGraph::CLIENT
    );
    let url = format!("{base}/{}/oauth2/v2.0/token", FakeGraph::TENANT);
    let answer = post(url, "application/x-www-form-urlencoded", form).send();
    let answer = answer.await.unwrap().bytes().await.unwrap();
    let answer: Value = serde_json::from_slice(&answer).unwrap();
    let url = format!("{base}/v1.0/users/{USER}/messages/{id}/move");
    let to = json!({ "destinationId": folder }).to_string();
    let answer = post(url, "application/json", to)
        .bearer_auth(answer["access_token"].as_str().unwrap())
        .header("prefer", "IdType=\"ImmutableId\"")
        .send();
    assert_eq!(answer.await.unwrap().status(), 201);
}

#[tokio::test]
async fn a_half_draft_that_the_user_moved_is_not_done() {
    let mail = Mail::with_file(Some(BIG));
    for place in [&["Deleted Items"][..], &TARGET] {
        let (setup, notes) = (Setup::new().await, Notes::default());
        setup.fake.fault(PUT, 1, Fault::Status(502));
        let done = setup.write(&mail, Attempt::First, &notes).await;
        assert_error(done, "graph:502:BadGateway", TRANSIENT);
        let half = notes.last().unwrap().0;
        let folder = setup.fake.add_folder(USER, place);
        user_moves(&setup, &half, &folder).await;

        let id = created(setup.write(&mail, notes.repeat(), &notes).await).0;
        let there = setup.target();
        let ours = there.iter().find(|m| m.id == id).unwrap();
        assert_eq!(ours.attachments, ["big.bin"], "{place:?}");
        assert_eq!(ours.migration_key, Some(mail.key.to_hex()), "{place:?}");
        // What a user has put somewhere stays there.
        let kept = setup.fake.folder(USER, place);
        assert!(kept.iter().any(|m| m.id == half), "{place:?}");
        assert_eq!(setup.drafts().len(), 0, "{place:?}");
    }
}

#[tokio::test]
async fn a_finished_message_that_the_user_moved_is_done() {
    let (setup, notes) = (Setup::new().await, Notes::default());
    let mail = Mail::small();
    let id = created(setup.write(&mail, Attempt::First, &notes).await);
    // The folder is newer than the tree.
    let folder = setup.fake.add_folder(USER, &["Elsewhere", "New"]);
    user_moves(&setup, &id.0, &folder).await;

    // Without the folders nobody can say where it is.
    setup
        .fake
        .fault("GET /mailFolders/inbox", 1, Fault::Status(502));
    let done = setup.write(&mail, notes.repeat(), &notes).await;
    assert_error(done, "graph:502:BadGateway", TRANSIENT);

    let before = setup.mark();
    let done = setup.write(&mail, notes.repeat(), &notes).await;
    assert_eq!(done, Ok(Written::AlreadyThere(id.clone())));
    let again = setup.mark();
    let done = setup.write(&mail, notes.repeat(), &notes).await;
    assert_eq!(done, Ok(Written::AlreadyThere(id)));
    assert_eq!(count(&setup.requests(before), "POST "), 0);
    let calls = calls(&setup.requests(again));
    let expected = ["GET messages", "GET messages", "GET messages"];
    // Each filtered list has two pages. Then the message and Drafts, and no folder list.
    assert_eq!(calls[..3], expected);
    assert_eq!(calls.len(), 6);
    setup.assert_clean(0);
}

#[tokio::test]
async fn a_removed_draft_is_not_done() {
    let mail = Mail::with_file(Some(BIG));
    for (call, code) in [
        (SESSION, "graph:attachment-upload-failed"),
        (PATCH, "graph:400:ErrorInvalidRequest"),
    ] {
        let (setup, notes) = (Setup::new().await, Notes::default());
        setup.fake.fault(call, 1, Fault::Status(400));
        let done = setup.write(&mail, Attempt::First, &notes).await;
        assert_error(done, code, ErrorClass::Rejected);
        setup.assert_clean(0);
        created(setup.write(&mail, notes.repeat(), &notes).await);
        assert_eq!(setup.target()[0].attachments, ["big.bin"], "{call}");
        setup.assert_clean(1);
    }
}

#[tokio::test]
async fn a_refused_move_keeps_the_finished_draft() {
    let mail = Mail::with_file(Some(BIG));
    for with_id in [true, false] {
        let (setup, notes) = (Setup::new().await, Notes::default());
        setup.fake.fault(MOVE, 1, Fault::Status(400));
        let done = setup.write(&mail, Attempt::First, &notes).await;
        assert_error(done, "graph:400:ErrorInvalidRequest", ErrorClass::Rejected);
        let sent = calls(&setup.requests(0));
        assert!(!sent.contains(&"POST permanentDelete".to_owned()));
        let drafts = setup.drafts();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].migration_key, Some(mail.key.to_hex()));
        assert_eq!(drafts[0].attachments, ["big.bin"]);
        assert_eq!(setup.target().len(), 0);

        let id = notes.last().unwrap();
        let draft = with_id.then(|| id.clone());
        let before = setup.mark();
        let done = setup.write(&mail, Attempt::Repeat { draft }, &notes).await;
        assert_eq!(done, Ok(Written::AlreadyThere(id)));
        let sent = calls(&setup.requests(before));
        let sent: Vec<_> = sent.iter().filter(|c| !c.starts_with("GET ")).collect();
        assert_eq!(sent, ["POST move"]);
        assert_eq!(setup.target()[0].attachments, ["big.bin"]);
        setup.assert_clean(1);
    }
}

#[tokio::test]
async fn a_finished_draft_is_only_moved() {
    let mail = Mail::with_file(Some(BIG));
    for with_id in [true, false] {
        let (setup, notes) = (Setup::new().await, Notes::default());
        setup.fake.fault(MOVE, 1, Fault::Status(502));
        let done = setup.write(&mail, Attempt::First, &notes).await;
        assert_error(done, "graph:502:BadGateway", TRANSIENT);
        let id = notes.last().unwrap();
        let repeat = || Attempt::Repeat {
            draft: with_id.then(|| id.clone()),
        };
        let before = setup.mark();
        // Whatever the move says, a finished message is not removed here.
        setup.fake.fault(MOVE, 1, Fault::Status(400));
        let done = setup.write(&mail, repeat(), &notes).await;
        assert_error(done, "graph:400:ErrorInvalidRequest", ErrorClass::Rejected);
        assert_eq!(setup.drafts().len(), 1);

        let done = setup.write(&mail, repeat(), &notes).await;
        assert_eq!(done, Ok(Written::AlreadyThere(id.clone())));
        let calls = calls(&setup.requests(before));
        let posts: Vec<_> = calls.iter().filter(|c| !c.starts_with("GET ")).collect();
        assert_eq!(posts, ["POST move", "POST move"]);
        assert_eq!(setup.target()[0].attachments, ["big.bin"]);
        setup.assert_clean(1);
    }

    // The target folder is gone: the next `ensure_folder` reads the folders again.
    let (setup, notes) = (Setup::new().await, Notes::default());
    setup.fake.fault(MOVE, 1, Fault::Status(502));
    _ = setup.write(&mail, Attempt::First, &notes).await;
    setup.fake.fault(MOVE, 1, Fault::Status(404));
    let done = setup.write(&mail, notes.repeat(), &notes).await;
    assert_error(done, "graph:404:ErrorItemNotFound", ErrorClass::Rejected);
    let before = setup.mark();
    setup.mailbox.ensure_folder(&path(&TARGET)).await.unwrap();
    assert!(setup.mark() > before);
}

#[tokio::test]
async fn a_half_draft_is_removed_before_a_second_one_is_made() {
    let (setup, notes) = (Setup::new().await, Notes::default());
    let mail = Mail::small();
    setup.fake.fault(PATCH, 1, Fault::DropConnection);
    let done = setup.write(&mail, Attempt::First, &notes).await;
    assert_error(done, "graph:connection-lost", TRANSIENT);
    setup
        .fake
        .fault("POST /permanentDelete", 1, Fault::Status(502));
    let done = setup.write(&mail, notes.repeat(), &notes).await;
    assert_error(done, "graph:502:BadGateway", TRANSIENT);
    assert_eq!((setup.target().len(), setup.drafts().len()), (0, 1));
    created(setup.write(&mail, notes.repeat(), &notes).await);
    setup.assert_clean(1);
}

/// A mailbox with the folders Drafts and Mine, where both searches for our key find nothing. The
/// GET of the saved message answers with `saved`, its removal with `removed`.
async fn with_saved(saved: (u16, Value), removed: (u16, Value)) -> (Done, Vec<String>) {
    let (urls, seen) = scripted(move |method, path| match method.as_str() {
        "GET" if path.ends_with("/messages") => (200, json!({"value": []})),
        "GET" if path.ends_with("/mailFolders") => (200, json!({"value": [{"id": "Mine"}]})),
        "GET" if path.ends_with("/drafts") => (200, json!({"id": "Drafts"})),
        "GET" if path.ends_with("/childFolders") => (200, json!({"value": []})),
        "GET" if path.contains("/mailFolders/") => (200, json!({"id": "Inbox"})),
        "GET" => saved.clone(),
        "POST" if path.ends_with("/permanentDelete") => removed.clone(),
        _ => (201, json!({"id": "new"})),
    })
    .await;
    let mailbox = open(&urls, Duration::from_secs(30));
    let to = folder("AAMkFolder=", FolderRole::None);
    let notes = Notes::default();
    let repeat = Attempt::Repeat {
        draft: Some(DestId("saved".into())),
    };
    let done = write(&mailbox, &to, &Mail::small(), repeat, &notes).await;
    let changes = calls(&seen.lock().unwrap());
    let changes = changes.into_iter().filter(|call| !call.starts_with("GET "));
    (done, changes.collect())
}

fn refusal(code: &str) -> Value {
    json!({"error": {"code": code, "message": ""}})
}

#[tokio::test]
async fn our_key_and_not_the_folder_says_what_a_saved_message_is() {
    let ours = Mail::small().key.to_hex();
    let other = Mail::small().elsewhere().key.to_hex();
    let saved = |folder: &str, key: Option<&String>| {
        let mut shown = json!({"id": "saved", "parentFolderId": folder});
        if let Some(key) = key {
            shown["singleValueExtendedProperties"] = json!([{"id": KEY, "value": key}]);
        }
        (200, shown)
    };
    let there = |id: &str| Ok(Written::AlreadyThere(DestId(id.into())));
    let new = || Ok(Written::Created(DestId("new".into())));
    let write = ["POST messages", "PATCH new", "POST move"];
    let again = ["POST permanentDelete", write[0], write[1], write[2]];
    for (case, answer, expected, changes) in [
        // The search can be behind the message itself.
        (
            "finished in Drafts",
            saved("Drafts", Some(&ours)),
            there("new"),
            &["POST move"][..],
        ),
        ("half", saved("Drafts", None), new(), &again),
        ("moved", saved("Mine", Some(&ours)), there("saved"), &[]),
        ("half and moved", saved("Mine", None), new(), &write),
        ("removed", saved("Purges", Some(&ours)), new(), &write),
        ("half and removed", saved("Purges", None), new(), &write),
        ("other row", saved("Drafts", Some(&other)), new(), &write),
        ("other, moved", saved("Mine", Some(&other)), new(), &write),
        (
            "unknown",
            (404, refusal("ErrorItemNotFound")),
            new(),
            &write,
        ),
        (
            "no id",
            (400, refusal("ErrorInvalidIdMalformed")),
            new(),
            &write,
        ),
    ] {
        let (done, seen) = with_saved(answer, (204, json!({}))).await;
        assert_eq!(done, expected, "{case}");
        assert_eq!(seen, changes, "{case}");
    }

    let refused = "graph:400:ErrorInvalidRequest";
    let answer = (400, refusal("ErrorInvalidRequest"));
    let (done, changes) = with_saved(answer, (204, json!({}))).await;
    assert_error(done, refused, ErrorClass::Rejected);
    assert_eq!(changes.len(), 0);
    // One does not say where the message is. The other is a 404 without a code, as from a proxy or
    // with a cut body, and says nothing about the message.
    for answer in [(200, json!({"id": "saved"})), (404, json!({}))] {
        let (done, changes) = with_saved(answer, (204, json!({}))).await;
        assert_error(done, "graph:connection-lost", TRANSIENT);
        assert_eq!(changes.len(), 0);
    }

    // The user was faster than the removal of a half draft.
    let gone = (404, refusal("ErrorItemNotFound"));
    let (done, changes) = with_saved(saved("Drafts", None), gone).await;
    assert_eq!(done, new());
    assert_eq!(changes, again);
}

#[tokio::test]
async fn a_404_without_a_code_proves_no_removal() {
    for (native, role) in [("Mine", FolderRole::None), ("Drafts", FolderRole::Drafts)] {
        // Id, folder and whether it has our key. A half draft is there.
        let mails = Arc::new(Mutex::new(vec![("half".to_owned(), "Drafts", false)]));
        let (state, refused) = (Arc::clone(&mails), Arc::new(Mutex::new(false)));
        let key = Mail::small().key.to_hex();
        let (urls, seen) = scripted(move |method, path| {
            let mut mails = state.lock().unwrap();
            let id = path.split("/messages/").nth(1).unwrap_or_default();
            let id = id.split('/').next().unwrap();
            let at = mails.iter().position(|mail| mail.0 == id);
            match (method.as_str(), at) {
                ("GET", None) if path.ends_with("/messages") => {
                    let folder = path.rsplit('/').nth(1).unwrap();
                    let found = mails
                        .iter()
                        .filter(|mail| mail.2 && mail.1.eq_ignore_ascii_case(folder));
                    let found: Vec<_> = found.map(|mail| json!({"id": mail.0})).collect();
                    (200, json!({ "value": found }))
                }
                ("GET", None) if path.ends_with("/drafts") => (200, json!({"id": "Drafts"})),
                ("GET", Some(at)) => {
                    let (id, folder, ours) = &mails[at];
                    let mut shown = json!({"id": id, "parentFolderId": folder});
                    if *ours {
                        shown["singleValueExtendedProperties"] = json!([{"id": KEY, "value": key}]);
                    }
                    (200, shown)
                }
                ("POST", None) if path.ends_with("/messages") => {
                    mails.push(("new".into(), "Drafts", false));
                    (201, json!({"id": "new"}))
                }
                ("PATCH", Some(at)) => {
                    mails[at].2 = true;
                    (200, json!({}))
                }
                ("POST", Some(at)) if path.ends_with("/move") => {
                    mails[at].1 = "Mine";
                    (201, json!({"id": id}))
                }
                ("POST", Some(_)) if !std::mem::replace(&mut *refused.lock().unwrap(), true) => {
                    (404, json!({}))
                }
                ("POST", Some(at)) => {
                    mails.remove(at);
                    (204, json!({}))
                }
                _ => (404, refusal("ErrorItemNotFound")),
            }
        })
        .await;
        let mailbox = open(&urls, Duration::from_secs(30));
        let to = folder(native, role);
        let notes = Notes::default();
        *notes.last.lock().unwrap() = Some(DestId("half".into()));

        let done = write(&mailbox, &to, &Mail::small(), notes.repeat(), &notes).await;
        assert_error(done, "graph:connection-lost", TRANSIENT);
        assert_eq!(count(&seen.lock().unwrap(), "POST "), 1, "{native}");
        assert_eq!(mails.lock().unwrap().len(), 1, "{native}");

        created(write(&mailbox, &to, &Mail::small(), notes.repeat(), &notes).await);
        assert_eq!(*mails.lock().unwrap(), [("new".to_owned(), native, true)]);
    }
}

#[tokio::test]
async fn a_row_never_takes_the_draft_of_another_row() {
    let setup = Setup::new().await;
    let file = |name, size| {
        let raw = message(Some(MID), "s", "hello", &[(name, size)]);
        Mail::new(raw, Some(MID))
    };
    let (a, b) = (file("a.bin", BIG), file("b.bin", BIG).elsewhere());
    let (notes_a, notes_b) = (Notes::default(), Notes::default());
    setup.fake.fault(PATCH, 1, Fault::Status(502));
    let done = setup.write(&a, Attempt::First, &notes_a).await;
    assert_error(done, "graph:502:BadGateway", TRANSIENT);
    setup.fake.fault(IMPORT, 1, Fault::Status(502));
    let done = setup.write(&b, Attempt::First, &notes_b).await;
    assert_error(done, "graph:502:BadGateway", TRANSIENT);
    assert_eq!(notes_b.last(), None);
    for (mail, notes) in [(&a, &notes_a), (&b, &notes_b)] {
        setup.write(mail, notes.repeat(), notes).await.unwrap();
    }
    let there = setup.target();
    let found: Vec<_> = there
        .iter()
        .map(|m| (m.migration_key.clone().unwrap(), m.attachments.clone()))
        .collect();
    let expected = [(&a, "a.bin"), (&b, "b.bin")];
    let expected = expected.map(|(mail, name)| (mail.key.to_hex(), vec![name.to_owned()]));
    assert_eq!(found, expected);
    setup.assert_clean(2);
}

#[tokio::test(start_paused = true)]
async fn a_row_never_takes_a_draft_that_another_row_made_late() {
    let file = |name| {
        let raw = message(Some(MID), "s", name, &[(name, 100)]);
        Mail::new(raw, Some(MID))
    };
    let (a, b) = (file("a.bin"), file("b.bin").elsewhere());
    // The rows whose import got no answer, in order. The draft of the last one comes only after
    // that row has looked for it. Then the import of `next` gets no answer.
    for (before, next, may_take_it) in [
        (&[&a][..], &a, true),
        (&[&a], &b, false),
        // Now the late draft could be of either.
        (&[&a, &b], &a, false),
        (&[&a, &b], &b, false),
    ] {
        let setup = Setup::short().await;
        let notes = Notes::default();
        let (late, others) = before.split_last().unwrap();
        for other in others {
            setup.fake.fault(IMPORT, 1, Fault::Status(504));
            let done = setup.write(other, Attempt::First, &notes).await;
            assert_error(done, "graph:504:GatewayTimeout", TRANSIENT);
        }
        let delay = Fault::Delay(Duration::from_secs(10));
        setup.fake.fault(IMPORT, 1, delay);
        let done = setup.write(late, Attempt::First, &notes).await;
        assert_error(done, "graph:timeout", TRANSIENT);
        while setup.drafts().is_empty() {
            sleep(Duration::from_millis(20)).await;
        }
        setup.fake.fault(IMPORT, 1, Fault::Status(504));
        let done = setup.write(next, notes.repeat(), &notes).await;
        if may_take_it {
            created(done);
            assert_eq!(setup.target()[0].attachments, ["a.bin"]);
            setup.assert_clean(1);
        } else {
            assert_error(done, "graph:504:GatewayTimeout", TRANSIENT);
            assert_eq!(notes.last(), None);
        }
    }
}

/// The import of A is done, and the answer only says "later".
async fn put_off(setup: &Setup, a: &Mail, notes: &Notes) {
    let fault = Fault::ApplyThenStatus(503, "1".into());
    setup.fake.fault(IMPORT, 1, fault);
    let before = setup.mark();
    let done = setup.write(a, Attempt::First, notes).await;
    let retry_after = Some(Duration::from_secs(1));
    let class = ErrorClass::Throttled { retry_after };
    assert_error(done, "graph:503:ServiceUnavailable", class);
    // The server asked for a wait, so nothing looks for the draft.
    assert_eq!(calls(&setup.requests(before)), ["POST messages"]);
    assert_eq!(setup.drafts().len(), 1);
}

#[tokio::test]
async fn a_row_never_takes_a_draft_whose_import_was_put_off() {
    let mail = |text| Mail::new(message(Some(MID), "s", text, &[]), Some(MID));
    let (a, b) = (mail("text of A"), mail("text of B").elsewhere());
    let (setup, notes_a, notes_b) = (Setup::new().await, Notes::default(), Notes::default());
    put_off(&setup, &a, &notes_a).await;
    created(setup.write(&a, notes_a.repeat(), &notes_a).await);

    setup.fake.fault(IMPORT, 1, Fault::DropConnection);
    let done = setup.write(&b, Attempt::First, &notes_b).await;
    assert_error(done, "graph:connection-lost", TRANSIENT);
    created(setup.write(&b, notes_b.repeat(), &notes_b).await);

    let there = setup.target();
    let found: Vec<_> = there
        .iter()
        .map(|m| (m.migration_key.clone().unwrap(), m.mime.clone()))
        .collect();
    let expected = [&a, &b].map(|mail| (mail.key.to_hex(), mail.raw.to_vec()));
    assert_eq!(found, expected);
    setup.assert_nothing_deleted();
}

#[tokio::test]
async fn the_letter_case_of_a_message_id_makes_no_other_row() {
    let mail = |id| Mail::new(message(Some(id), "s", "hello", &[]), Some(id));
    let (a, b) = (mail("<ABC@x>"), mail("<abc@x>").elsewhere());
    assert_eq!(a.meta.identity, b.meta.identity);
    // Graph still gets the id as it is.
    let setup = Setup::new().await;
    setup.fake.fault(IMPORT, 1, Fault::ApplyThenDrop);
    created(setup.first(&a).await);

    let (setup, notes) = (Setup::new().await, Notes::default());
    put_off(&setup, &a, &notes).await;
    // B cannot know whose draft it finds.
    setup.fake.fault(IMPORT, 1, Fault::ApplyThenDrop);
    let done = setup.write(&b, Attempt::First, &notes).await;
    assert_error(done, "graph:connection-lost", TRANSIENT);
}

#[tokio::test(start_paused = true)]
async fn a_draft_whose_removal_can_still_come_is_not_done() {
    const REMOVE: &str = "POST /permanentDelete";
    let late = |secs| Fault::Delay(Duration::from_secs(secs));
    let mail = Mail::small();
    let key = Some(mail.key.to_hex());

    // A second removal is refused, and the first one can still come.
    let (setup, notes) = (Setup::short().await, Notes::default());
    setup.fake.fault(PATCH, 1, late(12));
    setup.fake.fault(REMOVE, 1, late(20));
    setup.fake.fault(REMOVE, 1, Fault::Status(403));
    let done = setup.write(&mail, Attempt::First, &notes).await;
    assert_error(done, "graph:timeout", TRANSIENT);
    let done = setup.write(&mail, notes.repeat(), &notes).await;
    assert_error(done, "graph:timeout", TRANSIENT);
    let done = setup.write(&mail, notes.repeat(), &notes).await;
    assert_error(done, "graph:403:ErrorAccessDenied", ErrorClass::Fatal);
    while setup.drafts()[0].migration_key.is_none() {
        sleep(Duration::from_millis(20)).await;
    }
    created(setup.write(&mail, notes.repeat(), &notes).await);
    sleep(Duration::from_secs(20)).await;
    setup.assert_clean(1);

    // The PATCH comes late, too, so that the draft gets our key while it waits for its removal.
    for in_drafts in [false, true] {
        let (setup, notes) = (Setup::short().await, Notes::default());
        let drafts = drafts_of(&setup).await;
        let to = if in_drafts { &drafts } else { &setup.to };
        setup.fake.fault(PATCH, 1, late(12));
        setup.fake.fault(REMOVE, 1, late(20));
        let done = write(&setup.mailbox, to, &mail, Attempt::First, &notes).await;
        assert_error(done, "graph:timeout", TRANSIENT);
        let done = write(&setup.mailbox, to, &mail, notes.repeat(), &notes).await;
        assert_error(done, "graph:timeout", TRANSIENT);
        while setup.drafts()[0].migration_key.is_none() {
            sleep(Duration::from_millis(20)).await;
        }
        created(write(&setup.mailbox, to, &mail, notes.repeat(), &notes).await);
        sleep(Duration::from_secs(20)).await;
        let there = if in_drafts {
            setup.drafts()
        } else {
            setup.target()
        };
        assert_eq!(there.len(), 1);
        assert_eq!(there[0].migration_key, key);
    }

    // A removal that was refused does not come later: the finished draft is only moved.
    let (setup, notes) = (Setup::short().await, Notes::default());
    setup.fake.fault(PATCH, 1, late(12));
    setup.fake.fault(REMOVE, 1, Fault::Status(403));
    let done = setup.write(&mail, Attempt::First, &notes).await;
    assert_error(done, "graph:timeout", TRANSIENT);
    let done = setup.write(&mail, notes.repeat(), &notes).await;
    assert_error(done, "graph:403:ErrorAccessDenied", ErrorClass::Fatal);
    while setup.drafts()[0].migration_key.is_none() {
        sleep(Duration::from_millis(20)).await;
    }
    let id = notes.last().unwrap();
    let done = setup.write(&mail, notes.repeat(), &notes).await;
    assert_eq!(done, Ok(Written::AlreadyThere(id)));
    setup.assert_clean(1);
}

#[tokio::test(start_paused = true)]
async fn a_removal_that_was_put_off_can_still_come() {
    const REMOVE: &str = "POST /permanentDelete";
    let mail = Mail::small();
    let retry_after = Some(Duration::ZERO);
    for fault in [
        Fault::ApplyThenStatus(503, "0".into()),
        Fault::StatusWithRetryAfter(503, "0".into()),
    ] {
        let done_at_once = matches!(fault, Fault::ApplyThenStatus(..));
        let (setup, notes) = (Setup::short().await, Notes::default());
        // Here a late removal finds the message also after it is finished.
        let to = drafts_of(&setup).await;
        let late = Fault::Delay(Duration::from_secs(12));
        setup.fake.fault(PATCH, 1, late);
        setup.fake.fault(REMOVE, 1, fault);
        let done = write(&setup.mailbox, &to, &mail, Attempt::First, &notes).await;
        assert_error(done, "graph:timeout", TRANSIENT);
        let first = notes.last().unwrap();
        let done = write(&setup.mailbox, &to, &mail, notes.repeat(), &notes).await;
        let class = ErrorClass::Throttled { retry_after };
        assert_error(done, "graph:503:ServiceUnavailable", class);
        // The late PATCH gives the draft our key, when it is still there.
        sleep(Duration::from_secs(12)).await;
        let keyed = setup.drafts().iter().any(|m| m.migration_key.is_some());
        assert_eq!(keyed, !done_at_once);

        let done = write(&setup.mailbox, &to, &mail, notes.repeat(), &notes).await;
        // Now the server does the removal that it had put off.
        if setup.drafts().iter().any(|m| m.id == first.0) {
            setup.fake.remove(USER, &["Drafts"], &first.0);
        }
        let there = setup.drafts();
        assert_eq!(there.len(), 1, "at once: {done_at_once}");
        assert_eq!(there[0].migration_key, Some(mail.key.to_hex()));
        assert_eq!(there[0].id, created(done).0);
        setup.assert_nothing_deleted();
    }
}

#[tokio::test(start_paused = true)]
async fn a_removal_from_an_earlier_run_does_not_reach_a_moved_message() {
    let late = |secs| Fault::Delay(Duration::from_secs(secs));
    let mail = Mail::small();
    let (setup, notes) = (Setup::short().await, Notes::default());
    setup.fake.fault(PATCH, 1, late(12));
    setup.fake.fault("POST /permanentDelete", 1, late(20));
    let done = setup.write(&mail, Attempt::First, &notes).await;
    assert_error(done, "graph:timeout", TRANSIENT);
    let done = setup.write(&mail, notes.repeat(), &notes).await;
    assert_error(done, "graph:timeout", TRANSIENT);
    while setup.drafts()[0].migration_key.is_none() {
        sleep(Duration::from_millis(20)).await;
    }

    // The next run knows nothing of the removal.
    let next = open(&setup.fake.urls(), SHORT);
    let id = notes.last().unwrap();
    let done = write(&next, &setup.to, &mail, notes.repeat(), &notes).await;
    assert_eq!(done, Ok(Written::AlreadyThere(id)));
    sleep(Duration::from_secs(20)).await;
    setup.assert_clean(1);
}

#[tokio::test]
async fn an_empty_id_cannot_be_read() {
    for at in ["/messages", "/move"] {
        let (urls, seen) = scripted(move |method, path| match method.as_str() {
            "GET" => (200, json!({"value": []})),
            _ if path.ends_with(at) => (201, json!({"id": ""})),
            _ => (201, json!({"id": "new"})),
        })
        .await;
        let mailbox = open(&urls, Duration::from_secs(30));
        let to = folder("AAMkFolder=", FolderRole::None);
        let notes = Notes::default();
        let done = write(&mailbox, &to, &Mail::small(), Attempt::First, &notes).await;
        assert_error(done, "graph:connection-lost", TRANSIENT);
        assert!(!calls(&seen.lock().unwrap()).contains(&"PATCH ".to_owned()));
    }
}

#[tokio::test]
async fn a_users_own_draft_is_never_deleted() {
    let now = OffsetDateTime::now_utc();
    let hour_ago = utc_seconds(now - Duration::from_hours(1));
    for fault in [Fault::ApplyThenDrop, Fault::DropConnection] {
        let setup = Setup::new().await;
        let theirs = message(Some(MID), "theirs", "not ours", &[]);
        let id = setup
            .fake
            .add_message(USER, &["Drafts"], &theirs, &hour_ago, 9);
        setup.fake.fault(IMPORT, 1, fault);
        let (mail, notes) = (Mail::small(), Notes::default());
        if setup.write(&mail, Attempt::First, &notes).await.is_err() {
            assert_eq!(notes.last(), None);
            setup.write(&mail, notes.repeat(), &notes).await.unwrap();
        }
        let drafts = setup.drafts();
        assert_eq!(drafts.len(), 1);
        assert_eq!((&drafts[0].id, &drafts[0].mime), (&id, &theirs));
        let there = setup.target();
        assert_eq!(there.len(), 1);
        assert_eq!(there[0].mime, mail.raw);
        setup.assert_nothing_deleted();
    }
}

#[tokio::test]
async fn only_a_new_draft_without_our_key_is_taken_for_ours() {
    // One that has our key is a finished message of another source folder.
    let setup = Setup::new().await;
    let drafts = setup.mailbox.ensure_folder(&path(&["Drafts"])).await;
    let drafts = drafts.unwrap();
    let notes = Notes::default();
    let other = Mail::small().elsewhere();
    created(write(&setup.mailbox, &drafts, &other, Attempt::First, &notes).await);
    setup.fake.fault(IMPORT, 1, Fault::DropConnection);
    let done = setup.first(&Mail::small()).await;
    assert_error(done, "graph:connection-lost", TRANSIENT);
    assert_eq!(setup.drafts().len(), 1);

    // Of two that are new enough the newest is ours.
    let setup = Setup::new().await;
    let seconds_ago = |seconds| {
        let ago = Duration::from_secs(seconds);
        utc_seconds(OffsetDateTime::now_utc() - ago)
    };
    let theirs = message(Some(MID), "theirs", "not ours", &[]);
    let add = |seconds| {
        let at = seconds_ago(seconds);
        setup.fake.add_message(USER, &["Drafts"], &theirs, &at, 9)
    };
    let older = add(2);
    setup.fake.fault(IMPORT, 1, Fault::ApplyThenDrop);
    created(setup.first(&Mail::small()).await);
    assert_eq!(setup.target()[0].mime, Mail::small().raw);
    assert_eq!(setup.drafts()[0].id, older);

    // One of a worker that was killed is at least 15 seconds old.
    let setup = Setup::new().await;
    let at = seconds_ago(15);
    setup.fake.add_message(USER, &["Drafts"], &theirs, &at, 9);
    setup.fake.fault(IMPORT, 1, Fault::DropConnection);
    let done = setup.first(&Mail::small()).await;
    assert_error(done, "graph:connection-lost", TRANSIENT);
}

#[tokio::test]
async fn g31_a_failed_attachment_fails_the_message_and_removes_the_draft() {
    let mail = Mail::with_file(Some(BIG));
    for (call, status) in [(SESSION, 400), (PUT, 400)] {
        let setup = Setup::new().await;
        setup.fake.fault(call, 1, Fault::Status(status));
        let done = setup.first(&mail).await;
        assert_error(done, "graph:attachment-upload-failed", ErrorClass::Rejected);
        assert!(!setup.requests(0).iter().any(|r| r.ends_with("/move")));
        setup.assert_clean(0);
    }
    // Any other fault passes, and the draft waits for the repeat. 401 and 403 for a part are about
    // the upload address, which expires. The sign-in is fine.
    for (status, code) in [
        (502, "graph:502:BadGateway"),
        (401, "graph:upload-expired"),
        (403, "graph:upload-expired"),
    ] {
        let (setup, notes) = (Setup::new().await, Notes::default());
        setup.fake.fault(PUT, 1, Fault::Status(status));
        let done = setup.write(&mail, Attempt::First, &notes).await;
        assert_error(done, code, TRANSIENT);
        assert_eq!(setup.drafts().len(), 1);
        created(setup.write(&mail, notes.repeat(), &notes).await);
        setup.assert_clean(1);
    }
}

#[tokio::test]
async fn g35_throttles_and_server_faults_are_never_permanent() {
    let at_once = Some(Duration::ZERO);
    let throttled = ErrorClass::Throttled {
        retry_after: at_once,
    };
    for (fault, code, class) in [
        (
            Fault::StatusWithRetryAfter(429, "0".into()),
            "graph:429:throttled",
            throttled,
        ),
        (Fault::Status(502), "graph:502:BadGateway", TRANSIENT),
        (Fault::DropConnection, "graph:connection-lost", TRANSIENT),
    ] {
        let setup = Setup::new().await;
        setup.fake.fault(IMPORT, 6, fault);
        let (mail, notes) = (Mail::small(), Notes::default());
        let mut attempt = Attempt::First;
        for _ in 0..6 {
            let done = setup.write(&mail, attempt, &notes).await;
            assert_error(done, code, class);
            attempt = notes.repeat();
        }
        created(setup.write(&mail, attempt, &notes).await);
        setup.assert_clean(1);
    }

    // A port that was free a moment ago. The token comes from the fake, only Graph is away.
    let fake = FakeGraph::start().await;
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = free.local_addr().unwrap();
    drop(free);
    let urls = BaseUrls {
        graph: format!("http://{address}"),
        ..fake.urls()
    };
    let mailbox = open(&urls, Duration::from_secs(30));
    let to = folder("AAMkFolder=", FolderRole::None);
    let notes = Notes::default();
    let done = write(&mailbox, &to, &Mail::small(), Attempt::First, &notes).await;
    assert_error(done, "graph:connect-failed", ErrorClass::Unavailable);
}

fn folder(native: &str, role: FolderRole) -> Folder {
    Folder {
        path: path(&["Folder"]),
        native: native.into(),
        role,
        selectable: true,
        hidden: false,
        count: None,
    }
}

#[tokio::test]
async fn a_full_mailbox_is_fatal() {
    let setup = Setup::new().await;
    setup.fake.fault(IMPORT, 1, Fault::Status(507));
    let (before, notes) = (setup.mark(), Notes::default());
    let mail = Mail::with_file(Some(BIG));
    let done = setup.write(&mail, Attempt::First, &notes).await;
    assert_error(done, "graph:over-quota", ErrorClass::Fatal);
    assert_eq!(calls(&setup.requests(before)), ["POST messages"]);
    assert_eq!(notes.last(), None);

    setup.fake.fault(SESSION, 1, Fault::Status(507));
    let done = setup.first(&mail).await;
    assert_error(done, "graph:over-quota", ErrorClass::Fatal);
    setup.assert_clean(0);
}

#[tokio::test]
async fn o02_every_write_goes_through_graph_v1() {
    let setup = Setup::new().await;
    created(setup.first(&Mail::small()).await);
    let mail = Mail::with_file(Some(BIG)).elsewhere();
    created(setup.first(&mail).await);
    let mut parts = 0;
    for line in setup.fake.requests() {
        assert!(!line.contains("EWS") && !line.contains("/beta/"), "{line}");
        let (method, path) = line.split_once(' ').unwrap();
        match method {
            "PUT" => {
                // The address of the session, with its token.
                assert!(path.starts_with("/upload/AAMkSession"), "{line}");
                assert!(path.ends_with("?authtoken=***"), "{line}");
                parts += 1;
            }
            "POST" if path.ends_with("/oauth2/v2.0/token") => {}
            "POST" | "PATCH" => assert!(path.starts_with("/v1.0/users/"), "{line}"),
            other => assert_eq!(other, "GET", "{line}"),
        }
    }
    assert_eq!(parts, 2);
    setup.assert_clean(2);
}

#[tokio::test]
async fn graph_new_1_the_original_date_is_set_before_the_move() {
    let setup = Setup::new().await;
    let mut mail = Mail::small();
    created(setup.first(&mail).await);
    assert_eq!(setup.target()[0].received.as_deref(), Some(RECEIVED));
    let calls = calls(&setup.requests(0));
    let at = |call| calls.iter().position(|has| has == call).unwrap();
    assert!(at("PATCH *") < at("POST move"));

    mail.meta.received_at = None;
    created(setup.first(&mail).await);
    let bodies = setup.fake.json_bodies(PATCH);
    let ids = |body: &Value| {
        let properties = body["singleValueExtendedProperties"].as_array().unwrap();
        let ids = properties.iter().map(|p| p["id"].as_str().unwrap());
        ids.map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(ids(&bodies[0]), [KEY, "SystemTime 0x0E06"]);
    assert_eq!(ids(&bodies[1]), [KEY]);
}

const SHORT: Duration = Duration::from_secs(5);
const SLOW: Fault = Fault::Delay(Duration::from_secs(20));

#[tokio::test(start_paused = true)]
async fn graph_new_2_a_slow_upload_fails_one_message_not_the_run() {
    let setup = Setup::short().await;
    setup.fake.fault(PUT, 1, SLOW);
    let notes = Notes::default();
    let slow = Mail::with_file(Some(BIG));
    let done = setup.write(&slow, Attempt::First, &notes).await;
    assert_error(done, "graph:timeout", TRANSIENT);
    created(setup.first(&Mail::small().elsewhere()).await);
    let patient = open(&setup.fake.urls(), Duration::from_secs(30));
    created(write(&patient, &setup.to, &slow, notes.repeat(), &notes).await);
    setup.assert_clean(2);
}

#[tokio::test(start_paused = true)]
async fn wrk_new_10_a_timeout_is_transient_not_a_cancel() {
    let setup = Setup::short().await;
    setup.fake.fault(IMPORT, 1, SLOW);
    let done = setup.first(&Mail::small()).await;
    assert_error(done, "graph:timeout", TRANSIENT);
}

#[tokio::test]
async fn graph_new_4_flag_and_categories_arrive() {
    let setup = Setup::new().await;
    let mut mail = Mail::small();
    mail.meta.flags.seen = true;
    mail.meta.flags.flagged = true;
    mail.meta.labels = vec!["Work".into(), "2026".into()];
    created(setup.first(&mail).await);
    created(setup.first(&Mail::small().elsewhere()).await);
    let bodies = setup.fake.json_bodies(PATCH);
    assert_eq!(bodies.len(), 2);
    let properties = |mail: &Mail| {
        json!([
            {"id": KEY, "value": mail.key.to_hex()},
            {"id": "SystemTime 0x0E06", "value": RECEIVED},
        ])
    };
    let expected = json!({
        "isRead": true,
        "flag": {"flagStatus": "flagged"},
        "categories": ["Work", "2026"],
        "singleValueExtendedProperties": properties(&mail),
    });
    assert_eq!(bodies[0], expected);
    let expected = json!({
        "isRead": false,
        "flag": {"flagStatus": "notFlagged"},
        "categories": [],
        "singleValueExtendedProperties": properties(&Mail::small().elsewhere()),
    });
    assert_eq!(bodies[1], expected);
    assert_eq!([0, 1].map(|at| setup.target()[at].read), [true, false]);
}

#[tokio::test]
async fn graph_new_6_an_attached_email_is_sent_as_an_eml_file() {
    let setup = Setup::new().await;
    let line = "y".repeat(74) + "\r\n";
    let inner = |subject: &str| {
        let head = format!("From: a@example.com\r\nSubject: {subject}\r\n\r\n");
        let lines = (5_000_000 - head.len()) / line.len();
        let mut mail = head + &line.repeat(lines);
        mail.push_str(&"z".repeat(5_000_000 - mail.len()));
        mail
    };
    let around = |subject: &str| {
        format!(
            "Message-ID: {MID}\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\nhello\r\n\
             --b\r\nContent-Type: message/rfc822\r\n\r\n{}\r\n--b--\r\n",
            inner(subject)
        )
    };
    let mail = Mail::new(around("Offer").into(), Some(MID));
    created(setup.first(&mail).await);
    let sessions = setup.fake.json_bodies(SESSION);
    assert_eq!(sessions.len(), 1);
    let item = &sessions[0]["AttachmentItem"];
    assert_eq!(item["name"], "Offer.eml");
    assert_eq!(item["contentType"], "message/rfc822");
    assert_eq!(item["size"], 5_000_000);
    assert_eq!(setup.target()[0].attachments, ["Offer.eml"]);
    assert_eq!(
        attachment_names(&entries_with_files(&setup).await[0]),
        ["Offer"]
    );

    // It has the ending already.
    let mail = Mail::new(around("Old.EML").into(), Some(MID)).elsewhere();
    created(setup.first(&mail).await);
    assert_eq!(setup.target()[1].attachments, ["Old.EML"]);
    let listed = entries_with_files(&setup).await;
    assert_eq!(attachment_names(&listed[1]), ["Old.EML"]);

    // The whole body is one file.
    let setup = Setup::new().await;
    let raw = format!(
        "Message-ID: {MID}\r\nMIME-Version: 1.0\r\nContent-Type: application/pdf; name=\"a.pdf\"\r\n\
         Content-Transfer-Encoding: base64\r\n\r\n{}",
        base64_lines(&noise(5_000_000))
    );
    created(setup.first(&Mail::new(raw.into(), Some(MID))).await);
    assert_eq!(setup.target()[0].attachments, ["a.pdf"]);
    let item = &setup.fake.json_bodies(SESSION)[0]["AttachmentItem"];
    assert_eq!(item["size"], 5_000_000);
    assert_eq!(item["contentType"], "application/pdf");
    setup.assert_clean(1);
}

#[tokio::test]
async fn graph_new_7_an_attachment_just_under_three_megabytes_arrives() {
    let posts = |setup: &Setup| {
        let calls = calls(&setup.requests(0));
        let is = |call: &str| calls.iter().filter(|has| *has == call).count();
        (is("POST attachments"), is("POST createUploadSession"))
    };
    // Too big for one request once encoded, whatever stands beside it.
    for (size, expected) in [
        (3_145_000, (0, 1)),
        (3_000_000, (0, 1)),
        (2_999_990, (1, 1)),
    ] {
        let setup = Setup::new().await;
        created(setup.first(&Mail::with_file(Some(size))).await);
        assert_eq!(posts(&setup), expected, "{size}");
        assert_eq!(setup.target()[0].attachments, ["big.bin"], "{size}");
        setup.assert_clean(1);
    }
    // A session that says "too small": one POST in its place, and no third try.
    let small = "ErrorAttachmentSizeShouldNotBeLessThanMinimumSize";
    for (whole, code) in [(201, None), (413, Some("graph:attachment-upload-failed"))] {
        let (urls, seen) = scripted(move |method, path| match (method.as_str(), path) {
            ("POST", path) if path.ends_with("/createUploadSession") => {
                (400, json!({"error": {"code": small, "message": ""}}))
            }
            ("POST", path) if path.ends_with("/attachments") => (whole, json!({})),
            _ => (404, json!({})),
        })
        .await;
        let mailbox = open(&urls, Duration::from_secs(30));
        let to = folder("AAMkFolder=", FolderRole::None);
        let at = DestId("AAMkMessage=".into());
        let done = mailbox.add_attachments(&to, &at, vec![file("a", 3_000_000)]);
        let done = done.await.map_err(|e| e.code.as_str().to_owned());
        assert_eq!(done.err().as_deref(), code);
        let seen = calls(&seen.lock().unwrap());
        assert_eq!(seen, ["POST createUploadSession", "POST attachments"]);
    }
}

fn file(name: &str, size: usize) -> Part {
    Part {
        name: name.into(),
        content_type: "application/pdf".into(),
        content_id: None,
        inline: false,
        bytes: noise(size).into(),
    }
}

/// An hour behind this computer.
fn server_now() -> SystemTime {
    SystemTime::now() - Duration::from_hours(1)
}

type Seen = Arc<Mutex<Vec<String>>>;

/// A server that answers by method and path, gives out tokens and has a clock of its own. It notes
/// the requests, without those for a token, and the empty POSTs that do not say so.
async fn scripted(
    answer: impl Fn(&Method, &str) -> (u16, Value) + Clone + Send + Sync + 'static,
) -> (BaseUrls, Seen) {
    scripted_with_body(move |method, path, _| answer(method, path)).await
}

async fn scripted_with_body(
    answer: impl Fn(&Method, &str, &Bytes) -> (u16, Value) + Clone + Send + Sync + 'static,
) -> (BaseUrls, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let notes = Arc::clone(&seen);
    let app = Router::new().fallback(
        move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
            let (status, body) = if uri.path().ends_with("/token") {
                (200, json!({"access_token": "t", "expires_in": 3599}))
            } else {
                let mut seen = notes.lock().unwrap();
                seen.push(format!("{method} {uri}"));
                if method == Method::POST
                    && body.is_empty()
                    && headers.get("content-length").is_none()
                {
                    seen.push("POST without-length".into());
                }
                answer(&method, uri.path(), &body)
            };
            let date = [("date", httpdate::fmt_http_date(server_now()))];
            let status = StatusCode::from_u16(status).unwrap();
            async move { (status, date, body.to_string()) }
        },
    );
    let app = app.layer(DefaultBodyLimit::disable());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let urls = BaseUrls {
        graph: base.clone(),
        graph_login: base.clone(),
        google: base.clone(),
        google_token: base,
    };
    (urls, seen)
}

#[tokio::test]
async fn the_clock_of_the_server_tells_which_draft_is_new() {
    let draft = |seconds: u64| {
        let at = server_now() - Duration::from_secs(seconds);
        json!({"id": format!("draft-{seconds}"), "createdDateTime": utc_seconds(at.into())})
    };
    // A server that lost the answer behind its gateway. The first draft is of a killed worker.
    for (drafts, expected) in [
        (json!([draft(15), draft(0)]), Some("draft-0")),
        (json!([draft(15)]), None),
    ] {
        let (urls, seen) = scripted(move |method, path| match method.as_str() {
            "GET" => (200, json!({"value": drafts.clone()})),
            "POST" if path.ends_with("/messages") => (504, json!({})),
            "POST" if path.ends_with("/move") => (201, json!({"id": "moved"})),
            _ => (200, json!({})),
        })
        .await;
        let mailbox = open(&urls, Duration::from_secs(30));
        let to = folder("AAMkFolder=", FolderRole::None);
        let notes = Notes::default();
        let done = write(&mailbox, &to, &Mail::small(), Attempt::First, &notes).await;
        assert_eq!(notes.last().map(|id| id.0).as_deref(), expected);
        match expected {
            // The id that the move gives.
            Some(_) => assert_eq!(created(done).0, "moved"),
            None => assert_error(done, "graph:504:serviceUnavailable", TRANSIENT),
        }
        assert_eq!(count(&seen.lock().unwrap(), "GET "), 1);
    }
}

#[tokio::test]
async fn a_repeat_asks_by_encoded_ids() {
    let (urls, seen) = scripted(|method, path| match method.as_str() {
        "GET" if path.ends_with("/drafts") => (200, json!({"id": "D"})),
        "GET" if path.contains("/mailFolders/") => (200, json!({"value": []})),
        "GET" => (200, json!({"id": "a/b+c=", "parentFolderId": "D"})),
        _ => (201, json!({"id": "new"})),
    })
    .await;
    let mailbox = open(&urls, Duration::from_secs(30));
    let to = folder("F/1=", FolderRole::None);
    let notes = Notes::default();
    *notes.last.lock().unwrap() = Some(DestId("a/b+c=".into()));
    created(write(&mailbox, &to, &Mail::small(), notes.repeat(), &notes).await);
    let seen = seen.lock().unwrap();
    assert!(seen[0].contains("/mailFolders/F%2F1%3D/messages?"));
    assert!(seen[1].contains("/mailFolders/drafts/messages?"));
    assert!(seen[2].contains("/messages/a%2Fb%2Bc%3D?"));
    assert!(seen[4].ends_with("/mailFolders/drafts/messages/a%2Fb%2Bc%3D/permanentDelete"));
}

#[tokio::test]
async fn an_empty_post_says_that_it_is_empty() {
    let (urls, seen) = scripted(|method, path| match method.as_str() {
        "POST" if path.ends_with("/messages") => (201, json!({"id": "draft"})),
        _ => (400, json!({})),
    })
    .await;
    let mailbox = open(&urls, Duration::from_secs(30));
    let to = folder("AAMkFolder=", FolderRole::None);
    let notes = Notes::default();
    let done = write(&mailbox, &to, &Mail::small(), Attempt::First, &notes).await;
    assert_error(done, "graph:400:unknown", ErrorClass::Rejected);
    let seen = calls(&seen.lock().unwrap());
    let expected = ["POST messages", "PATCH draft", "POST permanentDelete"];
    assert_eq!(seen, expected);
}

/// A server whose upload address is the given one, or its own when that is empty. Gives the bytes
/// it got, too.
async fn upload_to(address: &str, last: u16, size: usize) -> (Result<(), MailError>, Vec<u8>) {
    let base = Arc::new(Mutex::new(address.to_owned()));
    let got = Arc::new(Mutex::new(Vec::new()));
    let (upload, parts) = (Arc::clone(&base), Arc::clone(&got));
    let (urls, _) = scripted_with_body(move |method, _, body| {
        if method != Method::PUT {
            return (201, json!({"uploadUrl": *upload.lock().unwrap()}));
        }
        let mut got = parts.lock().unwrap();
        got.extend_from_slice(body);
        (if got.len() == size { last } else { 200 }, json!({}))
    })
    .await;
    if address.is_empty() {
        *base.lock().unwrap() = format!("{}/upload/1", urls.graph);
    }
    let mailbox = open(&urls, Duration::from_secs(30));
    let to = folder("AAMkFolder=", FolderRole::None);
    let at = DestId("AAMkMessage=".into());
    let done = mailbox.add_attachments(&to, &at, vec![file("a", size)]);
    let done = done.await;
    let got = got.lock().unwrap().clone();
    (done, got)
}

#[tokio::test]
async fn an_upload_is_done_only_with_201() {
    let size = 8_000_000;
    let (done, got) = upload_to("", 201, size).await;
    assert_eq!(done, Ok(()));
    assert!(got == noise(size), "the bytes arrive in order");

    let (done, _) = upload_to("", 200, size).await;
    assert_error(done, "graph:attachment-upload-failed", ErrorClass::Rejected);
    // Not https, and not the host of Graph.
    let (done, _) = upload_to("http://example.com/upload", 201, size).await;
    assert_error(done, "graph:host-refused", ErrorClass::Fatal);
}

#[tokio::test]
async fn bytes_and_shapes() {
    // Vector 3.
    let setup = Setup::new().await;
    let raw = b"Message-ID: <m1@contoso.com>\r\n\r\nbody".to_vec();
    let id = created(
        setup
            .first(&Mail::new(raw.clone(), Some("<m1@contoso.com>")))
            .await,
    );
    let there = setup.target();
    assert_eq!((&there[0].mime, &there[0].id), (&raw, &id.0));
    let moves = setup.fake.json_bodies(MOVE);
    assert_eq!(moves, [json!({"destinationId": setup.to.native})]);

    // Vector 5. 4 MiB are two parts here.
    let setup = Setup::new().await;
    let zeros = STANDARD.encode(vec![0; 4_194_304]);
    let raw = format!(
        "Message-ID: {MID}\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\r\nhello\r\n\
         --b\r\nContent-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=zeros.bin\r\n\r\n{zeros}\r\n--b--\r\n"
    );
    let before = setup.mark();
    created(setup.first(&Mail::new(raw.into(), Some(MID))).await);
    let expected = [
        "POST messages",
        "POST createUploadSession",
        "PUT *",
        "PUT *",
        "PATCH *",
        "POST move",
    ];
    // The fake refuses every range but `0-3932159/4194304` and `3932160-4194303/4194304`.
    assert_eq!(calls(&setup.requests(before)), expected);
    assert_eq!(setup.target()[0].attachments, ["zeros.bin"]);

    // Vector 6.
    let before = setup.mark();
    let head = format!("Message-ID: {MID}\r\nContent-Type: application/pkcs7-mime\r\n\r\n");
    let sealed = Mail::new((head + &"A".repeat(4_000_000)).into(), Some(MID));
    let done = setup.first(&sealed).await;
    assert_error(done, "graph:too-large-signed", ErrorClass::Rejected);
    // Text that cannot be cut.
    let head = format!("Message-ID: {MID}\r\n\r\n");
    let long = Mail::new((head + &"A".repeat(4_000_000)).into(), Some(MID));
    let done = setup.first(&long).await;
    assert_error(done, "graph:too-large", ErrorClass::Rejected);
    assert_eq!(setup.mark(), before);

    // Vector 7, in both forms.
    let setup = Setup::new().await;
    let at = created(setup.first(&Mail::small()).await);
    let logo = |size| Part {
        content_type: "image/png".into(),
        content_id: Some("cid123".into()),
        inline: true,
        ..file("logo.png", size)
    };
    let files = vec![logo(100), logo(3_000_000)];
    setup
        .mailbox
        .add_attachments(&setup.to, &at, files)
        .await
        .unwrap();
    let whole = &setup.fake.json_bodies(FILE)[0];
    let session = &setup.fake.json_bodies(SESSION)[0]["AttachmentItem"];
    for body in [whole, session] {
        assert_eq!(body["isInline"], true);
        assert_eq!(body["contentId"], "cid123");
        assert_eq!(body["contentType"], "image/png");
    }
    assert_eq!(whole["contentBytes"], STANDARD.encode(noise(100)));
}

#[tokio::test]
async fn mail_for_the_drafts_folder_stays_there() {
    let setup = Setup::new().await;
    let to = setup.mailbox.ensure_folder(&path(&["Drafts"])).await;
    let to = to.unwrap();
    let (mail, notes) = (Mail::small(), Notes::default());
    let before = setup.mark();
    let id = created(write(&setup.mailbox, &to, &mail, Attempt::First, &notes).await);
    let requests = calls(&setup.requests(before));
    assert_eq!(requests, ["POST messages", "PATCH *"]);
    let done = write(&setup.mailbox, &to, &mail, notes.repeat(), &notes).await;
    assert_eq!(done, Ok(Written::AlreadyThere(id)));
    assert_eq!(setup.drafts().len(), 1);

    // Without the key it is not complete.
    let setup = Setup::new().await;
    setup.fake.fault(PATCH, 1, Fault::DropConnection);
    let done = write(&setup.mailbox, &to, &mail, Attempt::First, &notes).await;
    assert_error(done, "graph:connection-lost", TRANSIENT);
    created(
        write(
            &setup.mailbox,
            &drafts_of(&setup).await,
            &mail,
            notes.repeat(),
            &notes,
        )
        .await,
    );
    let drafts = setup.drafts();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].migration_key, Some(mail.key.to_hex()));
}

async fn drafts_of(setup: &Setup) -> Folder {
    let drafts = setup.mailbox.ensure_folder(&path(&["Drafts"])).await;
    drafts.unwrap()
}

#[tokio::test]
async fn a_lost_target_folder_is_looked_up_again() {
    let setup = Setup::new().await;
    let known = setup.mark();
    setup.mailbox.ensure_folder(&path(&TARGET)).await.unwrap();
    assert_eq!(setup.mark(), known, "the tree is known");

    setup.fake.fault(MOVE, 1, Fault::Status(404));
    let done = setup.first(&Mail::small()).await;
    assert_error(done, "graph:404:ErrorItemNotFound", ErrorClass::Rejected);
    assert_eq!((setup.drafts().len(), setup.target().len()), (1, 0));
    let before = setup.mark();
    setup.mailbox.ensure_folder(&path(&TARGET)).await.unwrap();
    assert!(setup.mark() > before, "the folders are read again");

    // The same with a 404 whose body broke off, which holds no code.
    let (urls, seen) = scripted(|method, path| match method.as_str() {
        "GET" if path.ends_with("olders") || path.ends_with("/messages") => {
            (200, json!({"value": []}))
        }
        "GET" => (200, json!({"id": "Inbox", "displayName": "Inbox"})),
        "POST" if path.ends_with("/move") => (404, json!({})),
        _ => (201, json!({"id": "new"})),
    })
    .await;
    let mailbox = open(&urls, Duration::from_secs(30));
    let inbox = mailbox.ensure_folder(&path(&["Inbox"])).await.unwrap();
    let notes = Notes::default();
    let done = write(&mailbox, &inbox, &Mail::small(), Attempt::First, &notes).await;
    assert_error(done, "graph:404:unknown", ErrorClass::Rejected);
    let last = calls(&seen.lock().unwrap()).pop();
    assert_eq!(last.as_deref(), Some("POST move"));
    let before = seen.lock().unwrap().len();
    mailbox.ensure_folder(&path(&["Inbox"])).await.unwrap();
    assert!(seen.lock().unwrap().len() > before);

    // A repeat meets the lost folder in its first look.
    let gone = folder("AAMkGone=", FolderRole::None);
    let repeat = Attempt::Repeat { draft: None };
    let notes = Notes::default();
    let done = write(&setup.mailbox, &gone, &Mail::small(), repeat, &notes).await;
    assert_error(done, "graph:404:ErrorItemNotFound", ErrorClass::Rejected);
    let before = setup.mark();
    setup.mailbox.ensure_folder(&path(&TARGET)).await.unwrap();
    assert!(setup.mark() > before, "the folders are read again");
}

#[tokio::test]
async fn list_entries_reads_every_page() {
    let setup = Setup::new().await;
    let mut keys = Vec::new();
    for source in ["A", "B", "C"] {
        let mut mail = Mail::small();
        mail.key = MigrationKey::new(&mail.meta.identity, &path(&[source]), 1);
        created(setup.first(&mail).await);
        keys.push(mail.key);
    }
    for at in 3..1050 {
        let raw = message(Some(&format!("<{at}@example.com>")), "s", "hello", &[]);
        setup.fake.add_message(USER, &TARGET, &raw, RECEIVED, 9);
    }
    let before = setup.mark();
    let listed = entries(&setup).await;
    assert_eq!(listed.len(), 1050);
    let found: Vec<_> = listed.iter().filter_map(|entry| entry.key).collect();
    assert_eq!(found, keys);
    assert_eq!(calls(&setup.requests(before)), ["GET messages"; 2]);
    assert_eq!(listed[0].message_id.as_deref(), Some(MID));
    assert_eq!(listed[0].id.0, setup.target()[0].id);
    let received = |entry: &DestEntry| entry.received_at.map(OffsetDateTime::unix_timestamp);
    assert!(listed.iter().all(|e| received(e) == Some(1_777_627_800)));
    assert!(
        listed
            .iter()
            .all(|entry| entry.attachments == Attachments::Unknown)
    );

    // A failed page ends the stream with an error, never with a short list.
    let mailbox: &dyn MailDestination = &setup.mailbox;
    let mut stream = mailbox.list_entries(&setup.to);
    for _ in 0..1000 {
        stream.try_next().await.unwrap().unwrap();
    }
    setup.fake.fault("GET *", 1, Fault::Status(502));
    assert_error(stream.try_next().await, "graph:502:BadGateway", TRANSIENT);
    assert_eq!(stream.try_next().await, Ok(None));
}

/// The source gives it without the line break, and the two are compared.
#[tokio::test]
async fn list_entries_gives_a_folded_message_id_on_one_line() {
    let setup = Setup::new().await;
    let raw = message(Some("<long\r\n @example.com>"), "s", "hello", &[]);
    setup.fake.add_message(USER, &TARGET, &raw, RECEIVED, 9);
    let folded = setup.target()[0].internet_message_id.clone();
    assert!(folded.unwrap().contains('\n'));
    let listed = entries(&setup).await;
    assert_eq!(listed[0].message_id.as_deref(), Some("<long @example.com>"));
}

/// The user may delete a folder at any time, and that is no fault of the mailbox.
#[tokio::test]
async fn list_entries_of_a_deleted_folder_says_that_it_is_gone() {
    let setup = Setup::new().await;
    let mailbox: &dyn MailDestination = &setup.mailbox;
    let gone = folder("AAMkGone=", FolderRole::None);
    let mut entries = mailbox.list_entries(&gone);
    let answer = entries.try_next().await;
    assert_error(answer, "graph:404:ErrorItemNotFound", ErrorClass::Gone);
    drop(entries);

    // The same when it goes after page 1.
    for at in 0..1001 {
        let raw = message(Some(&format!("<{at}@example.com>")), "s", "hello", &[]);
        setup.fake.add_message(USER, &TARGET, &raw, RECEIVED, 9);
    }
    let mut entries = mailbox.list_entries(&setup.to);
    for _ in 0..1000 {
        entries.try_next().await.unwrap().unwrap();
    }
    setup.fake.fault("GET *", 1, Fault::Status(404));
    let answer = entries.try_next().await;
    assert_error(answer, "graph:404:ErrorItemNotFound", ErrorClass::Gone);
    drop(entries);

    // Any other refusal is still one.
    setup.fake.fault("GET *", 1, Fault::Status(403));
    let mut entries = mailbox.list_entries(&setup.to);
    let error = entries.try_next().await.unwrap_err();
    assert_ne!(error.class, ErrorClass::Gone);
}

#[tokio::test]
async fn attachments_are_listed_past_the_first_page() {
    let setup = Setup::new().await;
    let mut names: Vec<_> = (0..11).map(|at| format!("{at}.bin")).collect();
    // No attached email, so the ending is its own.
    names.push("saved.eml".into());
    let files: Vec<_> = names.iter().map(|name| (name.as_str(), 100)).collect();
    let raw = message(Some(MID), "s", "hello", &files);
    created(setup.first(&Mail::new(raw, Some(MID))).await);
    created(setup.first(&Mail::small().elsewhere()).await);
    let before = setup.mark();
    let listed = entries_with_files(&setup).await;
    assert_eq!(attachment_names(&listed[0]), names);
    let Attachments::Known(files) = &listed[0].attachments else {
        panic!("not asked for");
    };
    let kind = Some("application/octet-stream");
    assert!(
        files
            .iter()
            .all(|f| f.size.is_some() && f.content_type.as_deref() == kind)
    );
    assert_eq!(listed[1].attachments, Attachments::Known(Vec::new()));
    // Two pages for the first message, and one for the second one: that it has no file is known
    // only then.
    let requests = setup.requests(before);
    let expected = [
        "GET messages",
        "GET attachments",
        "GET attachments",
        "GET attachments",
    ];
    assert_eq!(calls(&requests), expected);
    assert!(!requests.iter().any(|line| line.contains("contentId")));
}

#[tokio::test]
async fn a_repair_adds_the_other_files_and_keeps_the_message() {
    let setup = Setup::new().await;
    let at = created(setup.first(&Mail::small()).await);
    let files = || vec![file("a", 100), file("b", 100), file("c", 100)];
    let add = || setup.mailbox.add_attachments(&setup.to, &at, files());

    setup.fake.fault(FILE, 1, Fault::Status(400));
    let rejected = ErrorClass::Rejected;
    assert_error(add().await, "graph:attachment-upload-failed", rejected);
    assert_eq!(setup.target()[0].attachments, ["b", "c"]);

    // Any other fault would hit the next file too.
    setup.fake.fault(FILE, 1, Fault::ApplyThenDrop);
    assert_error(add().await, "graph:connection-lost", TRANSIENT);
    assert_eq!(setup.target()[0].attachments, ["b", "c", "a"]);
    setup.assert_clean(1);
}

#[tokio::test]
async fn an_endless_list_ends() {
    let (urls, seen) =
        scripted(|_, _| (200, json!({"value": [], "@odata.nextLink": "/again"}))).await;
    let mailbox = open(&urls, Duration::from_secs(30));
    let to = folder("AAMkFolder=", FolderRole::None);
    let mailbox: &dyn MailDestination = &mailbox;
    let mut entries = mailbox.list_entries(&to);
    assert_error(entries.try_next().await, "graph:connection-lost", TRANSIENT);
    assert_eq!(seen.lock().unwrap().len(), 10_000);
}

#[tokio::test]
async fn one_import_takes_2_990_000_bytes_and_not_one_more() {
    // Text that cannot be cut, so that one byte more cannot go another way.
    let mail = |size: usize| {
        let mut raw = format!("Message-ID: {MID}\r\n\r\n").into_bytes();
        raw.resize(size, b'A');
        Mail::new(raw, Some(MID))
    };
    let setup = Setup::new().await;
    let before = setup.mark();
    created(setup.first(&mail(2_990_000)).await);
    let expected = ["POST messages", "PATCH *", "POST move"];
    assert_eq!(calls(&setup.requests(before)), expected);
    assert_eq!(setup.target()[0].mime.len(), 2_990_000);

    let before = setup.mark();
    let done = setup.first(&mail(2_990_001)).await;
    assert_error(done, "graph:too-large", ErrorClass::Rejected);
    assert_eq!(setup.mark(), before);
}
