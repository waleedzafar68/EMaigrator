//! Sign-in and the folder tree, against the fake Microsoft 365 and a small scripted server.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    http::{HeaderMap, Method, StatusCode, Uri},
};
use emaigrator_connectors::{
    BaseUrls, ConnectionSpec, Credential, Endpoint, Pacer, Rates,
    graph::{GraphMailbox, Tokens},
    http::Http,
};
use emaigrator_core::{Account, AuthMethod, ErrorClass, Folder, FolderPath, FolderRole, MailError};
use emaigrator_testkit::{FakeGraph, Fault};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

const USER: &str = "user@new.example.com";
const TOP: &str = "/v1.0/users/user@new.example.com/mailFolders";

/// What all mailboxes of one program share.
struct Client {
    urls: BaseUrls,
    http: Arc<Http>,
    tokens: Arc<Tokens>,
}

impl Client {
    fn new(urls: BaseUrls) -> Self {
        let http = Http::new(&urls, Duration::from_secs(10)).unwrap();
        let tokens = Tokens::new(Arc::clone(&http), urls.graph_login.clone());
        Self { urls, http, tokens }
    }

    fn open_at(&self, at: &Endpoint) -> Result<GraphMailbox, MailError> {
        // Only the number of open requests is limited, so that no test waits.
        let pacer = Pacer::new(Rates {
            requests_per_second: f64::INFINITY,
            burst: f64::INFINITY,
            bytes_per_second: f64::INFINITY,
            byte_burst: f64::INFINITY,
            open: 4,
        });
        let (http, tokens) = (Arc::clone(&self.http), Arc::clone(&self.tokens));
        GraphMailbox::new(http, tokens, pacer, &self.urls, at)
    }

    fn open(&self) -> GraphMailbox {
        self.open_at(&endpoint()).unwrap()
    }
}

fn endpoint() -> Endpoint {
    Endpoint {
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
    }
}

async fn start() -> (FakeGraph, Client) {
    let fake = FakeGraph::start().await;
    fake.add_mailbox(USER);
    let client = Client::new(fake.urls());
    (fake, client)
}

fn path(names: &[&str]) -> FolderPath {
    FolderPath(names.iter().map(|name| (*name).to_owned()).collect())
}

async fn ensure(mailbox: &GraphMailbox, names: &[&str]) -> Folder {
    mailbox.ensure_folder(&path(names)).await.unwrap()
}

async fn id(mailbox: &GraphMailbox, names: &[&str]) -> String {
    ensure(mailbox, names).await.native
}

/// The folder requests that begin with `start`. A token request is a POST too, and not counted.
fn count(requests: &[String], start: &str) -> usize {
    let asked = |line: &&String| line.starts_with(start) && !line.ends_with("/token");
    requests.iter().filter(asked).count()
}

fn posts(fake: &FakeGraph) -> usize {
    count(&fake.requests(), "POST ")
}

fn tokens(requests: &[String]) -> usize {
    let is_token = |line: &&String| line.ends_with("/oauth2/v2.0/token");
    requests.iter().filter(is_token).count()
}

#[track_caller]
fn assert_error<T>(result: Result<T, MailError>, code: &str, class: ErrorClass) {
    let error = result.err().unwrap();
    assert_eq!((error.code.as_str(), error.class), (code, class));
}

const TRANSIENT: ErrorClass = ErrorClass::Transient { retry_after: None };

#[tokio::test]
async fn g13_a_nested_folder_is_made_once_and_found_again() {
    let (fake, client) = start().await;
    let mailbox = client.open();
    let names = ["Projects", "2024", "Q1"];
    let made = ensure(&mailbox, &names).await;
    assert_eq!(made.path, path(&names));
    assert_eq!(posts(&fake), 3);
    assert!(fake.folders(USER).contains(&path(&names).0));

    let before = fake.requests().len();
    assert_eq!(id(&mailbox, &names).await, made.native);
    assert_eq!(id(&mailbox, &["projects", "2024"]).await, {
        let all = mailbox.list_folders().await.unwrap();
        let parent = all.iter().find(|f| f.path == path(&names[..2]));
        parent.unwrap().native.clone()
    });
    assert_eq!(fake.requests().len(), before, "the tree is read once");

    assert_eq!(id(&client.open(), &names).await, made.native);
    assert_eq!(posts(&fake), 3);

    // Vector 1: only the last folder is missing, and it is made below its parent.
    let parent = fake.add_folder(USER, &["Inbox", "Projects"]);
    ensure(&client.open(), &["Inbox", "Projects", "2026"]).await;
    let requests = fake.requests();
    assert_eq!(
        *requests.last().unwrap(),
        format!("POST {TOP}/{parent}/childFolders")
    );
    assert_eq!(posts(&fake), 4);
    // The root is there already.
    let before = fake.requests().len();
    ensure(&client.open(), &[]).await;
    assert_eq!(fake.requests().len(), before);
}

#[tokio::test]
async fn g14_every_spelling_of_the_inbox_is_one_folder() {
    let (fake, client) = start().await;
    let projects = fake.add_folder(USER, &["Inbox", "Projects"]);
    let mailbox = client.open();
    for names in [
        ["INBOX", "Projects"],
        ["Inbox", "projects"],
        ["inbox", "PROJECTS"],
    ] {
        assert_eq!(id(&mailbox, &names).await, projects, "{names:?}");
    }
    // Vector 2, and the other names of the alias table.
    for (name, role) in [
        ("SENT", FolderRole::Sent),
        ("Sent Mail", FolderRole::Sent),
        ("DRAFT", FolderRole::Drafts),
        ("Junk E-Mail", FolderRole::Junk),
        ("SPAM", FolderRole::Junk),
        ("Bin", FolderRole::Trash),
        ("Outbox", FolderRole::Outbox),
    ] {
        assert_eq!(ensure(&mailbox, &[name]).await.role, role, "{name}");
    }
    let gmail = ensure(&mailbox, &["[Gmail]", "Sent Mail"]).await;
    assert_eq!(gmail.role, FolderRole::Sent);
    assert_eq!(posts(&fake), 0);

    let year = id(&mailbox, &["Sent", "2024"]).await;
    assert_eq!(posts(&fake), 1);
    assert_eq!(fake.add_folder(USER, &["Sent Items", "2024"]), year);
}

#[tokio::test]
async fn g43_a_german_mailbox_keeps_its_own_folders() {
    let (fake, client) = start().await;
    let inbox = fake.add_folder(USER, &["Inbox"]);
    let sent = fake.add_folder(USER, &["Sent Items"]);
    fake.rename(USER, "inbox", "Posteingang");
    fake.rename(USER, "sentitems", "Gesendete Elemente");
    // A name that no table of names knows.
    fake.rename(USER, "drafts", "Angefangenes");
    let mailbox = client.open();
    assert_eq!(id(&mailbox, &["INBOX"]).await, inbox);
    assert_eq!(id(&mailbox, &["Sent"]).await, sent);
    let drafts = ensure(&mailbox, &["Drafts"]).await;
    assert_eq!(drafts.path, path(&["Angefangenes"]));
    assert_eq!(posts(&fake), 0);
    let below = ensure(&mailbox, &["INBOX", "Projekte"]).await;
    assert_eq!(below.path, path(&["Posteingang", "Projekte"]));
    assert_eq!(posts(&fake), 1);
    assert!(!fake.folders(USER).contains(&vec!["Inbox".to_owned()]));
}

#[tokio::test]
async fn o03_standard_folders_are_asked_for_by_fixed_name() {
    let (fake, client) = start().await;
    fake.add_folder(USER, &["Projects", "Drafts"]);
    let folders = client.open().list_folders().await.unwrap();
    let requests = fake.requests();
    for name in [
        "inbox",
        "sentitems",
        "drafts",
        "deleteditems",
        "junkemail",
        "archive",
        "outbox",
    ] {
        let line =
            format!("GET {TOP}/{name}?$select=id,displayName,parentFolderId,childFolderCount");
        assert_eq!(count(&requests, &line), 1, "{name}");
    }
    // Hidden folders too: a new folder must not clash with one that nobody saw.
    let projects = fake.add_folder(USER, &["Projects"]);
    for list in [TOP.to_owned(), format!("{TOP}/{projects}/childFolders")] {
        let line = format!(
            "GET {list}?includeHiddenFolders=true&$top=100&$select=id,displayName,parentFolderId,childFolderCount,totalItemCount,isHidden"
        );
        assert_eq!(count(&requests, &line), 1, "{list}");
    }
    let role = |names: &[&str]| {
        let folder = folders.iter().find(|f| f.path == path(names));
        folder.unwrap().role
    };
    assert_eq!(role(&["Inbox"]), FolderRole::Inbox);
    assert_eq!(role(&["Sent Items"]), FolderRole::Sent);
    assert_eq!(role(&["Drafts"]), FolderRole::Drafts);
    assert_eq!(role(&["Deleted Items"]), FolderRole::Trash);
    assert_eq!(role(&["Junk Email"]), FolderRole::Junk);
    assert_eq!(role(&["Outbox"]), FolderRole::Outbox);
    assert_eq!(role(&["Projects", "Drafts"]), FolderRole::None);
    assert_eq!(folders.len(), 8);

    // No archive yet. Its names are one folder for the collision check, so they are one here too.
    let mailbox = client.open();
    let archive = id(&mailbox, &["Archivio"]).await;
    assert_eq!(id(&mailbox, &["Archive"]).await, archive);
    assert_eq!(id(&client.open(), &["archive"]).await, archive);
    assert_eq!(posts(&fake), 1);
}

#[tokio::test]
async fn graph_new_10_a_clash_is_found_past_the_first_hundred_folders() {
    let (fake, client) = start().await;
    for number in 0..150 {
        fake.add_folder(USER, &["Projects", &format!("P{number}")]);
    }
    let mailbox = client.open();
    let folders = mailbox.list_folders().await.unwrap();
    assert_eq!(folders.iter().filter(|f| f.path.depth() == 2).count(), 150);
    let zebra = fake.add_folder(USER, &["Projects", "Zebra"]);
    assert_eq!(id(&mailbox, &["Projects", "zebra"]).await, zebra);
    assert_eq!(posts(&fake), 1);
    // Known from now on.
    assert_eq!(id(&mailbox, &["Projects", "ZEBRA"]).await, zebra);
    assert_eq!(posts(&fake), 1);
    assert_eq!(count(&fake.requests(), &format!("GET {TOP}/inbox")), 1);
}

#[tokio::test]
async fn graph_new_12_only_the_app_sign_in_is_accepted() {
    assert!(serde_json::from_str::<AuthMethod>("\"GraphDelegatedOAuth\"").is_err());
    let (fake, client) = start().await;
    let graph = |tenant: &str, app: &str| ConnectionSpec::Graph {
        tenant_id: tenant.into(),
        client_id: app.into(),
        account: None,
    };
    let mut wrong = vec![endpoint(); 5];
    wrong[0].credential.auth = AuthMethod::ImapBasic;
    wrong[1].spec = ConnectionSpec::Gmail { account: None };
    wrong[2].credential.secret = " ".into();
    wrong[3].spec = graph("", FakeGraph::CLIENT);
    wrong[4].spec = graph(FakeGraph::TENANT, " ");
    for at in &wrong {
        assert_error(client.open_at(at), "graph:config", ErrorClass::Fatal);
    }
    assert_eq!(fake.requests(), Vec::<String>::new());
}

#[tokio::test]
async fn one_token_serves_parallel_calls() {
    let (fake, client) = start().await;
    let calls: Vec<_> = (0..10)
        .map(|_| {
            let mailbox = client.open();
            tokio::spawn(async move { mailbox.list_folders().await.map(|_| ()) })
        })
        .collect();
    for call in calls {
        call.await.unwrap().unwrap();
    }
    assert_eq!(tokens(&fake.requests()), 1);

    // 3599 seconds, less the five minutes. Some seconds of room for a slow computer.
    let pass = async |seconds| {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(seconds)).await;
        tokio::time::resume();
        client.open().list_folders().await.unwrap();
        tokens(&fake.requests())
    };
    assert_eq!(pass(3599 - 300 - 30).await, 1);
    assert_eq!(pass(30).await, 2);
}

#[tokio::test]
async fn a_401_renews_the_token_once() {
    let (fake, client) = start().await;
    fake.fault("GET /mailFolders/inbox", 1, Fault::Status(401));
    client.open().list_folders().await.unwrap();
    assert_eq!(tokens(&fake.requests()), 2);

    let (fake, client) = start().await;
    fake.fault("GET /mailFolders/inbox", 9, Fault::Status(401));
    assert_error(
        client.open().list_folders().await,
        "graph:401:InvalidAuthenticationToken",
        ErrorClass::Fatal,
    );
    assert_eq!(tokens(&fake.requests()), 2);

    // A refused POST is sent again with its body.
    let (fake, client) = start().await;
    fake.fault("POST /mailFolders", 1, Fault::Status(401));
    ensure(&client.open(), &["Projects"]).await;
    let bodies = fake.json_bodies("POST /mailFolders");
    assert_eq!(bodies, vec![json!({"displayName": "Projects"}); 2]);
}

#[tokio::test]
async fn a_new_secret_never_uses_the_old_token() {
    let (fake, client) = start().await;
    client.open().list_folders().await.unwrap();
    let mut at = endpoint();
    at.credential.secret = "wrong".into();
    let error = client.open_at(&at).unwrap().list_folders().await;
    let error = error.unwrap_err();
    assert_eq!(error.code.as_str(), "graph:token:invalid_client");
    assert_eq!(error.class, ErrorClass::Fatal);
    let shown = format!("{error} {error:?}");
    for hidden in ["hunter2", FakeGraph::TENANT, "wrong"] {
        assert!(!shown.contains(hidden), "{shown}");
    }
    assert_eq!(tokens(&fake.requests()), 2);
}

#[tokio::test]
async fn a_lost_folder_id_rebuilds_the_tree_once() {
    let (fake, client) = start().await;
    let walks = || count(&fake.requests(), &format!("GET {TOP}/inbox?"));
    fake.add_folder(USER, &["Projects"]);
    let mailbox = client.open();
    mailbox.list_folders().await.unwrap();
    fake.fault("POST /mailFolders/*/childFolders", 1, Fault::Status(404));
    ensure(&mailbox, &["Projects", "2024"]).await;
    assert_eq!((walks(), posts(&fake)), (2, 2));

    // It stays lost: one new walk, then the error.
    fake.fault("POST /mailFolders/*/childFolders", 9, Fault::Status(404));
    assert_error(
        mailbox.ensure_folder(&path(&["Projects", "2025"])).await,
        "graph:404:ErrorItemNotFound",
        ErrorClass::Rejected,
    );
    assert_eq!((walks(), posts(&fake)), (3, 4));
}

#[tokio::test]
async fn a_folder_that_goes_during_the_walk_starts_it_again() {
    let (fake, client) = start().await;
    fake.add_folder(USER, &["Projects", "2024"]);
    fake.fault("GET /mailFolders/*/childFolders", 1, Fault::Status(404));
    assert_eq!(client.open().list_folders().await.unwrap().len(), 8);
}

#[tokio::test]
async fn a_search_folder_is_not_a_folder() {
    let (fake, client) = start().await;
    fake.add_search_folder(USER, "Unread", &[]);
    let mailbox = client.open();
    let folders = mailbox.list_folders().await.unwrap();
    assert!(folders.iter().all(|f| f.path.name() != "Unread"));
    assert_eq!(folders.len(), 6);
    // Its name is taken, and mail cannot go into it. So the mail gets a folder beside it, once.
    for mailbox in [mailbox, client.open()] {
        for (asked, given) in [
            (["unread", "Sub"], ["unread_", "Sub"]),
            (["Unread", "More"], ["unread_", "More"]),
        ] {
            assert_eq!(ensure(&mailbox, &asked).await.path, path(&given));
        }
    }
    // Three are new. Each mailbox asked twice for the taken name, and then knew.
    assert_eq!(posts(&fake), 7);
    let folders = client.open().list_folders().await.unwrap();
    assert_eq!(folders.len(), 9);

    // That name is taken too.
    fake.add_search_folder(USER, "Flagged", &[]);
    fake.add_search_folder(USER, "Flagged_", &[]);
    assert_error(
        client.open().ensure_folder(&path(&["Flagged"])).await,
        "graph:409:ErrorFolderExists",
        ErrorClass::Rejected,
    );
}

/// The user gives a folder the name that is asked for next. The program still knows it under its old one.
#[tokio::test]
async fn a_folder_that_got_the_name_meanwhile_is_found() {
    let name = Mutex::new("Old");
    let server = scripted(move |ask| {
        let mut name = name.lock().unwrap();
        if is_top_list(ask) {
            let item = json!({"id": "theirs", "displayName": *name, "childFolderCount": 0});
            return Some((200, json!({"value": [item]})));
        }
        if ask.body["displayName"].as_str()? != "New" {
            return Some((201, json!({"id": "second", "displayName": "New_"})));
        }
        *name = "New";
        Some((409, json!({"error": {"code": "ErrorFolderExists"}})))
    })
    .await;
    let mailbox = server.client().open();
    mailbox.list_folders().await.unwrap();
    assert_eq!(id(&mailbox, &["New"]).await, "theirs");
}

#[tokio::test]
async fn a_slash_in_a_name_makes_no_second_folder() {
    let (fake, client) = start().await;
    let joined = fake.add_folder(USER, &["A/B"]);
    let nested = fake.add_folder(USER, &["A", "B"]);
    let below = fake.add_folder(USER, &["A/B", "C"]);
    let mailbox = client.open();
    assert_eq!(id(&mailbox, &["a/b"]).await, joined);
    assert_eq!(id(&mailbox, &["a", "b"]).await, nested);
    assert_eq!(id(&mailbox, &["A/B", "C"]).await, below);
    assert_eq!(posts(&fake), 0);
    let new = id(&mailbox, &["A", "B/C"]).await;
    assert_ne!(new, id(&mailbox, &["A", "B", "C"]).await);
    assert_eq!(posts(&fake), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_calls_make_a_folder_once() {
    let (fake, client) = start().await;
    let mailbox = Arc::new(client.open());
    fake.fault(
        "POST /mailFolders",
        1,
        Fault::Delay(Duration::from_millis(50)),
    );
    let calls: Vec<_> = (0..20)
        .map(|number| {
            let mailbox = Arc::clone(&mailbox);
            let top = if number % 2 == 0 { "Neu" } else { "NEU" };
            tokio::spawn(async move { id(&mailbox, &[top, "Tief"]).await })
        })
        .collect();
    let mut ids = Vec::new();
    for call in calls {
        ids.push(call.await.unwrap());
    }
    ids.dedup();
    assert_eq!(ids.len(), 1);
    assert_eq!(posts(&fake), 2);
}

#[tokio::test]
async fn a_create_with_a_lost_answer_makes_no_second_folder() {
    let (fake, client) = start().await;
    let mailbox = client.open();
    fake.fault("POST /mailFolders", 1, Fault::ApplyThenDrop);
    assert_error(
        mailbox.ensure_folder(&path(&["Projects"])).await,
        "graph:connection-lost",
        TRANSIENT,
    );
    let found = id(&mailbox, &["Projects"]).await;
    assert_eq!(fake.add_folder(USER, &["Projects"]), found);
    assert_eq!(fake.folders(USER).len(), 7);
}

#[tokio::test]
async fn a_mailbox_that_is_not_there_is_fatal() {
    let (fake, client) = start().await;
    let mut at = endpoint();
    at.mailbox = Account::parse("nobody@new.example.com").unwrap();
    let mailbox = client.open_at(&at).unwrap();
    assert_error(
        mailbox.list_folders().await,
        "graph:404:ErrorInvalidUser",
        ErrorClass::Fatal,
    );
    // Every mailbox has an inbox, so any 404 for it is about the mailbox.
    fake.fault("GET /mailFolders/inbox", 1, Fault::Status(404));
    assert_error(
        client.open().list_folders().await,
        "graph:404:ErrorItemNotFound",
        ErrorClass::Fatal,
    );
    fake.fault("GET /mailFolders", 1, Fault::Status(404));
    assert_error(
        client.open().list_folders().await,
        "graph:404:ErrorItemNotFound",
        ErrorClass::Fatal,
    );
    fake.fault("GET /mailFolders/archive", 1, Fault::Status(403));
    assert_error(
        client.open().list_folders().await,
        "graph:403:ErrorAccessDenied",
        ErrorClass::Fatal,
    );
}

#[tokio::test]
async fn a_failed_walk_leaves_no_half_tree() {
    let (fake, client) = start().await;
    let deep = fake.add_folder(USER, &["Projects", "2024"]);
    let mailbox = client.open();
    fake.fault("GET /mailFolders/*/childFolders", 1, Fault::Status(502));
    assert_error(
        mailbox.ensure_folder(&path(&["Projects", "2024"])).await,
        "graph:502:BadGateway",
        TRANSIENT,
    );
    assert_eq!(id(&mailbox, &["Projects", "2024"]).await, deep);
    assert_eq!(posts(&fake), 0);
}

/// A request to the scripted server.
struct Ask<'a> {
    base: &'a str,
    /// Method, path and query as sent.
    line: &'a str,
    token: &'a str,
    body: Value,
}

struct Scripted {
    base: String,
    log: Arc<Mutex<Vec<String>>>,
}

impl Scripted {
    fn requests(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn client(&self) -> Client {
        Client::new(BaseUrls {
            graph: self.base.clone(),
            graph_login: self.base.clone(),
            ..BaseUrls::default()
        })
    }
}

/// Answers what `answer` says. `None`: a token `t1`, `t2` and so on, a standard folder that is not
/// there, or an empty list. `Value::Null` is an answer without a body. Refuses a request without the `Prefer` header. The inbox is there and has the id `inbox-id`.
async fn scripted(
    answer: impl Fn(&Ask) -> Option<(u16, Value)> + Send + Sync + 'static,
) -> Scripted {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let (answer, own, seen) = (Arc::new(answer), base.clone(), Arc::clone(&log));
    let app = Router::new().fallback(
        async move |method: Method, uri: Uri, headers: HeaderMap, body: String| {
            let line = format!("{method} {uri}");
            let tokens = {
                let mut seen = seen.lock().unwrap();
                seen.push(line.clone());
                tokens(&seen)
            };
            let token = headers.get("authorization");
            let ask = Ask {
                base: &own,
                line: &line,
                token: token.map_or("", |t| t.to_str().unwrap()),
                body: serde_json::from_str(&body).unwrap_or_default(),
            };
            let prefer = headers.get("prefer").map(|p| p.to_str().unwrap());
            if !line.ends_with("/token") && prefer != Some("IdType=\"ImmutableId\"") {
                return (StatusCode::BAD_REQUEST, "no Prefer header".to_owned());
            }
            let (status, body) = answer(&ask).unwrap_or_else(|| {
                if line.ends_with("/token") {
                    let token = format!("t{tokens}");
                    (200, json!({"access_token": token, "expires_in": 3599}))
                } else if line.contains("/mailFolders/inbox?") {
                    (200, json!({"id": "inbox-id", "displayName": "Inbox"}))
                } else if line.contains("?includeHiddenFolders=") {
                    (200, json!({"value": []}))
                } else {
                    (404, json!({"error": {"code": "ErrorItemNotFound"}}))
                }
            });
            let body = if body.is_null() {
                String::new()
            } else {
                body.to_string()
            };
            (StatusCode::from_u16(status).unwrap(), body)
        },
    );
    tokio::spawn(async move { axum::serve(listener, app).await });
    Scripted { base, log }
}

fn is_top_list(ask: &Ask) -> bool {
    ask.line.starts_with("GET ") && ask.line.contains("/mailFolders?")
}

fn is_children_of(ask: &Ask, id: &str) -> bool {
    ask.line.starts_with("GET ") && ask.line.contains(&format!("/{id}/childFolders?"))
}

#[tokio::test]
async fn a_next_link_to_another_host_is_refused() {
    let other = scripted(|_| None).await;
    let link = Arc::new(Mutex::new(String::new()));
    let given = Arc::clone(&link);
    let server = scripted(move |ask| {
        let link = given.lock().unwrap().clone();
        is_top_list(ask).then(|| (200, json!({"value": [], "@odata.nextLink": link})))
    })
    .await;
    let host = server.base.strip_prefix("http://").unwrap();
    for bad in [
        format!("{}{TOP}?$skip=100", other.base),
        format!("http://user:word@{host}{TOP}?$skip=100"),
        "no address".to_owned(),
        String::new(),
    ] {
        link.lock().unwrap().clone_from(&bad);
        // The host of the sign-in is allowed for the sign-in only.
        let urls = BaseUrls {
            graph_login: other.base.clone(),
            ..server.client().urls
        };
        for client in [server.client(), Client::new(urls)] {
            let result = client.open().list_folders().await;
            assert_error(result, "graph:host-refused", ErrorClass::Fatal);
        }
    }
    let requests = other.requests();
    assert_eq!(tokens(&requests), requests.len(), "{requests:?}");
    assert_eq!(count(&server.requests(), "GET http"), 0);
}

#[tokio::test]
async fn a_hostile_folder_list_comes_to_an_end() {
    let item = |id: &str| json!({"id": id, "displayName": id, "childFolderCount": 1});
    // Lists itself as its child, and its parent too.
    let circle = scripted(move |ask| {
        let (top, a, b) = (is_top_list(ask), is_children_of(ask, "a"), item("a"));
        if top {
            Some((200, json!({"value": [b, item("b")]})))
        } else if a || is_children_of(ask, "b") {
            Some((200, json!({"value": [item("a"), item("b"), item("c")]})))
        } else {
            is_children_of(ask, "c").then(|| (200, json!({"value": [item("a")]})))
        }
    })
    .await;
    let mailbox = circle.client().open();
    let folders = mailbox.list_folders().await.unwrap();
    // The inbox is in no list, and it is there all the same.
    let ids: Vec<_> = folders.iter().map(|f| f.native.as_str()).collect();
    assert_eq!(ids, ["a", "b", "c", "inbox-id"]);
    assert_eq!(id(&mailbox, &["INBOX"]).await, "inbox-id");
    assert_eq!(count(&circle.requests(), "GET "), 8 + 1 + 4);

    // A next link that names itself.
    let round = scripted(|ask| {
        let link = format!("{}{}", ask.base, ask.line.strip_prefix("GET ")?);
        is_top_list(ask).then(|| (200, json!({"value": [], "@odata.nextLink": link})))
    })
    .await;
    let result = round.client().open().list_folders().await;
    assert_error(result, "graph:connection-lost", TRANSIENT);

    // Always one more level.
    let deep = scripted(|ask| {
        let level = ask.line.split("/mailFolders").nth(1)?;
        let level = level.trim_matches('/').split("/childFolders").next()?;
        let next = level.parse::<u32>().map_or(1, |level| level + 1);
        let list = ask.line.contains("includeHiddenFolders");
        let child = json!({"id": next.to_string(), "displayName": "x", "childFolderCount": 1});
        list.then(|| (200, json!({"value": [child]})))
    })
    .await;
    let result = deep.client().open().list_folders().await;
    assert_error(result, "graph:connection-lost", TRANSIENT);
}

#[tokio::test]
async fn an_answer_that_cannot_be_read_is_a_lost_one() {
    for body in [
        json!("text"),
        json!({}),
        json!({"value": [{"displayName": "no id"}]}),
        json!({"value": [{"id": 7}]}),
    ] {
        let server = scripted(move |ask| is_top_list(ask).then(|| (200, body.clone()))).await;
        let result = server.client().open().list_folders().await;
        assert_error(result, "graph:connection-lost", TRANSIENT);
    }
}

#[tokio::test]
async fn missing_fields_of_a_folder_are_filled_in() {
    let server = scripted(|ask| {
        if is_top_list(ask) {
            let bare = json!({"id": "n", "displayName": "", "isHidden": null});
            let full = json!({"id": "f/?#", "displayName": "F", "childFolderCount": 0,
                "totalItemCount": 5});
            return Some((200, json!({"value": [bare, full]})));
        }
        let below = json!({"value": [{"id": "x", "displayName": "X", "totalItemCount": -1, "isHidden": true}, {"id": "y", "displayName": null}]});
        is_children_of(ask, "n").then_some((200, below))
    })
    .await;
    let mailbox = server.client().open();
    let folders = mailbox.list_folders().await.unwrap();
    let shown: Vec<_> = folders
        .iter()
        .map(|f| (f.path.to_string(), f.hidden, f.count))
        .collect();
    let text = |name: &str| name.to_owned();
    assert_eq!(
        shown,
        [
            (text("(unnamed)"), false, None),
            (text("F"), false, Some(5)),
            // No count of children is no proof that there are none.
            (text("(unnamed)/X"), true, None),
            (text("(unnamed)/(unnamed)"), false, None),
            (text("Inbox"), false, None),
        ]
    );
    // An id and an address are one part of the path, whatever they hold.
    let _ = mailbox.ensure_folder(&path(&["f", "new"])).await;
    let mut at = endpoint();
    at.mailbox = Account::parse("a/../b?c#d@example.com").unwrap();
    let _ = server.client().open_at(&at).unwrap().list_folders().await;
    let requests = server.requests();
    assert!(requests.iter().any(|r| r.starts_with(
        "POST /v1.0/users/user%40new.example.com/mailFolders/f%2F%3F%23/childFolders"
    )));
    let user = "/v1.0/users/a%2F..%2Fb%3Fc%23d%40example.com/mailFolders/inbox?";
    assert_eq!(count(&requests, &format!("GET {user}")), 1);
}

/// Outlook does not show such a folder, so nobody would find the mail in it. This is about folders that people made: the
/// eight that the server gives for a fixed name, as `archive`, are taken as they are.
#[tokio::test]
async fn a_hidden_folder_never_takes_the_mail_of_one_that_people_see() {
    let (fake, client) = start().await;
    let hidden: [&[&str]; 3] = [&["Files"], &["Files_"], &["Work", "Sub"]];
    for names in hidden {
        fake.add_folder(USER, names);
        fake.hide(USER, names);
    }
    let cases: [(&[&str], &[&str]); 4] = [
        (&["files", "Sub"], &["files__", "Sub"]),
        (&["Files"], &["files__"]),
        (&["Work", "Sub"], &["Work", "Sub_"]),
        // Made while the mailbox is open. The server says that the name is taken.
        (&["New"], &["New_"]),
    ];
    let mailbox = client.open();
    mailbox.list_folders().await.unwrap();
    fake.add_folder(USER, &["New"]);
    fake.hide(USER, &["New"]);
    for mailbox in [mailbox, client.open()] {
        for (asked, given) in cases {
            let folder = ensure(&mailbox, asked).await;
            assert_eq!((&folder.path, folder.hidden), (&path(given), false));
        }
    }
    // Four of these are new, and one clashed.
    assert_eq!(posts(&fake), 5);

    // All names of the archive mean one folder, but not a hidden one.
    for (asked, given) in [("Archivio", "Archivio_"), ("Archive", "Archive")] {
        let (fake, client) = start().await;
        fake.add_folder(USER, &["Archivio"]);
        fake.hide(USER, &["Archivio"]);
        for _ in 0..2 {
            let folder = ensure(&client.open(), &[asked]).await;
            assert_eq!((folder.path, folder.hidden), (path(&[given]), false));
        }
    }
}

/// Else a server that always says so would get folders without end.
#[tokio::test]
async fn a_new_folder_that_the_server_calls_hidden_is_taken() {
    let server = scripted(|ask| {
        let made = json!({"id": "n", "displayName": ask.body["displayName"], "isHidden": true});
        ask.line.ends_with("/mailFolders").then_some((201, made))
    });
    let mailbox = server.await.client().open();
    let folder = tokio::time::timeout(Duration::from_secs(10), ensure(&mailbox, &["Files"])).await;
    let folder = folder.unwrap();
    assert_eq!((folder.path, folder.hidden), (path(&["Files"]), false));
}

/// The database refuses U+0000. The name as the program shows it finds the folder again.
#[tokio::test]
async fn a_name_with_a_zero_character_is_shown_and_found_without_it() {
    let server = scripted(|ask| {
        let folder = json!({"id": "zero", "displayName": "A\u{0}B", "childFolderCount": 0});
        is_top_list(ask).then(|| (200, json!({"value": [folder]})))
    })
    .await;
    let mailbox = server.client().open();
    let folders = mailbox.list_folders().await.unwrap();
    assert_eq!(folders[0].path, path(&["A\u{FFFD}B"]));
    assert_eq!(id(&mailbox, &["a\u{FFFD}b"]).await, "zero");
    assert_eq!(count(&server.requests(), "POST "), 0);
}

/// Keeps the folders made at its top without the spaces around the name. Two names with one `form`
/// are one name. `there` are the first folders.
async fn keeping(there: &[&str], form: fn(&str) -> String) -> Scripted {
    let made: Vec<_> = there.iter().map(|name| (*name).to_owned()).collect();
    let made = Mutex::new(made);
    scripted(move |ask| {
        let mut made = made.lock().unwrap();
        let item = |name: &String| json!({"id": format!("id-{name}"), "displayName": name});
        if is_top_list(ask) {
            return Some((
                200,
                json!({"value": made.iter().map(item).collect::<Vec<_>>()}),
            ));
        }
        let name = ask.body["displayName"].as_str()?.trim().to_owned();
        if made.iter().any(|has| form(has) == form(&name)) {
            return Some((409, json!({"error": {"code": "ErrorFolderExists"}})));
        }
        made.push(name.clone());
        Some((201, item(&name)))
    })
    .await
}

/// Exchange may keep a name in another form than it was sent.
#[tokio::test]
async fn a_name_that_the_server_trims_is_found_again() {
    let server = keeping(&[], str::to_owned).await;
    let client = server.client();
    let posts = || count(&server.requests(), "POST ");
    let mailbox = client.open();
    for _ in 0..2 {
        assert_eq!(id(&mailbox, &["Notes "]).await, "id-Notes");
    }
    assert_eq!(posts(), 1);
    let mailbox = client.open();
    for _ in 0..2 {
        assert_eq!(id(&mailbox, &["Notes "]).await, "id-Notes");
    }
    assert_eq!(posts(), 2);
}

/// Names that differ for `lower` and are one name for the server.
#[tokio::test]
async fn a_name_the_server_holds_for_equal_is_found() {
    let form = |name: &str| name.to_lowercase().replace("e\u{301}", "\u{e9}");
    let (composed, decomposed) = ("Caf\u{e9}", "Cafe\u{301}");
    for (has, asked) in [
        (composed, decomposed),
        (decomposed, composed),
        (composed, " CAFE\u{301} "),
        ("ΣΑΣ", "σας"),
        ("σας", "ΣΑΣ"),
    ] {
        let server = keeping(&[], form).await;
        let same = server.client().open();
        let made = id(&same, &[has]).await;
        for mailbox in [same, server.client().open()] {
            for name in [asked, asked, &format!("{asked}  ")] {
                assert_eq!(id(&mailbox, &[name]).await, made, "{has} {name}");
            }
        }
        // One made it. Each mailbox asked once for each new spelling, and then knew it.
        assert_eq!(count(&server.requests(), "POST "), 5, "{has} {asked}");
    }

    // One of the same name in another place does not count.
    let (fake, client) = start().await;
    let mailbox = client.open();
    fake.add_folder(USER, &["Other", "ΣΑΣ"]);
    let top = fake.add_folder(USER, &["ΣΑΣ"]);
    ensure(&mailbox, &["Other"]).await;
    assert_eq!(id(&mailbox, &["σας"]).await, top);

    // Two of them fit, so neither is taken, and the mail gets a folder of its own.
    let server = keeping(&[composed, decomposed], form).await;
    let mailbox = server.client().open();
    let own = id(&mailbox, &["Caf\u{e9} "]).await;
    assert_eq!(own, "id-Caf\u{e9} _");
    // Before the server says that a name is taken, only the plain comparison counts.
    assert_eq!(id(&mailbox, &[composed]).await, format!("id-{composed}"));
    let other = id(&mailbox, &[decomposed]).await;
    assert_eq!(other, format!("id-{decomposed}"));
}

/// Microsoft gives one folder for both names when a mailbox has its archive in the inbox.
#[tokio::test]
async fn an_inbox_that_is_also_the_archive_stays_the_inbox() {
    let server = scripted(|ask| {
        let one = json!({"id": "one", "displayName": "Eingang"});
        if ask.line.contains("/inbox?") || ask.line.contains("/archive?") {
            return Some((200, one));
        }
        if is_top_list(ask) {
            return Some((200, json!({"value": [one]})));
        }
        let made = json!({"id": "made", "displayName": "Projects"});
        ask.line.starts_with("POST /v1.0/").then_some((201, made))
    })
    .await;
    let mailbox = server.client().open();
    let inbox = ensure(&mailbox, &["INBOX"]).await;
    assert_eq!(
        (inbox.native.as_str(), inbox.role),
        ("one", FolderRole::Inbox)
    );
    assert_eq!(id(&mailbox, &["INBOX", "Projects"]).await, "made");
    let requests = server.requests();
    assert_eq!(count(&requests, "POST "), 1);
    assert!(requests.last().unwrap().ends_with("/one/childFolders"));
}

#[tokio::test]
async fn a_clash_reads_also_what_is_below() {
    let (fake, client) = start().await;
    let mailbox = client.open();
    mailbox.list_folders().await.unwrap();
    fake.add_folder(USER, &["Zebra", "Sub", "Deep"]);
    // A walk that fails leaves nothing half read.
    fake.fault("GET /mailFolders/*/childFolders", 1, Fault::Status(502));
    assert_error(
        mailbox.ensure_folder(&path(&["zebra"])).await,
        "graph:502:BadGateway",
        TRANSIENT,
    );
    ensure(&mailbox, &["zebra"]).await;
    let walks = count(&fake.requests(), &format!("GET {TOP}/inbox?"));
    assert_eq!(walks, 1, "the rest of the tree is not read again");
    let sorted = async |mailbox: &GraphMailbox| {
        let mut all = mailbox.list_folders().await.unwrap();
        all.sort_by_key(|folder| folder.path.to_string());
        all
    };
    let all = sorted(&mailbox).await;
    assert!(
        all.iter()
            .any(|f| f.path == path(&["Zebra", "Sub", "Deep"]))
    );
    assert_eq!(all, sorted(&client.open()).await);
}

/// Like the default of `scripted`, with one folder more, `p`. The first answer to a request with
/// `at` in its line has this status, promises 10 bytes and sends 2.
async fn cut(status: u16, at: &'static str) -> Scripted {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&log);
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut text = Vec::new();
            // The form of the token request ends with these words, any other request with its head.
            while !text.ends_with(b"\r\n\r\n") && !text.ends_with(b"client_credentials") {
                if socket.read_buf(&mut text).await.unwrap() == 0 {
                    break;
                }
            }
            let text = String::from_utf8(text).unwrap();
            let line = text.split(" HTTP/").next().unwrap().to_owned();
            let (tokens, again) = {
                let mut seen = seen.lock().unwrap();
                let again = seen.contains(&line);
                seen.push(line.clone());
                (tokens(&seen), again)
            };
            let (status, body, more) = if line.ends_with("/token") {
                let token = format!("t{tokens}");
                let body = json!({"access_token": token, "expires_in": 3599});
                (200, body.to_string(), 0)
            } else if line.contains(at) && !again {
                (status, "no".to_owned(), 8)
            } else if line.contains("/inbox?") && text.contains(&format!("Bearer t{tokens}")) {
                let inbox = json!({"id": "inbox-id", "displayName": "Inbox"});
                (200, inbox.to_string(), 0)
            } else if line.contains("/mailFolders?") {
                let folder = json!({"id": "p", "displayName": "Projects", "childFolderCount": 1});
                (200, json!({"value": [folder]}).to_string(), 0)
            } else if line.contains("?includeHiddenFolders=") {
                (200, json!({"value": []}).to_string(), 0)
            } else {
                let error = json!({"error": {"code": "ErrorItemNotFound"}});
                (404, error.to_string(), 0)
            };
            let length = body.len() + more;
            let answer = format!(
                "HTTP/1.1 {status} X\r\nconnection: close\r\ncontent-length: {length}\r\n\r\n{body}"
            );
            socket.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    Scripted { base, log }
}

#[tokio::test]
async fn a_status_counts_when_its_body_breaks_off() {
    let server = cut(401, "/inbox?").await;
    let folders = server.client().open().list_folders().await.unwrap();
    assert_eq!(folders[1].native, "inbox-id");
    assert_eq!(tokens(&server.requests()), 2);
    for (status, code) in [
        (403, "graph:403:unknown"),
        // Every mailbox has an inbox.
        (404, "graph:404:unknown"),
        (507, "graph:over-quota"),
    ] {
        let server = cut(status, "/inbox?").await;
        let result = server.client().open().list_folders().await;
        assert_error(result, code, ErrorClass::Fatal);
        assert_eq!(server.requests().len(), 2);
    }
}

#[tokio::test]
async fn a_cut_404_still_says_that_a_folder_is_not_there() {
    // No archive is no fault. Without the children of a folder the tree is read once more.
    for (at, walks) in [("/archive?", 1), ("/p/childFolders?", 2)] {
        let server = cut(404, at).await;
        let result = server.client().open().list_folders().await;
        let folders = result.unwrap_or_else(|e| panic!("{at}: {e:?}"));
        let ids: Vec<_> = folders.iter().map(|f| f.native.as_str()).collect();
        assert_eq!(ids, ["p", "inbox-id"], "{at}");
        assert!(folders.iter().all(|f| f.role != FolderRole::Archive));
        let requests = server.requests();
        let inbox = requests.iter().filter(|r| r.contains("/inbox?")).count();
        assert_eq!(inbox, walks, "{at}");
    }
}

#[tokio::test]
async fn a_busy_sign_in_host_is_no_refusal() {
    let busy = json!({"error": "temporarily_unavailable"});
    // Without a body nobody has said that the secret is wrong.
    for (status, body) in [
        (400, busy.clone()),
        (401, busy),
        (400, Value::Null),
        (401, Value::Null),
    ] {
        let server =
            scripted(move |ask| ask.line.ends_with("/token").then(|| (status, body.clone()))).await;
        assert_error(
            server.client().open().list_folders().await,
            "graph:token:unavailable",
            ErrorClass::Unavailable,
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn parallel_calls_with_a_refused_token_renew_it_once() {
    let server = scripted(|ask| {
        let refused = !ask.line.ends_with("/token") && ask.token == "Bearer t1";
        let body = json!({"error": {"code": "InvalidAuthenticationToken"}});
        refused.then_some((401, body))
    })
    .await;
    let client = server.client();
    let calls: Vec<_> = (0..10)
        .map(|_| {
            let mailbox = client.open();
            tokio::spawn(async move { mailbox.list_folders().await.map(|_| ()) })
        })
        .collect();
    for call in calls {
        call.await.unwrap().unwrap();
    }
    assert_eq!(tokens(&server.requests()), 2);
}

#[tokio::test]
async fn each_refused_sign_in_has_its_code() {
    let error = |code: &str| json!({"error": code, "error_description": "hunter2"});
    let fatal = ErrorClass::Fatal;
    let later = ErrorClass::Unavailable;
    for (status, body, code, class) in [
        (401, error("invalid_client"), "invalid_client", fatal),
        (
            400,
            error("unauthorized_client"),
            "unauthorized_client",
            fatal,
        ),
        (400, error("invalid_request"), "invalid_request", fatal),
        (400, error("invalid_grant"), "invalid_grant", fatal),
        (400, error("invalid_scope"), "invalid_scope", fatal),
        (400, error("tenant contoso.com"), "refused", fatal),
        (400, json!([]), "refused", fatal),
        (500, error("invalid_client"), "unavailable", later),
        (503, json!([]), "unavailable", later),
        (429, error("invalid_request"), "unavailable", later),
        (200, json!("a page of a proxy"), "unavailable", later),
        (
            200,
            json!({"access_token": "a\nb", "expires_in": 9}),
            "unavailable",
            later,
        ),
    ] {
        let server =
            scripted(move |ask| ask.line.ends_with("/token").then(|| (status, body.clone()))).await;
        let result = server.client().open().list_folders().await;
        assert_error(result, &format!("graph:token:{code}"), class);
        assert_eq!(server.requests().len(), 1);
    }
    let gone = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", gone.local_addr().unwrap());
    drop(gone);
    let server = scripted(|_| None).await;
    let urls = |graph: &str, login: &str| BaseUrls {
        graph: graph.to_owned(),
        graph_login: login.to_owned(),
        ..BaseUrls::default()
    };
    let result = Client::new(urls(&server.base, &address)).open();
    let result = result.list_folders().await;
    assert_error(result, "graph:token:unavailable", later);
    let result = Client::new(urls(&address, &server.base)).open();
    let result = result.list_folders().await;
    assert_error(result, "graph:connect-failed", later);
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn the_log_names_status_and_code_and_nothing_else() {
    let (fake, client) = start().await;
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::TRACE)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    fake.fault("POST /mailFolders", 1, Fault::Status(403));
    let result = client.open().ensure_folder(&path(&["Geheim"])).await;
    assert!(result.is_err());
    fake.fault("GET /mailFolders", 1, Fault::DropConnection);
    assert!(client.open().list_folders().await.is_err());
    let mut at = endpoint();
    at.credential.secret = "wrong".into();
    assert!(client.open_at(&at).unwrap().list_folders().await.is_err());

    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    for wanted in [
        "DEBUG emaigrator_connectors::graph: no use for this answer method=GET status=404 code=graph:404:ErrorItemNotFound",
        "method=POST status=403 code=graph:403:ErrorAccessDenied",
        "method=GET code=graph:connection-lost",
        "method=POST status=401 code=graph:token:invalid_client",
    ] {
        assert!(text.contains(wanted), "{wanted}: {text}");
    }
    for hidden in [
        "new.example",
        "Geheim",
        "hunter2",
        "AAMk",
        "wrong",
        FakeGraph::TENANT,
        FakeGraph::CLIENT,
        FakeGraph::SECRET,
    ] {
        assert!(!text.contains(hidden), "{hidden}: {text}");
    }
}

/// Exchange lets a user make a folder with the name of a standard one. The mail of the standard
/// folder does not go there.
#[tokio::test]
async fn the_standard_folder_wins_over_a_folder_with_its_name() {
    let (fake, client) = start().await;
    let own = fake.add_folder(USER, &["Sent"]);
    let mailbox = client.open();
    let folders = mailbox.list_folders().await.unwrap();
    let sent = folders.iter().find(|f| f.role == FolderRole::Sent).unwrap();
    assert_ne!(sent.native, own);
    for name in ["Sent", "sent", "Sent Items"] {
        assert_eq!(id(&mailbox, &[name]).await, sent.native, "{name}");
    }
    assert_eq!(posts(&fake), 0);
}

#[tokio::test]
async fn a_name_that_is_taken_is_found_whatever_the_status_is() {
    for status in [400, 409, 422] {
        // Somebody else makes the folder between our list and our request.
        let made = Mutex::new(false);
        let server = scripted(move |ask| {
            let mut made = made.lock().unwrap();
            if is_top_list(ask) && *made {
                let item = json!({"id": "theirs", "displayName": "Neu"});
                return Some((200, json!({"value": [item]})));
            }
            ask.body["displayName"].as_str()?;
            *made = true;
            Some((status, json!({"error": {"code": "ErrorFolderExists"}})))
        })
        .await;
        let mailbox = server.client().open();
        assert_eq!(id(&mailbox, &["Neu"]).await, "theirs", "{status}");
        assert_eq!(count(&server.requests(), "POST "), 1, "{status}");
    }
}
