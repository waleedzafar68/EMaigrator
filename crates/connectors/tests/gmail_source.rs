//! A Gmail mailbox read through the shipped factory, against the fake Google.
#![allow(clippy::unwrap_used, clippy::panic)]

mod log;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use emaigrator_connectors::{
    BaseUrls, ConnectionSpec, ConnectorFactory as _, Connectors, Credential, Endpoint, ImapTls,
    Pacer, Rates,
    gmail::{Call, cost, scope},
};
use emaigrator_core::{
    Account, Attachments, AuthMethod, ErrorClass, ErrorCode, Flags, Folder, FolderPath, FolderRole,
    GraphSettings, ImapSettings, ItemKind, LimitSettings, ListItem, ListQuery, MailError,
    MailSource, MessageMeta, Probe, Side, SourceRef, Window, explain,
};
use emaigrator_testkit::{FakeGmail, FakeImap, Fault, message};
use futures_util::{StreamExt as _, future::join_all};
use log::Log;
use serde_json::{Value, json};
use time::macros::datetime;
use tokio::{
    net::TcpListener,
    time::{Instant, timeout},
};

const USER: &str = "user@old.example.com";
/// 2 January 2026, 03:04:05.678 UTC.
const MS: i64 = 1_767_323_045_678;
const GET: &str = "GET /messages/*";
const LIST: &str = "GET /messages";

/// No test waits for the unit budget, but the one that measures it.
fn fast() -> LimitSettings {
    LimitSettings {
        gmail_imports_per_second: 1_000_000,
        ..LimitSettings::default()
    }
}

fn connectors_at(urls: BaseUrls, limits: LimitSettings) -> Arc<Connectors> {
    let (imap, graph) = (ImapSettings::default(), GraphSettings::default());
    Connectors::new(imap, graph, limits, urls).unwrap()
}

fn endpoint(key: &Value) -> Endpoint {
    endpoint_with(key.to_string())
}

fn endpoint_with(secret: String) -> Endpoint {
    Endpoint {
        spec: ConnectionSpec::Gmail { account: None },
        credential: Credential {
            auth: AuthMethod::GmailServiceAccountDwd,
            secret: secret.into(),
        },
        mailbox: Account::parse(USER).unwrap(),
    }
}

async fn open(google: &FakeGmail) -> Box<dyn MailSource> {
    let connectors = connectors_at(google.urls(), fast());
    let source = connectors.source(&endpoint(&google.key_file())).await;
    source.unwrap()
}

fn mail(id: &str) -> Vec<u8> {
    message(Some(&format!("<{id}@x.example>")), "s", "text", &[])
}

async fn list(
    source: &dyn MailSource,
    folder: &Folder,
    query: ListQuery,
) -> Vec<Result<ListItem, MailError>> {
    source.list_messages(folder, query).collect().await
}

fn meta(item: Result<ListItem, MailError>) -> MessageMeta {
    match item.unwrap() {
        ListItem::Message(meta) => *meta,
        ListItem::Unreadable { error, .. } => panic!("{error:?}"),
    }
}

async fn metas(source: &dyn MailSource, folder: &Folder) -> Vec<MessageMeta> {
    let items = list(source, folder, ListQuery::default()).await;
    items.into_iter().map(meta).collect()
}

async fn refs(source: &dyn MailSource, folder: &Folder) -> Vec<String> {
    let refs = source.list_refs(folder).map(|at| at.unwrap().0);
    refs.collect().await
}

fn at(id: &str) -> SourceRef {
    SourceRef(id.to_owned())
}

/// A folder as the ledger keeps it.
fn stored(native: &str) -> Folder {
    Folder {
        path: FolderPath(vec!["Work".into()]),
        native: native.into(),
        role: FolderRole::None,
        selectable: true,
        hidden: false,
        count: None,
    }
}

fn check(error: &MailError, code: &str, class: ErrorClass) {
    assert_eq!((error.code.as_str(), error.class), (code, class));
    assert!(explain(&error.code).is_some(), "{code} has no rule");
}

fn count(google: &FakeGmail, part: &str) -> usize {
    let requests = google.requests();
    requests.iter().filter(|line| line.contains(part)).count()
}

/// The five messages of vector V-9.
async fn v9() -> (FakeGmail, Vec<String>) {
    let google = FakeGmail::start(USER).await;
    google.add_label("Label_10", "Work");
    google.add_label("Label_12", "alpha");
    let labels: [&[&str]; 5] = [
        &["INBOX", "IMPORTANT", "CATEGORY_UPDATES", "Label_10"],
        &["Label_12", "Label_10", "STARRED", "UNREAD"],
        &["SENT"],
        &[],
        &["TRASH", "INBOX"],
    ];
    let add = |(n, labels): (usize, &&[&str])| {
        let raw = if n == 1 {
            message(Some("<m1@x.example>"), "s", "text", &[("a.pdf", 5)])
        } else {
            mail(&format!("m{n}"))
        };
        google.add_message(labels, MS + 1000 * i64::try_from(n).unwrap(), &raw)
    };
    let ids = labels.iter().enumerate().map(add).collect();
    (google, ids)
}

#[tokio::test]
async fn g27_every_message_is_listed_once_in_its_folder() {
    let (google, ids) = v9().await;
    let source = open(&google).await;
    let folders = source.list_folders().await.unwrap();
    let mut shown: Vec<_> = folders
        .iter()
        .map(|f| (f.path.to_string(), f.role, f.count.unwrap()))
        .collect();
    assert_eq!(shown[0].0, "INBOX");
    shown.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        shown,
        [
            ("Archive".to_owned(), FolderRole::Archive, 1),
            ("INBOX".to_owned(), FolderRole::Inbox, 1),
            ("SENT".to_owned(), FolderRole::Sent, 1),
            ("TRASH".to_owned(), FolderRole::Trash, 1),
            ("Work".to_owned(), FolderRole::None, 1),
        ]
    );
    let mut placed = BTreeMap::new();
    for folder in &folders {
        for found in metas(&*source, folder).await {
            assert_eq!(found.kind, ItemKind::Mail);
            placed.insert(found.at.0.clone(), (folder.path.to_string(), found));
        }
    }
    let place = |n: usize| placed[&ids[n]].0.as_str();
    assert_eq!(placed.len(), 5);
    assert_eq!(
        [0, 1, 2, 3, 4].map(place),
        ["INBOX", "Work", "SENT", "Archive", "TRASH"]
    );

    let found = &placed[&ids[1]].1;
    let flags = Flags {
        flagged: true,
        ..Flags::default()
    };
    assert_eq!((found.flags, &found.labels[..]), (flags, &both()[..]));
    assert!(placed[&ids[0]].1.flags.seen);
    assert_eq!(placed[&ids[0]].1.labels, ["Work"]);
    let received = found.received_at.unwrap();
    assert_eq!(received, datetime!(2026-01-02 03:04:06.678 UTC));
    assert_eq!(found.attachments, Attachments::Unknown);

    let work = folders.iter().find(|f| f.path.name() == "Work").unwrap();
    let before = google.requests().len();
    let opened = source.open(work, &at(&ids[1])).await.unwrap();
    assert_eq!((opened.flags, opened.labels), (flags, both()));
    let kept = google.messages();
    let kept = kept.iter().find(|m| m.id == ids[1]).unwrap();
    assert_eq!(opened.raw.0, kept.raw);
    assert_eq!(google.requests().len(), before + 1);

    // One request gives the names of the files and all the rest.
    let query = ListQuery {
        attachments: true,
        ..ListQuery::default()
    };
    let with_files = meta(list(&*source, work, query).await.remove(0));
    assert_eq!(google.requests().len(), before + 2);
    let Attachments::Known(files) = &with_files.attachments else {
        panic!("{:?}", with_files.attachments);
    };
    let names: Vec<_> = files.iter().map(|f| f.name.as_deref()).collect();
    assert_eq!(names, [Some("a.pdf")]);
    let same = MessageMeta {
        attachments: Attachments::Unknown,
        ..with_files
    };
    assert_eq!(same, *found);

    // It only reads, and the address of the person stands in no request.
    let mut requests = google.requests();
    requests.retain(|line| !line.starts_with("GET /gmail/v1/users/me/"));
    assert_eq!(requests, ["POST /token"]);
}

fn both() -> Vec<String> {
    vec!["alpha".to_owned(), "Work".to_owned()]
}

#[tokio::test]
async fn g41_folded_message_id_gives_the_same_key() {
    let google = FakeGmail::start(USER).await;
    google.add_message(
        &["INBOX"],
        MS,
        b"Message-ID:\r\n <long@x.example>\r\nSubject: =?UTF-8?B?R3LDvMOf?=\r\n =?UTF-8?Q?e_an_alle?=\r\nFrom: a@b.example\r\n\r\ntext",
    );
    // Another case of the name, and a subject that is only folded.
    google.add_message(
        &["INBOX"],
        MS,
        b"message-id: <One@x.example>\r\nSubject: one\r\n two\r\n\r\ntext",
    );
    let source = open(&google).await;
    let folders = source.list_folders().await.unwrap();
    let found = metas(&*source, &folders[0]).await;
    let shown: Vec<_> = found
        .iter()
        .map(|m| {
            let (id, subject) = (m.message_id.as_deref(), m.subject.as_deref());
            (m.identity.as_str(), id.unwrap(), subject.unwrap())
        })
        .collect();
    assert_eq!(
        shown,
        [
            (
                "mid:long@x.example",
                "long@x.example",
                "Gr\u{fc}\u{df}e an alle"
            ),
            ("mid:one@x.example", "One@x.example", "one two"),
        ]
    );
    // The header alone says all of it.
    assert_eq!(count(&google, "format=raw"), 0);
}

/// The same bytes and the same date at both servers.
#[tokio::test]
async fn a_message_gets_the_same_key_from_gmail_and_from_imap() {
    let bare = |rest: &str| format!("Subject: s\r\n{rest}").into_bytes();
    let mails = [
        message(None, "Gr\u{fc}\u{df}e", "a body", &[("a.pdf", 5)]),
        message(Some("<Known@x.example>"), "s", "a body", &[]),
        bare("From: \"A, B\" <a@b.example>, c@d.example\r\nTo: e@f.example\r\n\r\ntext\r\n"),
        bare("Message-ID: \r\n\r\ntext"),
        bare("Message-ID: <>\r\nDate: Mon, 1 Jan 2024 00:00:00 +0000\r\n\r\n"),
        b"Content-Type: text/html\r\n\r\n<p>only html</p>".to_vec(),
        b"no header at all".to_vec(),
    ];
    let (google, imap) = (FakeGmail::start(USER).await, FakeImap::start('/').await);
    imap.add_user(USER, "pw");
    for (n, mail) in mails.iter().enumerate() {
        google.add_message(&["INBOX"], MS + 1000 * i64::try_from(n).unwrap(), mail);
        let date = format!("02-Jan-2026 03:04:{:02} +0000", 5 + n);
        imap.append(USER, "INBOX", "", &date, mail);
    }
    let gmail = open(&google).await;
    let settings = ImapSettings {
        allowed_private_hosts: vec!["localhost".into()],
        allowed_ports: vec![imap.port()],
        extra_ca_file: Some(imap.ca_file()),
    };
    let graph = GraphSettings::default();
    let connectors = Connectors::new(settings, graph, fast(), google.urls()).unwrap();
    let mut at = endpoint_with("pw".into());
    at.credential.auth = AuthMethod::ImapBasic;
    at.spec = ConnectionSpec::Imap {
        host: "localhost".into(),
        port: imap.port(),
        tls: ImapTls::Implicit,
        account: None,
    };
    let imap = connectors.source(&at).await.unwrap();
    let mut keys = Vec::new();
    for source in [gmail, imap] {
        let folders = source.list_folders().await.unwrap();
        let inbox = folders.iter().find(|f| f.role == FolderRole::Inbox);
        let mut found = metas(&*source, inbox.unwrap()).await;
        found.sort_by_key(|m| m.received_at);
        let key = |m: MessageMeta| (m.identity.as_str().to_owned(), m.message_id, m.subject);
        keys.push(found.into_iter().map(key).collect::<Vec<_>>());
    }
    assert_eq!(keys[0].len(), mails.len());
    assert_eq!(keys[0], keys[1]);
    let distinct: BTreeSet<_> = keys[0].iter().map(|key| &key.0).collect();
    assert_eq!(distinct.len(), mails.len());
}

#[tokio::test]
async fn g89_each_side_asks_for_its_own_scopes() {
    let google = FakeGmail::start(USER).await;
    drop(open(&google).await);
    assert_eq!(
        google.scopes(),
        ["https://www.googleapis.com/auth/gmail.readonly"]
    );
    assert_eq!(google.scopes(), [scope(Side::From)]);
    assert_eq!(
        scope(Side::To),
        "https://www.googleapis.com/auth/gmail.insert https://www.googleapis.com/auth/gmail.labels https://www.googleapis.com/auth/gmail.readonly"
    );

    let connectors = connectors_at(google.urls(), fast());
    let at = endpoint(&google.key_file());
    for (status, answer, code, class) in [
        (
            401,
            "unauthorized_client",
            "gmail:token:unauthorized_client",
            ErrorClass::Fatal,
        ),
        (
            400,
            "invalid_grant",
            "gmail:token:invalid_grant",
            ErrorClass::Fatal,
        ),
        (
            401,
            "invalid_client",
            "gmail:token:invalid_client",
            ErrorClass::Fatal,
        ),
        (
            400,
            "invalid_scope",
            "gmail:token:invalid_scope",
            ErrorClass::Fatal,
        ),
        (
            403,
            "access_denied",
            "gmail:token:access_denied",
            ErrorClass::Fatal,
        ),
        // Its own words could name somebody.
        (
            400,
            "user@old.example.com",
            "gmail:token:refused",
            ErrorClass::Fatal,
        ),
        (
            400,
            "temporarily_unavailable",
            "gmail:token:unavailable",
            ErrorClass::Unavailable,
        ),
        (
            429,
            "slow_down",
            "gmail:token:unavailable",
            ErrorClass::Unavailable,
        ),
        (
            503,
            "backendError",
            "gmail:token:unavailable",
            ErrorClass::Unavailable,
        ),
        (
            302,
            "elsewhere",
            "gmail:token:unavailable",
            ErrorClass::Unavailable,
        ),
    ] {
        google.refuse("POST /token", status, answer);
        check(&connectors.source(&at).await.err().unwrap(), code, class);
    }
    google.fault("POST /token", 1, Fault::DropConnection);
    let error = connectors.source(&at).await.err().unwrap();
    check(&error, "gmail:token:unavailable", ErrorClass::Unavailable);
    let rule = explain(&ErrorCode::new("gmail:token:unauthorized_client")).unwrap();
    for scope in scope(Side::To).split(' ') {
        assert!(rule.suggestion.contains(scope), "{}", rule.suggestion);
    }
    assert!(rule.suggestion.contains("up to 24 hours"));
}

#[tokio::test(start_paused = true)]
async fn o09_reading_stays_inside_the_unit_budget() {
    let calls = [
        Call::Profile,
        Call::Labels,
        Call::CreateLabel,
        Call::List,
        Call::Metadata,
        Call::Raw,
        Call::Import,
    ];
    assert_eq!(calls.map(cost), [1, 1, 5, 5, 20, 60, 25]);
    let pacer = Pacer::new(Rates::gmail(&LimitSettings::default()));
    let start = Instant::now();
    for _ in 0..75 {
        drop(pacer.acquire(cost(Call::Metadata), 0).await);
        drop(pacer.acquire(cost(Call::Raw), 0).await);
    }
    let took = start.elapsed();
    let expected = Duration::from_secs(58)..=Duration::from_secs(61);
    assert!(expected.contains(&took), "{took:?}");
}

/// Every request of a real listing pays its units, also when four are open.
#[tokio::test(start_paused = true)]
async fn o09_every_request_pays_its_units() {
    // A paused clock jumps over the time limits while a request is on the wire.
    let ticker = tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    });
    let google = FakeGmail::start(USER).await;
    for n in 0..60 {
        google.add_label(&format!("Label_{n}"), &format!("L{n}"));
    }
    for n in 0..20 {
        // Every other one needs its body too.
        let id = (n % 2 == 0).then(|| format!("<m{n}@x.example>"));
        google.add_message(&["INBOX"], MS + n, &message(id.as_deref(), "s", "t", &[]));
    }
    let connectors = connectors_at(google.urls(), LimitSettings::default());
    let source = connectors.source(&endpoint(&google.key_file())).await;
    let source = source.unwrap();
    let start = Instant::now();
    let folders = source.list_folders().await.unwrap();
    let placed = start.elapsed();
    // Labels, all ids, 5 system labels, the chats and 60 labels: 1 + 67 * 5 units.
    assert_eq!(count(&google, "maxResults=500"), 67);
    assert!(placed >= Duration::from_millis(2_300), "{placed:?}");
    assert_eq!(metas(&*source, &folders[0]).await.len(), 20);
    // And 20 * 20 + 10 * 60. The first 100 are free.
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(12_300), "{took:?}");
    // The clock also runs while a request is on the wire, so the end is not exact.
    assert!(took < Duration::from_secs(30), "{took:?}");
    ticker.abort();
}

#[tokio::test]
async fn mail_new_2_a_deleted_label_never_lists_the_mailbox() {
    let (google, _) = v9().await;
    google.remove_label("Label_10");
    for native in [
        "Label_10",
        "Label_10,Label_12",
        "Label_12,Label_10",
        "",
        "INBOX,",
        "UNREAD",
        "label_12",
    ] {
        let source = open(&google).await;
        let folder = stored(native);
        let items = list(&*source, &folder, ListQuery::default()).await;
        let [Err(error)] = &items[..] else {
            panic!("{native}: {items:?}");
        };
        // Not `Gone`: its mail is still in the mailbox.
        check(error, "gmail:label-not-found", ErrorClass::Rejected);
        let found: Vec<_> = source.list_refs(&folder).collect().await;
        assert_eq!(found, [Err(error.clone())], "{native}");
    }
    assert_eq!(count(&google, "/messages/"), 0);
}

/// Its mail would stand in the folder of another label, and nobody would know.
#[tokio::test]
async fn a_refused_list_of_a_label_is_not_an_empty_one() {
    let (google, _) = v9().await;
    let source = open(&google).await;
    google.before(LIST, 3, |google| {
        google.refuse(LIST, 400, "failedPrecondition");
    });
    let error = source.list_folders().await.unwrap_err();
    check(&error, "gmail:400:failedPrecondition", ErrorClass::Rejected);
}

#[tokio::test]
async fn mail_new_2_labels_with_empty_parts_keep_their_mail() {
    let google = FakeGmail::start(USER).await;
    google.add_label("Label_1", "A//B");
    google.add_label("Label_2", "A/B");
    google.add_label("Label_3", "Archive");
    let ids = [
        google.add_message(&["Label_1"], MS, &mail("m1")),
        google.add_message(&["Label_2"], MS, &mail("m2")),
        google.add_message(&["Label_3"], MS, &mail("m3")),
        google.add_message(&[], MS, &mail("m4")),
    ];
    let source = open(&google).await;
    let folders = source.list_folders().await.unwrap();
    let shown: Vec<_> = folders
        .iter()
        .map(|f| (f.path.segments().to_vec(), f.role, f.count))
        .collect();
    let path = |names: &[&str]| names.iter().map(|&n| n.to_owned()).collect::<Vec<_>>();
    assert_eq!(
        shown,
        [
            (path(&["A", "B"]), FolderRole::None, Some(2)),
            // A label of this name shares the folder with mail that has none.
            (path(&["Archive"]), FolderRole::Archive, Some(2)),
        ]
    );
    for (folder, ids) in folders.iter().zip([&ids[..2], &ids[2..]]) {
        assert_eq!(refs(&*source, folder).await, ids);
        // Another session that knows only the stored folder.
        assert_eq!(metas(&*open(&google).await, folder).await.len(), 2);
    }
}

#[tokio::test]
async fn mail_new_6_the_key_file_cannot_choose_the_token_server() {
    let google = FakeGmail::start(USER).await;
    let mut key = google.key_file();
    for name in [
        "token_uri",
        "auth_uri",
        "aud",
        "audience",
        "universe_domain",
    ] {
        key[name] = json!("http://169.254.169.254/evil");
    }
    let connectors = connectors_at(google.urls(), fast());
    // The fake refuses every other audience than https://oauth2.googleapis.com/token.
    connectors.source(&endpoint(&key)).await.unwrap();
    assert_eq!(google.requests(), ["POST /token"]);
}

/// Everything that is wrong with the file is found before anything is sent.
#[tokio::test]
async fn a_key_file_that_is_of_no_use_sends_nothing() {
    let google = FakeGmail::start(USER).await;
    let good = google.key_file();
    let with = |name: &str, value: Value| {
        let mut key = good.clone();
        key[name] = value;
        key.to_string()
    };
    let pem = good["private_key"].as_str().unwrap().to_owned();
    let without = |name: &str| {
        let mut key = good.clone();
        key.as_object_mut().unwrap().remove(name);
        key.to_string()
    };
    let label = "PRIVATE KEY";
    let cut: String = pem
        .lines()
        .take(5)
        .chain(pem.lines().last())
        .fold(String::new(), |text, line| text + line + "\n");
    // An Ed25519 key, all zeros: another algorithm in the right wrapping.
    let ed25519 = format!(
        "-----BEGIN {label}-----\nMC4CAQAwBQYDK2VwBCIEIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n-----END {label}-----\n"
    );
    let connectors = connectors_at(google.urls(), fast());
    let text = good.to_string();
    for (what, secret) in [
        ("another type", with("type", json!("authorized_user"))),
        ("no type", without("type")),
        ("no address", without("client_email")),
        ("an empty address", with("client_email", json!(""))),
        ("no key id", without("private_key_id")),
        ("no key", without("private_key")),
        ("an empty key", with("private_key", json!(""))),
        ("no PEM", with("private_key", json!("hunter2"))),
        ("a cut key", with("private_key", json!(cut))),
        ("no RSA key", with("private_key", json!(ed25519))),
        ("a list as key", with("private_key", json!([pem]))),
        ("cut JSON", text[..text.len() / 2].to_owned()),
        ("a list", format!("[{text}]")),
        ("nothing", String::new()),
        ("a password", "hunter2".to_owned()),
    ] {
        let at = endpoint_with(secret);
        let error = connectors.source(&at).await.err().expect(what);
        check(&error, "gmail:config", ErrorClass::Fatal);
        let error = connectors.probe(Side::From, &at).await.unwrap_err();
        check(&error, "gmail:config", ErrorClass::Fatal);
    }
    let mut at = endpoint(&good);
    at.credential.auth = AuthMethod::ImapBasic;
    let error = connectors.source(&at).await.err().unwrap();
    check(&error, "gmail:config", ErrorClass::Fatal);
    assert_eq!(google.requests(), [""; 0]);
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one row for each answer")]
async fn mail_new_7_every_gmail_answer_has_its_own_code_and_class() {
    use ErrorClass::{Fatal, Gone, Rejected, Unavailable};
    let transient = ErrorClass::Transient { retry_after: None };
    let throttled = |retry_after| ErrorClass::Throttled { retry_after };
    let seven = Some(Duration::from_secs(7));
    let day = throttled(Some(Duration::from_mins(15)));
    let wait = |status| Trouble::Fault(Fault::StatusWithRetryAfter(status, "7".into()));
    let cases = [
        (
            Trouble::Fault(Fault::Status(500)),
            "gmail:500:backendError",
            transient,
        ),
        (
            Trouble::Fault(Fault::Status(502)),
            "gmail:502:backendError",
            transient,
        ),
        (
            Trouble::Fault(Fault::Status(503)),
            "gmail:503:backendError",
            transient,
        ),
        (
            Trouble::Fault(Fault::Status(504)),
            "gmail:504:backendError",
            transient,
        ),
        (
            Trouble::Refuse(408, "timeout"),
            "gmail:408:timeout",
            transient,
        ),
        (wait(503), "gmail:503:backendError", throttled(seven)),
        (
            wait(429),
            "gmail:429:userRateLimitExceeded",
            throttled(seven),
        ),
        (
            Trouble::Refuse(403, "rateLimitExceeded"),
            "gmail:403:rateLimitExceeded",
            throttled(None),
        ),
        (
            Trouble::Refuse(403, "userRateLimitExceeded"),
            "gmail:403:userRateLimitExceeded",
            throttled(None),
        ),
        (
            Trouble::Refuse(403, "quotaExceeded"),
            "gmail:403:quotaExceeded",
            day,
        ),
        (
            Trouble::Refuse(403, "dailyLimitExceeded"),
            "gmail:403:dailyLimitExceeded",
            day,
        ),
        (
            Trouble::Fault(Fault::Status(403)),
            "gmail:403:domainPolicy",
            Fatal,
        ),
        (
            Trouble::Refuse(400, "invalidArgument"),
            "gmail:400:invalidArgument",
            Rejected,
        ),
        // Only this word says that the message is not there.
        (Trouble::Refuse(404, "notFound"), "gmail:404:notFound", Gone),
        (
            Trouble::Refuse(404, "somethingElse"),
            "gmail:404:somethingElse",
            Rejected,
        ),
        // No single word, so it may name somebody.
        (
            Trouble::Refuse(403, "for user@old.example.com"),
            "gmail:403:forbidden",
            Fatal,
        ),
        (
            Trouble::Refuse(302, "elsewhere"),
            "gmail:connect-failed",
            Unavailable,
        ),
        (
            Trouble::Fault(Fault::DropConnection),
            "gmail:connection-lost",
            transient,
        ),
    ];
    for (trouble, code, class) in cases {
        // A new one each time: a throttle holds back the next request of the mailbox.
        let google = FakeGmail::start(USER).await;
        let id = google.add_message(&["INBOX"], MS, &mail("m"));
        let source = open(&google).await;
        match trouble {
            Trouble::Fault(fault) => google.fault(GET, 1, fault),
            Trouble::Refuse(status, reason) => google.refuse(GET, status, reason),
        }
        let error = source.open(&stored("INBOX"), &at(&id)).await.unwrap_err();
        check(&error, code, class);
        // The runner repeats, not the connector.
        assert_eq!(count(&google, "format=raw"), 1, "{code}");
        assert_eq!(google.scopes().len(), 1, "{code}");
    }

    let google = FakeGmail::start(USER).await;
    let id = google.add_message(&["INBOX"], MS, &mail("m"));
    let source = open(&google).await;
    google.fault(GET, 1, Fault::Status(401));
    let opened = source.open(&stored("INBOX"), &at(&id)).await.unwrap();
    assert_eq!(opened.raw.0, mail("m"));
    assert_eq!(
        (google.scopes().len(), count(&google, "format=raw")),
        (2, 2)
    );
    google.fault(GET, 2, Fault::Status(401));
    let error = source.open(&stored("INBOX"), &at(&id)).await.unwrap_err();
    check(&error, "gmail:401:authError", Fatal);
    assert_eq!(
        (google.scopes().len(), count(&google, "format=raw")),
        (3, 4)
    );

    // Nothing listens there any more.
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = free.local_addr().unwrap();
    drop(free);
    let urls = BaseUrls {
        google: format!("http://{address}"),
        ..google.urls()
    };
    let connectors = connectors_at(urls, fast());
    let source = connectors.source(&endpoint(&google.key_file())).await;
    let opened = source.unwrap().open(&stored("INBOX"), &at(&id)).await;
    check(&opened.unwrap_err(), "gmail:connect-failed", Unavailable);
}

enum Trouble {
    Fault(Fault),
    Refuse(u16, &'static str),
}

/// The pacer knows a throttle that comes as a 403, so the next request waits too.
#[tokio::test]
async fn a_throttle_with_status_403_holds_the_mailbox_back() {
    let google = FakeGmail::start(USER).await;
    let id = google.add_message(&["INBOX"], MS, &mail("m"));
    let source = open(&google).await;
    google.refuse(GET, 403, "rateLimitExceeded");
    let folder = stored("INBOX");
    let error = source.open(&folder, &at(&id)).await.unwrap_err();
    check(
        &error,
        "gmail:403:rateLimitExceeded",
        ErrorClass::Throttled { retry_after: None },
    );
    let second = at(&id);
    let again = source.open(&folder, &second);
    assert!(timeout(Duration::from_secs(1), again).await.is_err());
    assert_eq!(count(&google, "format=raw"), 1);
}

#[tokio::test]
async fn mail_new_11_an_empty_page_does_not_end_the_listing() {
    let google = FakeGmail::start(USER).await;
    let ids: Vec<_> = (0..3)
        .map(|n| google.add_message(&["INBOX"], MS + n, &mail(&format!("m{n}"))))
        .collect();
    let source = open(&google).await;
    google.page_sizes(&[2, 0, 1]);
    let folders = source.list_folders().await.unwrap();
    assert_eq!(folders[0].count, Some(3));
    assert_eq!(refs(&*source, &folders[0]).await, ids);
}

/// A server that never ends its list must not hold the run for ever.
#[tokio::test]
async fn a_page_that_points_to_itself_ends_the_listing_with_an_error() {
    let google = FakeGmail::start(USER).await;
    google.add_message(&["INBOX"], MS, &mail("m"));
    let source = open(&google).await;
    google.repeat_pages();
    let error = source.list_folders().await.unwrap_err();
    let transient = ErrorClass::Transient { retry_after: None };
    check(&error, "gmail:connection-lost", transient);
    assert_eq!(count(&google, "maxResults"), 2);
}

#[tokio::test]
async fn a_date_range_lists_only_the_messages_inside() {
    let google = FakeGmail::start(USER).await;
    let window = Window {
        since: Some(datetime!(2026-01-10 0:00 UTC)),
        before: Some(datetime!(2026-01-12 0:00 UTC)),
    };
    let ms = |date: time::OffsetDateTime| i64::try_from(date.unix_timestamp_nanos() / 1_000_000);
    let (since, before) = (
        ms(window.since.unwrap()).unwrap(),
        ms(window.before.unwrap()).unwrap(),
    );
    let mut inside = Vec::new();
    for (n, (label, date, is_inside)) in [
        ("INBOX", since - 1, false),
        ("INBOX", since, true),
        ("SENT", before - 1, true),
        ("INBOX", before, false),
        ("SENT", since - 1_000_000, false),
    ]
    .into_iter()
    .enumerate()
    {
        let id = google.add_message(&[label], date, &mail(&format!("m{n}")));
        if is_inside {
            inside.push(id);
        }
    }
    let source = open(&google).await;
    let query = ListQuery {
        window,
        attachments: false,
    };
    let mut found = Vec::new();
    for folder in source.list_folders().await.unwrap() {
        let items = list(&*source, &folder, query).await;
        found.extend(items.into_iter().map(|item| meta(item).at.0));
    }
    assert_eq!(found, inside);
    // One search for all folders, and no look at what it leaves out.
    assert_eq!(count(&google, "&q=after:1768003199 before:1768176001"), 1);
    assert_eq!(count(&google, "&q="), 1);
    assert_eq!(count(&google, "format=metadata"), 3);

    // One end only, and a date before the first second that a search can name.
    let folders = source.list_folders().await.unwrap();
    for (since, before, all) in [
        (window.since, None, 3),
        (None, window.before, 4),
        // The search knows whole seconds only: the exact date decides.
        (Some(datetime!(2026-01-10 0:00:00.001 UTC)), None, 2),
        (Some(datetime!(1960-01-01 0:00 UTC)), None, 5),
        (None, Some(datetime!(1960-01-01 0:00 UTC)), 0),
    ] {
        let query = ListQuery {
            window: Window { since, before },
            attachments: false,
        };
        let mut found = 0;
        for folder in &folders {
            found += list(&*source, folder, query).await.len();
        }
        assert_eq!(found, all, "{since:?} {before:?}");
    }
}

/// `list_refs` shows what the mailbox holds now, and reads no message for it.
#[tokio::test]
async fn gmail_verify_sees_new_mail_when_the_numbers_are_equal() {
    let google = FakeGmail::start(USER).await;
    let old = google.add_message(&["INBOX"], MS, &mail("old"));
    let kept = google.add_message(&["INBOX"], MS, &mail("kept"));
    let source = open(&google).await;
    let inbox = source.list_folders().await.unwrap().remove(0);
    assert_eq!(refs(&*source, &inbox).await, [old.clone(), kept.clone()]);
    google.remove_message(&old);
    let new = google.add_message(&["INBOX"], MS, &mail("new"));
    let inbox = source.list_folders().await.unwrap().remove(0);
    assert_eq!(inbox.count, Some(2));
    assert_eq!(refs(&*source, &inbox).await, [kept, new]);
    assert_eq!(count(&google, "/messages/"), 0);
}

/// Nobody copies a chat, so no count may promise it.
#[tokio::test]
async fn a_chat_is_no_mail_and_no_folder_counts_it() {
    let google = FakeGmail::start(USER).await;
    let chat = google.add_message(&["CHAT", "UNREAD"], MS, b"hello");
    let source = open(&google).await;
    assert_eq!(source.list_folders().await.unwrap(), []);
    let mail = google.add_message(&[], MS, &mail("m"));
    // A conversation that a user has filed is in the folder of its label.
    google.add_message(&["CHAT", "INBOX"], MS, b"Subject: filed\r\n\r\nhello");
    let folders = source.list_folders().await.unwrap();
    assert_eq!(
        folders.iter().map(|f| f.count).sum::<Option<u64>>(),
        Some(2)
    );
    let archive = &folders[1];
    let kinds: BTreeMap<_, _> = metas(&*source, archive)
        .await
        .into_iter()
        .map(|m| (m.at.0, m.kind))
        .collect();
    let expected = [(chat, ItemKind::Other), (mail.clone(), ItemKind::Mail)];
    assert_eq!(kinds, expected.into());
    assert_eq!(refs(&*source, archive).await, [mail]);
}

#[tokio::test]
async fn a_probe_reads_no_message_and_no_list() {
    let (google, _) = v9().await;
    let connectors = connectors_at(google.urls(), fast());
    let at = endpoint(&google.key_file());
    let probe = connectors.probe(Side::From, &at).await.unwrap();
    // Five folders of Google and two labels.
    let expected = Probe {
        folders: 7,
        messages: Some(5),
    };
    assert_eq!(probe, expected);
    assert_eq!(
        google.requests(),
        [
            "POST /token",
            "GET /gmail/v1/users/me/labels",
            "GET /gmail/v1/users/me/profile"
        ]
    );
}

/// A small generator, so that a failure comes back with its number.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % end as u64).unwrap()
    }
}

const NAMES: [&str; 18] = [
    "Work",
    "work",
    "WORK/2024",
    "alpha",
    "A//B",
    "A/B",
    "/A/B/",
    "Archive",
    "archive",
    "Archive/2019",
    "/",
    "//",
    "Zo\u{eb}",
    "INBOX/x",
    "Trash",
    "a/b/c",
    " ",
    "\u{0}",
];

/// The place by the rules of the specification, section 3.2, written without a look at the code.
fn place_of(labels: &[String], names: &BTreeMap<String, String>) -> Vec<String> {
    for system in ["TRASH", "SPAM", "DRAFT", "SENT", "INBOX"] {
        if labels.iter().any(|label| label == system) {
            return vec![system.to_owned()];
        }
    }
    let mut own: Vec<&String> = labels.iter().filter_map(|label| names.get(label)).collect();
    own.sort_by_key(|name| name.as_bytes().to_vec());
    let Some(first) = own.first() else {
        return vec!["Archive".to_owned()];
    };
    let first = first.replace('\0', "\u{fffd}");
    let parts: Vec<String> = first
        .split('/')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    if parts.is_empty() { vec![first] } else { parts }
}

#[tokio::test]
async fn random_mailboxes_have_each_message_in_exactly_one_folder() {
    join_all((1..=60).map(one_random_mailbox)).await;
}

async fn one_random_mailbox(seed: u64) {
    let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let google = FakeGmail::start(USER).await;
    let mut names = BTreeMap::new();
    for (n, name) in NAMES.iter().enumerate() {
        if random.below(3) > 0 {
            let id = format!("Label_{}", (n * 7) % 18);
            google.add_label(&id, name);
            names.insert(id, (*name).to_owned());
        }
    }
    let own: Vec<&String> = names.keys().collect();
    let system = [
        "TRASH",
        "SPAM",
        "DRAFT",
        "SENT",
        "INBOX",
        "CHAT",
        "UNREAD",
        "STARRED",
        "IMPORTANT",
        "CATEGORY_UPDATES",
        "CATEGORY_PERSONAL",
    ];
    for n in 0..random.below(40) {
        let mut labels = BTreeSet::new();
        for _ in 0..random.below(4) {
            labels.insert(system[random.below(system.len())]);
        }
        for _ in 0..random.below(5) {
            if !own.is_empty() {
                labels.insert(own[random.below(own.len())].as_str());
            }
        }
        let labels: Vec<&str> = labels.into_iter().collect();
        let raw = mail(&format!("m{n}"));
        google.add_message(&labels, MS + i64::try_from(random.below(9)).unwrap(), &raw);
    }
    let pages: Vec<usize> = (0..random.below(60)).map(|_| random.below(6)).collect();
    google.page_sizes(&pages);

    let source = open(&google).await;
    let folders = source.list_folders().await.unwrap();
    let paths: BTreeSet<_> = folders.iter().map(|f| f.path.clone()).collect();
    assert_eq!(paths.len(), folders.len(), "seed {seed}");
    let messages = google.messages();
    let is_chat = |labels: &[String]| {
        let folder = ["TRASH", "SPAM", "DRAFT", "SENT", "INBOX"];
        let has = |l: &String| folder.contains(&l.as_str()) || names.contains_key(l);
        labels.iter().any(|l| l == "CHAT") && !labels.iter().any(has)
    };
    let mut listed = BTreeMap::new();
    for folder in &folders {
        let found = metas(&*source, folder).await;
        let of_mail: Vec<_> = found
            .iter()
            .filter(|m| m.kind == ItemKind::Mail)
            .map(|m| m.at.0.clone())
            .collect();
        assert!(!of_mail.is_empty(), "seed {seed}: {:?}", folder.path);
        assert_eq!(folder.count, Some(of_mail.len() as u64), "seed {seed}");
        assert_eq!(refs(&*source, folder).await, of_mail, "seed {seed}");
        for m in found {
            let twice = listed.insert(m.at.0.clone(), (folder.path.clone(), m.kind));
            assert_eq!(twice, None, "seed {seed}");
        }
    }
    let mail_is_there = messages
        .iter()
        .any(|m| !is_chat(&m.labels) && place_of(&m.labels, &names) == ["Archive"]);
    for m in &messages {
        // Chats alone make no folder.
        if is_chat(&m.labels) && !mail_is_there {
            assert_eq!(listed.remove(&m.id), None, "seed {seed}");
            continue;
        }
        let kind = if is_chat(&m.labels) {
            ItemKind::Other
        } else {
            ItemKind::Mail
        };
        let expected = (FolderPath(place_of(&m.labels, &names)), kind);
        assert_eq!(
            listed.remove(&m.id),
            Some(expected),
            "seed {seed}: {:?}",
            m.labels
        );
    }
    assert!(listed.is_empty(), "seed {seed}");
}

/// Something happens to the mailbox at each request of the listing in turn. A message that was
/// there from before to after stands in exactly one folder.
#[tokio::test]
async fn a_change_at_any_moment_loses_no_message_and_doubles_none() {
    let run = |event: usize, moment: usize| async move {
        let google = FakeGmail::start(USER).await;
        for (id, name) in [("Label_1", "One"), ("Label_2", "Two"), ("Label_3", "Three")] {
            google.add_label(id, name);
        }
        let ids = [
            google.add_message(&["Label_1"], MS, &mail("moves")),
            google.add_message(&["INBOX", "Label_2"], MS + 1, &mail("archived")),
            google.add_message(&["Label_1", "Label_2"], MS + 2, &mail("two")),
            google.add_message(&[], MS + 3, &mail("none")),
        ];
        // One message for each page: more moments.
        google.page_sizes(&[1; 40]);
        let source = open(&google).await;
        let [moves, archived, two, none] = ids.clone();
        let deleted = event == 4;
        let act = move |google: &FakeGmail| match event {
            0 => google.relabel(&moves, &["Label_2"]),
            1 => google.relabel(&none, &["Label_3"]),
            2 => google.relabel(&archived, &["Label_2"]),
            3 => google.relabel(&two, &["TRASH", "Label_1", "Label_2"]),
            4 => google.remove_message(&two),
            5 => google.rename_label("Label_1", "Renamed"),
            6 => google.remove_label("Label_1"),
            7 => drop(google.add_message(&["Label_1"], MS + 9, &mail("new"))),
            _ => google.relabel(&moves, &[]),
        };
        google.before("*", moment, act);
        let folders = source.list_folders().await.unwrap();
        let during = google.requests().len() - 1;
        let (mut by_ref, mut by_list) = (Vec::new(), Vec::new());
        for folder in &folders {
            by_ref.extend(refs(&*source, folder).await);
            by_list.extend(metas(&*source, folder).await.into_iter().map(|m| m.at.0));
        }
        let requests = google.requests().len() - 1;
        by_list.sort();
        by_ref.sort();
        let what = format!("event {event} at request {moment}");
        // After the act nothing is left of it, so the list may still name a deleted one.
        let gone: &[String] = if deleted { &ids[2..3] } else { &[] };
        for id in &ids {
            let listed = by_list.iter().filter(|found| *found == id).count();
            let expected = usize::from(!gone.contains(id) || moment >= requests);
            if gone.contains(id) {
                assert!(listed <= 1, "{what}");
            } else {
                assert_eq!(listed, expected, "{what}: {id}");
                assert_eq!(
                    by_ref.iter().filter(|r| *r == id).count(),
                    1,
                    "{what}: {id}"
                );
            }
        }
        // New mail is in no folder or in the right one, never by mistake in `Archive`.
        for id in by_ref.iter().filter(|id| !ids.contains(id)) {
            let archive = folders.iter().find(|f| f.path.name() == "Archive");
            if let Some(archive) = archive {
                assert!(!refs(&*source, archive).await.contains(id), "{what}");
            }
        }
        during
    };
    let requests = run(5, 1_000).await;
    assert!(requests > 12, "{requests}");
    let all = (0..9).flat_map(|event| (0..requests + 6).map(move |moment| (event, moment)));
    let all: Vec<_> = all.collect();
    for some in all.chunks(40) {
        join_all(some.iter().map(|&(event, moment)| run(event, moment))).await;
    }
}

/// One fault at each request of a listing in turn: the result is the same as without.
#[tokio::test]
async fn a_fault_at_any_request_changes_nothing_in_the_listing() {
    let run = |fault: Option<Fault>, moment: usize| async move {
        let (google, _) = v9().await;
        google.add_message(&["INBOX"], MS, &message(None, "s", "no id", &[]));
        let source = open(&google).await;
        if let Some(fault) = fault {
            google.before("*", moment, move |google| google.fault("*", 1, fault));
        }
        let mut found = Vec::new();
        for folder in source.list_folders().await.unwrap() {
            found.push((
                folder.path.clone(),
                folder.count,
                metas(&*source, &folder).await,
            ));
        }
        (found, google.requests().len() - 1)
    };
    let (expected, requests) = run(None, 0).await;
    let faults = [
        Fault::StatusWithRetryAfter(429, "0".into()),
        Fault::StatusWithRetryAfter(503, "0".into()),
        Fault::Status(500),
        Fault::Status(401),
        Fault::DropConnection,
        Fault::ApplyThenDrop,
    ];
    let runs = faults.iter().flat_map(|fault| {
        (0..requests).map(move |moment| async move {
            // The fault comes with the request after the moment.
            let (found, _) = run(Some(fault.clone()), moment).await;
            (found, format!("{fault:?} after request {moment}"))
        })
    });
    for (found, what) in join_all(runs).await {
        assert!(found == expected, "{what}: {found:?}");
    }
}

#[tokio::test]
async fn a_throttle_in_a_long_listing_repeats_only_its_own_request() {
    let google = FakeGmail::start(USER).await;
    for n in 0..1_000 {
        google.add_message(&["INBOX"], MS + n, &mail(&format!("m{n}")));
    }
    let source = open(&google).await;
    let inbox = source.list_folders().await.unwrap().remove(0);
    google.before(GET, 698, |google| {
        // More often than a fault may come: a throttle passes for certain.
        google.fault(GET, 6, Fault::StatusWithRetryAfter(429, "0".into()));
    });
    let found = metas(&*source, &inbox).await;
    let distinct: BTreeSet<_> = found.iter().map(|m| &m.at.0).collect();
    assert_eq!((found.len(), distinct.len()), (1_000, 1_000));
    // Each once, and the one that was throttled six times more.
    assert_eq!(count(&google, "format=metadata"), 1_006);
}

/// An answer that does not fit the question is a lost one, and never believed.
#[tokio::test]
async fn an_answer_that_does_not_fit_is_not_believed() {
    let one = |id: &str| json!({ "messages": [{ "id": id }] });
    let long = "a".repeat(129);
    let transient = ErrorClass::Transient { retry_after: None };
    // The last value: the listing asks again itself.
    let wrong = [
        ("GET /labels", json!({}), true),
        (LIST, json!({ "messages": [{}] }), true),
        (LIST, json!("text"), true),
        (LIST, one(""), false),
        (LIST, one("a/../b"), false),
        (LIST, one("a b"), false),
        (LIST, one(&long), false),
    ];
    let tries = wrong.map(|(question, answer, again)| async move {
        let (google, _) = v9().await;
        let source = open(&google).await;
        google.answer(question, 200, &answer.to_string());
        let folders = source.list_folders().await;
        assert_eq!(folders.is_ok(), again, "{answer}");
        let folders = match folders {
            Ok(folders) => folders,
            Err(error) => {
                check(&error, "gmail:connection-lost", transient);
                source.list_folders().await.unwrap()
            }
        };
        let all = folders.iter().filter_map(|f| f.count).sum::<u64>();
        assert_eq!((folders.len(), all), (5, 5), "{answer}");
    });
    join_all(tries).await;

    let (google, ids) = v9().await;
    let source = open(&google).await;
    let folders = source.list_folders().await.unwrap();
    let marks = ["CATEGORY_UPDATES", "IMPORTANT", "STARRED", "UNREAD"];
    google.relabel(&ids[3], &marks);
    // These two can be used: labels without a type, and a message on two pages, because mail came
    // between them.
    let named = [("INBOX", "INBOX"), ("SENT", "SENT"), ("TRASH", "TRASH")];
    let named = named.into_iter().chain([
        ("CATEGORY_UPDATES", "CATEGORY_UPDATES"),
        ("IMPORTANT", "IMPORTANT"),
        ("STARRED", "STARRED"),
        ("UNREAD", "UNREAD"),
        ("Label_10", "Work"),
        ("Label_12", "alpha"),
    ]);
    let named: Vec<_> = named
        .map(|(id, name)| json!({ "id": id, "name": name }))
        .collect();
    google.answer("GET /labels", 200, &json!({ "labels": named }).to_string());
    let twice: Vec<_> = ids
        .iter()
        .chain(&ids)
        .map(|id| json!({ "id": id }))
        .collect();
    google.answer(LIST, 200, &json!({ "messages": twice }).to_string());
    assert_eq!(source.list_folders().await.unwrap(), folders);

    let folder = stored("INBOX");
    let first = json!({ "id": ids[0], "raw": "SGk" });
    for (answer, read) in [
        (first.clone(), true),
        (json!({ "id": ids[1], "raw": "SGk" }), false),
        (json!({ "raw": "SGk" }), false),
        // An empty message would be written as one.
        (json!({ "id": ids[0], "raw": "" }), false),
        (json!({ "id": ids[0] }), false),
        (json!({ "id": ids[0], "raw": "S" }), false),
    ] {
        google.answer(GET, 200, &answer.to_string());
        let opened = source.open(&folder, &at(&ids[0])).await;
        assert_eq!(opened.is_ok(), read, "{answer}");
        if let Err(error) = opened {
            check(&error, "gmail:connection-lost", transient);
        }
    }

    // A refusal that broke off before it said why: neither the message nor the key is at fault.
    for status in [400, 403, 404] {
        google.answer(GET, status, "");
        let error = source.open(&folder, &at(&ids[0])).await.unwrap_err();
        check(&error, "gmail:connection-lost", transient);
        google.answer("POST /token", status, "");
        let connectors = connectors_at(google.urls(), fast());
        let error = connectors.source(&endpoint(&google.key_file())).await;
        let error = error.err().unwrap();
        check(&error, "gmail:token:unavailable", ErrorClass::Unavailable);
    }
}

/// A token lasts an hour, and is not used in its last minute.
#[tokio::test(start_paused = true)]
async fn a_token_is_renewed_a_minute_before_its_end() {
    // A paused clock jumps over the time limits while a request is on the wire.
    let ticker = tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    });
    let (google, ids) = v9().await;
    let source = open(&google).await;
    for (seconds, tokens) in [(3_500, 1), (45, 2), (3_500, 2)] {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        let opened = source.open(&stored("INBOX"), &at(&ids[0])).await;
        assert!(opened.is_ok(), "{opened:?}");
        assert_eq!(google.scopes().len(), tokens);
    }
    ticker.abort();
}

/// Four lists are open when the token ends. One new token serves them all.
#[tokio::test]
async fn a_token_that_ends_in_the_middle_is_renewed_once() {
    let (google, _) = v9().await;
    let source = open(&google).await;
    google.before(LIST, 2, FakeGmail::forget_tokens);
    let folders = source.list_folders().await.unwrap();
    assert_eq!(folders.len(), 5);
    assert_eq!(google.scopes().len(), 2);
}

/// A message that Google cannot give is named, and the rest is read.
#[tokio::test]
async fn one_bad_message_does_not_hold_back_the_others() {
    let google = FakeGmail::start(USER).await;
    let ids: Vec<_> = (0..4)
        .map(|n| google.add_message(&["INBOX"], MS, &mail(&format!("m{n}"))))
        .collect();
    let source = open(&google).await;
    let inbox = source.list_folders().await.unwrap().remove(0);
    let bad = |id: &str| format!("GET /messages/{id}");
    google.refuse(&bad(&ids[0]), 400, "failedPrecondition");
    google.fault(&bad(&ids[1]), 100, Fault::Status(500));
    // Deleted since the ids were read.
    google.remove_message(&ids[2]);
    let found = list(&*source, &inbox, ListQuery::default()).await;
    let [Ok(first), Ok(second), Ok(ListItem::Message(last))] = &found[..] else {
        panic!("{found:?}");
    };
    let unreadable = |n: usize, class, code: &str| ListItem::Unreadable {
        at: at(&ids[n]),
        error: MailError {
            class,
            code: ErrorCode::new(code),
        },
    };
    let rejected = ErrorClass::Rejected;
    assert_eq!(
        *first,
        unreadable(0, rejected, "gmail:400:failedPrecondition")
    );
    let transient = ErrorClass::Transient { retry_after: None };
    assert_eq!(*second, unreadable(1, transient, "gmail:500:backendError"));
    assert_eq!(last.at.0, ids[3]);
}

/// A server that is away is no bad message: the listing ends with the error, and nothing after it.
#[tokio::test]
async fn a_listing_ends_with_its_error() {
    let google = FakeGmail::start(USER).await;
    for n in 0..3 {
        google.add_message(&["INBOX"], MS, &mail(&format!("m{n}")));
    }
    let source = open(&google).await;
    let inbox = source.list_folders().await.unwrap().remove(0);
    google.before(GET, 0, |google| {
        google.fault("*", 1_000, Fault::Status(500));
    });
    let found = list(&*source, &inbox, ListQuery::default()).await;
    let [Ok(ListItem::Message(_)), Err(error)] = &found[..] else {
        panic!("{found:?}");
    };
    let transient = ErrorClass::Transient { retry_after: None };
    check(error, "gmail:500:backendError", transient);
    // Four times the message, and once whether anything answers.
    assert_eq!(count(&google, "format=metadata"), 1 + 4);
    assert_eq!(count(&google, "/profile"), 1);
    let error = source.list_folders().await.unwrap_err();
    check(&error, "gmail:500:backendError", transient);
}

/// `open` in a new session, as after a restart: the names of the labels are read first, once.
#[tokio::test]
async fn an_open_after_a_restart_knows_the_labels() {
    let (google, ids) = v9().await;
    let source = open(&google).await;
    for _ in 0..2 {
        let opened = source.open(&stored("Label_10"), &at(&ids[1])).await;
        assert_eq!(opened.unwrap().labels, both());
    }
    assert_eq!(count(&google, "/labels"), 1);
    // A label that came later is looked up.
    google.add_label("Label_77", "later");
    google.relabel(&ids[1], &["Label_77"]);
    let opened = source.open(&stored("Label_10"), &at(&ids[1])).await;
    assert_eq!(opened.unwrap().labels, ["later"]);
    google.remove_message(&ids[1]);
    let error = source.open(&stored("Label_10"), &at(&ids[1])).await;
    check(&error.unwrap_err(), "gmail:404:notFound", ErrorClass::Gone);
}

/// The ledger gives the folders, and the ids are read once for all of them.
#[tokio::test]
async fn a_listing_after_a_restart_reads_the_ids_once() {
    let (google, ids) = v9().await;
    let source = open(&google).await;
    for (native, n) in [("INBOX", 0), ("Label_10", 1), ("ARCHIVE", 3)] {
        assert_eq!(refs(&*source, &stored(native)).await, [ids[n].as_str()]);
        assert_eq!(metas(&*source, &stored(native)).await.len(), 1);
    }
    assert_eq!(count(&google, "maxResults=500&labelIds=INBOX"), 1);
}

/// The answers of the fake name the mailbox and a secret word, and so do the key and the labels.
#[tokio::test]
async fn nothing_secret_reaches_a_log_or_an_error() {
    let (log, _guard) = Log::start();
    let google = FakeGmail::start(USER).await;
    google.add_label("Label_5", "Divorce papers");
    let id = google.add_message(
        &["Label_5"],
        MS,
        &message(Some("<m@x.example>"), "topic", "t", &[]),
    );
    let key = google.key_file();
    let connectors = connectors_at(google.urls(), fast());
    let mut said = Vec::new();
    let mut note = |error: &MailError| said.push(format!("{error:?} {error}"));
    let at_google = endpoint(&key);
    said_of(&at_google);
    for (status, answer) in [(400, "invalid_grant"), (400, "hunter2"), (500, "hunter2")] {
        google.refuse("POST /token", status, answer);
        note(&connectors.source(&at_google).await.err().unwrap());
    }
    let mut broken = key.clone();
    broken["private_key"] = json!(key["private_key"].as_str().unwrap().replace("\nM", "\nX"));
    note(&connectors.source(&endpoint(&broken)).await.err().unwrap());
    let text = key.to_string();
    let cut = endpoint_with(text[..text.len() - 1].to_owned());
    note(&connectors.source(&cut).await.err().unwrap());

    let source = connectors.source(&at_google).await.unwrap();
    let folders = source.list_folders().await.unwrap();
    metas(&*source, &folders[0]).await;
    for (status, reason) in [
        (400, "hunter2"),
        (403, "user@old.example.com"),
        (404, "notFound"),
    ] {
        google.refuse(GET, status, reason);
        note(&source.open(&folders[0], &at(&id)).await.unwrap_err());
    }
    google.fault(GET, 2, Fault::Status(401));
    note(&source.open(&folders[0], &at(&id)).await.unwrap_err());
    google.remove_label("Label_5");
    let items = list(
        &*connectors.source(&at_google).await.unwrap(),
        &folders[0],
        ListQuery::default(),
    )
    .await;
    note(items[0].as_ref().unwrap_err());

    let (logged, said) = (log.text(), said.join(" "));
    assert!(logged.contains("gmail:401:authError"), "{logged}");
    assert!(logged.contains("gmail:token:invalid_grant"), "{logged}");
    let inside: Vec<&str> = key["private_key"].as_str().unwrap().lines().collect();
    for secret in [
        inside[1],
        inside[9],
        "ya29",
        "Bearer",
        "eyJ",
        "assertion",
        "hunter2",
        USER,
        "Divorce",
        "topic",
        "iam.gserviceaccount.com",
        "Label_5",
        "key-1",
    ] {
        assert!(!logged.contains(secret), "{secret} in {logged}");
        assert!(!said.contains(secret), "{secret} in {said}");
    }
}

fn said_of(at: &Endpoint) {
    let shown = format!("{at:?}");
    assert!(
        !shown.contains("PRIVATE") && !shown.contains("gserviceaccount"),
        "{shown}"
    );
}
