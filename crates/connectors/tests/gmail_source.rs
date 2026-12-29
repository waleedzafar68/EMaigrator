//! A Gmail mailbox read through the shipped factory, against the fake Google.
#![allow(clippy::unwrap_used, clippy::panic)]

mod log;

use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    future::pending,
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::{Router, body::Body, serve::ListenerExt as _};
use base64::{Engine as _, engine::general_purpose::URL_SAFE};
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
use futures_util::{StreamExt as _, future::join_all, stream};
use log::Log;
use serde_json::{Value, json};
use time::macros::datetime;
use tokio::{
    net::TcpListener,
    task::spawn_blocking,
    time::{Instant, sleep},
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

/// For a test with a paused clock, which jumps over the time limits while a request is on the wire.
/// It moves at most `ms` at a time: 1 for a test that measures seconds, 10 for one of many minutes.
fn tick(ms: u64) {
    tokio::spawn(async move {
        loop {
            for _ in 0..1000 / ms {
                sleep(Duration::from_millis(ms)).await;
            }
            // It stands still while this runs, so a minute takes at least 60 ms of real time.
            let held = spawn_blocking(|| std::thread::sleep(Duration::from_millis(1)));
            held.await.unwrap();
        }
    });
}

/// The last wait that a listing wrote into the log, in seconds.
#[derive(Clone, Default)]
struct Waits(Arc<AtomicU64>);

impl io::Write for Waits {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        let text = str::from_utf8(line).unwrap();
        if let Some((_, wait)) = text.split_once("a listing waits") {
            let (_, seconds) = wait.trim_end().split_once("seconds=").unwrap();
            self.0.store(seconds.parse().unwrap(), Ordering::Relaxed);
        }
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// As `tick(10)`, but the clock jumps to the end of each wait of a listing: 15 minutes in small steps
/// keep a computer busy for many seconds. Only where the requests come one after another: the jump
/// would end one that is on the wire. Catches the log for as long as the guard lives.
fn skip_waits() -> tracing::subscriber::DefaultGuard {
    let waits = Waits::default();
    let writer = waits.clone();
    let log = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(move || writer.clone());
    tokio::spawn(async move {
        loop {
            sleep(Duration::from_millis(10)).await;
            sleep(Duration::from_secs(waits.0.swap(0, Ordering::Relaxed))).await;
        }
    });
    tracing::subscriber::set_default(log.finish())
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

/// A mailbox with `n` messages in the inbox, and a source that has placed them already.
async fn inbox_of(n: i64) -> (FakeGmail, Vec<String>, Box<dyn MailSource>, Folder) {
    let google = FakeGmail::start(USER).await;
    let ids = (0..n)
        .map(|n| google.add_message(&["INBOX"], MS + n, &mail(&format!("m{n}"))))
        .collect();
    let source = open(&google).await;
    let inbox = source.list_folders().await.unwrap().remove(0);
    (google, ids, source, inbox)
}

fn minutes(minutes: std::ops::Range<u64>) -> std::ops::Range<Duration> {
    Duration::from_mins(minutes.start)..Duration::from_mins(minutes.end)
}

/// The same person at an IMAP server, with the password `pw`.
async fn open_imap(google: &FakeGmail, imap: &FakeImap) -> Box<dyn MailSource> {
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
    connectors.source(&at).await.unwrap()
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

/// Google gives the headers in one form and the whole message in another, and IMAP has its own. A
/// second look in another form must not make a second copy.
#[tokio::test]
async fn both_forms_of_a_message_give_the_same_key() {
    let (google, imap) = (FakeGmail::start(USER).await, FakeImap::start('/').await);
    imap.add_user(USER, "pw");
    let ids = [
        "<a\r\n b@x.example>",
        "<a\r\n\tb@x.example>",
        "<a\tb@x.example>",
        "<a@\r\n x.example>",
        "\r\n <a@x.example>",
        "<a@x.example>\r\n ",
        "a\r\n b",
        "<A@X.example>",
        "<a\0b@x.example>",
    ];
    for (n, id) in (0..).zip(ids) {
        let raw = format!("Message-ID: {id}\r\nSubject: s\r\n\r\ntext");
        google.add_message(&["INBOX"], MS + n, raw.as_bytes());
        let date = "02-Jan-2026 03:04:05 +0000";
        imap.append(USER, "INBOX", "", date, raw.as_bytes());
    }
    let mut keys = Vec::new();
    for (source, attachments) in [
        (open(&google).await, false),
        (open(&google).await, true),
        (open_imap(&google, &imap).await, false),
    ] {
        let folders = source.list_folders().await.unwrap();
        let inbox = folders.iter().find(|f| f.role == FolderRole::Inbox);
        let query = ListQuery {
            attachments,
            ..ListQuery::default()
        };
        let found = list(&*source, inbox.unwrap(), query).await;
        let found = found.into_iter().map(meta);
        let key = |m: MessageMeta| (m.identity, m.message_id);
        keys.push(found.map(key).collect::<Vec<_>>());
    }
    assert_eq!(count(&google, "format=raw"), ids.len());
    assert_eq!((keys[0].len(), &keys[0]), (ids.len(), &keys[1]));
    assert_eq!(keys[0], keys[2]);
    assert_eq!(keys[0][0].0.as_str(), "mid:a b@x.example");
    // U+0000 goes, and no blank takes its place.
    assert_eq!(keys[0][8].0.as_str(), "mid:ab@x.example");
}

/// Google can leave out the date and the size.
#[tokio::test]
async fn a_message_without_a_date_or_size_of_google_has_its_own() {
    let (google, ids, source, inbox) = inbox_of(1).await;
    let date = "Thu, 1 Jan 2026 10:00:00 +0200";
    let raw = format!("Message-ID: <m@x.example>\r\nDate: {date}\r\n\r\ntext");
    let headers = json!([
        { "name": "Message-ID", "value": "<m@x.example>" },
        { "name": "Date", "value": date },
    ]);
    let encoded = URL_SAFE.encode(&raw);
    let own = Some(raw.len() as u64);
    for (attachments, answer, size) in [
        (
            false,
            json!({ "id": ids[0], "payload": { "headers": headers } }),
            None,
        ),
        (true, json!({ "id": ids[0], "raw": encoded }), own),
        // Its own number wins.
        (
            true,
            json!({ "id": ids[0], "raw": encoded, "sizeEstimate": 7 }),
            Some(7),
        ),
    ] {
        google.answer(GET, 200, &answer.to_string());
        let query = ListQuery {
            attachments,
            ..ListQuery::default()
        };
        let found = meta(list(&*source, &inbox, query).await.remove(0));
        assert_eq!(found.received_at, Some(datetime!(2026-01-01 8:00 UTC)));
        assert_eq!(found.size, size, "{answer}");
    }
}

/// The copy of a draft stays a draft (V-7).
#[tokio::test]
async fn a_draft_is_marked_as_one() {
    let google = FakeGmail::start(USER).await;
    let id = google.add_message(&["DRAFT"], MS, &mail("m"));
    let source = open(&google).await;
    let drafts = source.list_folders().await.unwrap().remove(0);
    assert_eq!(drafts.role, FolderRole::Drafts);
    let flags = Flags {
        seen: true,
        draft: true,
        ..Flags::default()
    };
    assert_eq!(metas(&*source, &drafts).await[0].flags, flags);
    assert_eq!(source.open(&drafts, &at(&id)).await.unwrap().flags, flags);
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
        // Folded inside the id, and a tab in it.
        bare("Message-ID: <a\r\n b@x.example>\r\n\r\ntext"),
        bare("Message-ID: <c\r\n\td@x.example>\r\n\r\ntext"),
        bare("Message-ID: <e\tf@x.example>\r\n\r\ntext"),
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
    let imap = open_imap(&google, &imap).await;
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
    for key in [
        "mid:a b@x.example",
        "mid:c d@x.example",
        "mid:e f@x.example",
    ] {
        assert!(distinct.contains(&key.to_owned()), "{key}: {distinct:?}");
    }
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one row for each answer")]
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
        (
            401,
            "disabled_client",
            "gmail:token:disabled_client",
            ErrorClass::Fatal,
        ),
        (
            401,
            "deleted_client",
            "gmail:token:deleted_client",
            ErrorClass::Fatal,
        ),
        (
            400,
            "admin_policy_enforced",
            "gmail:token:admin_policy_enforced",
            ErrorClass::Fatal,
        ),
        (
            403,
            "org_internal",
            "gmail:token:org_internal",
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
            408,
            "timeout",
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
        Call::History,
        Call::CreateLabel,
        Call::List,
        Call::Metadata,
        Call::Raw,
        Call::Import,
    ];
    assert_eq!(calls.map(cost), [1, 1, 2, 5, 5, 20, 60, 25]);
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
    tick(1);
    let google = FakeGmail::start(USER).await;
    for n in 0..60 {
        google.add_label(&format!("Label_{n}"), &format!("L{n}"));
    }
    for n in 0..40 {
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
    assert_eq!(metas(&*source, &folders[0]).await.len(), 40);
    // And 40 * 20 + 20 * 60. The first 100 are free, so 2,236 at 98.33 in a second.
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(22_700), "{took:?}");
    // The clock also runs while a request is on the wire, so the end is not exact.
    assert!(took < Duration::from_secs(32), "{took:?}");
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
        google.refuse(LIST, 400, "invalidArgument");
    });
    let error = source.list_folders().await.unwrap_err();
    check(&error, "gmail:400:invalidArgument", ErrorClass::Rejected);
}

/// Whether the label still exists is asked with patience too.
#[tokio::test(start_paused = true)]
async fn a_fault_after_the_refused_list_of_a_deleted_label_ends_nothing() {
    tick(10);
    let (google, _) = v9().await;
    let source = open(&google).await;
    google.before(LIST, 0, |google| {
        google.remove_label("Label_10");
        google.fault("GET /labels", 1, Fault::DropConnection);
    });
    source.list_folders().await.unwrap();
    assert_eq!(count(&google, "/labels"), 3);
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
        key[name] = json!("https://other.example/token");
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
            throttled(None),
        ),
        (
            Trouble::Refuse(403, "dailyLimitExceeded"),
            "gmail:403:dailyLimitExceeded",
            throttled(None),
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
        // Gmail is switched off for the person: no other message will do better.
        (
            Trouble::Refuse(400, "failedPrecondition"),
            "gmail:400:failedPrecondition",
            Fatal,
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

/// The pacer knows a throttle that comes as a 403, so the next request waits too, also the one of
/// another source of the same mailbox.
#[tokio::test(start_paused = true)]
async fn a_throttle_with_status_403_holds_the_mailbox_back() {
    tick(10);
    let expected = Duration::from_secs(10)..Duration::from_mins(1);
    // The second one is a daily limit.
    for reason in ["rateLimitExceeded", "quotaExceeded"] {
        let google = FakeGmail::start(USER).await;
        let id = at(&google.add_message(&["INBOX"], MS, &mail("m")));
        let connectors = connectors_at(google.urls(), fast());
        let endpoint = endpoint(&google.key_file());
        let source = connectors.source(&endpoint).await.unwrap();
        let other = connectors.source(&endpoint).await.unwrap();
        google.refuse(GET, 403, reason);
        let folder = stored("INBOX");
        let error = source.open(&folder, &id).await.unwrap_err();
        let throttled = ErrorClass::Throttled { retry_after: None };
        check(&error, &format!("gmail:403:{reason}"), throttled);
        let start = Instant::now();
        other.open(&folder, &id).await.unwrap();
        let took = start.elapsed();
        assert!(expected.contains(&took), "{reason}: {took:?}");
    }
}

/// `Http` tells the pacer of a 429, and nobody tells it a second time: one throttle halves the pace
/// once.
#[tokio::test(start_paused = true)]
async fn a_throttle_halves_the_pace_once() {
    tick(1);
    let google = FakeGmail::start(USER).await;
    let id = at(&google.add_message(&["INBOX"], MS, &mail("m")));
    let connectors = connectors_at(google.urls(), LimitSettings::default());
    let source = connectors.source(&endpoint(&google.key_file())).await;
    let (source, folder) = (source.unwrap(), stored("INBOX"));
    google.fault(GET, 1, Fault::StatusWithRetryAfter(429, "0".into()));
    source.open(&folder, &id).await.unwrap_err();
    let start = Instant::now();
    for _ in 0..10 {
        source.open(&folder, &id).await.unwrap();
    }
    // 560 units at half of 98 in a second, or a little more after each answer.
    let took = start.elapsed();
    let expected = Duration::from_secs(8)..Duration::from_secs(14);
    assert!(expected.contains(&took), "{took:?}");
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

/// Google may name the end as an empty text, and a token can hold any letter.
#[tokio::test]
async fn a_page_token_is_sent_as_it_came() {
    let google = FakeGmail::start(USER).await;
    let ids: Vec<_> = (0..2)
        .map(|n| google.add_message(&["INBOX"], MS + n, &mail(&format!("m{n}"))))
        .collect();
    let source = open(&google).await;
    let page = |id: &str, next: &str| json!({ "messages": [{ "id": id }], "nextPageToken": next });
    google.answer(LIST, 200, &page(&ids[0], "a%26b&c=+/").to_string());
    google.answer(LIST, 200, &page(&ids[1], "").to_string());
    let folders = source.list_folders().await.unwrap();
    assert_eq!(folders[0].count, Some(2));
    // The fake shows each address decoded once.
    let requests = google.requests();
    let next = requests.iter().filter_map(|r| r.split_once("&pageToken="));
    assert_eq!(next.map(|(_, t)| t).collect::<Vec<_>>(), ["a%26b&c=+/"]);
}

/// Ten million messages are the most. A list of empty pages must end too.
#[tokio::test]
async fn a_list_without_an_end_is_a_lost_answer() {
    let google = FakeGmail::start(USER).await;
    google.add_message(&["INBOX"], MS, &mail("m"));
    let source = open(&google).await;
    google.page_sizes(&vec![0; 30_000]);
    let error = source.list_folders().await.unwrap_err();
    let transient = ErrorClass::Transient { retry_after: None };
    check(&error, "gmail:connection-lost", transient);
    assert_eq!(count(&google, "maxResults"), 20_000);
}

/// A server that never ends its list must not hold the run for ever. The log says which rule it
/// was, and shows nothing of the answer.
#[tokio::test]
async fn a_page_that_points_to_itself_ends_the_listing_with_an_error() {
    let (log, _guard) = Log::start();
    let google = FakeGmail::start(USER).await;
    google.add_message(&["INBOX"], MS, &mail("m"));
    let source = open(&google).await;
    google.repeat_pages();
    let error = source.list_folders().await.unwrap_err();
    let transient = ErrorClass::Transient { retry_after: None };
    check(&error, "gmail:connection-lost", transient);
    assert_eq!(count(&google, "maxResults"), 2);
    google.answer(LIST, 200, r#"{"messages":[{"id":"no id"}]}"#);
    source.list_folders().await.unwrap_err();
    let log = log.text();
    let line = |what: &str| format!("a list of ids is not usable what=\"{what}\"");
    assert!(
        log.contains(&line("a page token that came before")),
        "{log}"
    );
    assert!(log.contains(&line("the form of an id")), "{log}");
    assert!(
        !log.contains("no id") && !log.contains(&i64::MAX.to_string()),
        "{log}"
    );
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
    // Such a second has no form in a search.
    assert_eq!(count(&google, "after:-") + count(&google, "before:-"), 0);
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
    let (log, _guard) = Log::start();
    let google = FakeGmail::start(USER).await;
    let chat = google.add_message(&["CHAT", "UNREAD"], MS, b"hello");
    let source = open(&google).await;
    assert_eq!(source.list_folders().await.unwrap(), []);
    let line = "chat items are not mail and are left out chats=1";
    assert!(log.text().contains(line), "{}", log.text());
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
            0 => google.set_labels(&moves, &["Label_2"]),
            1 => google.set_labels(&none, &["Label_3"]),
            2 => google.set_labels(&archived, &["Label_2"]),
            3 => google.set_labels(&two, &["TRASH", "Label_1", "Label_2"]),
            4 => google.remove_message(&two),
            5 => google.rename_label("Label_1", "Renamed"),
            6 => google.remove_label("Label_1"),
            7 => drop(google.add_message(&["Label_1"], MS + 9, &mail("new"))),
            // The list of labels has been read already, or it comes with this one.
            8 => {
                google.add_label("Label_4", "Four");
                google.set_labels(&moves, &["Label_4"]);
            }
            _ => google.set_labels(&moves, &[]),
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
    let all = (0..10).flat_map(|event| (0..requests + 6).map(move |moment| (event, moment)));
    let all: Vec<_> = all.collect();
    for some in all.chunks(40) {
        join_all(some.iter().map(|&(event, moment)| run(event, moment))).await;
    }
}

/// One fault at each request of a listing in turn: the result is the same as without.
#[tokio::test(start_paused = true)]
async fn a_fault_at_any_request_changes_nothing_in_the_listing() {
    tick(10);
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
#[tokio::test(start_paused = true)]
async fn an_answer_that_does_not_fit_is_not_believed() {
    tick(10);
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
    google.set_labels(&ids[3], &marks);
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
    tick(1);
    let (google, ids) = v9().await;
    let source = open(&google).await;
    for (seconds, tokens) in [(3_500, 1), (45, 2), (3_500, 2)] {
        tokio::time::advance(Duration::from_secs(seconds)).await;
        let opened = source.open(&stored("INBOX"), &at(&ids[0])).await;
        assert!(opened.is_ok(), "{opened:?}");
        assert_eq!(google.scopes().len(), tokens);
    }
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
#[tokio::test(start_paused = true)]
async fn one_bad_message_does_not_hold_back_the_others() {
    let _guard = skip_waits();
    let google = FakeGmail::start(USER).await;
    let ids: Vec<_> = (0..4)
        .map(|n| google.add_message(&["INBOX"], MS, &mail(&format!("m{n}"))))
        .collect();
    let source = open(&google).await;
    let inbox = source.list_folders().await.unwrap().remove(0);
    let bad = |id: &str| format!("GET /messages/{id}");
    for _ in 0..10 {
        google.refuse(&bad(&ids[0]), 400, "invalidArgument");
    }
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
    assert_eq!(*first, unreadable(0, rejected, "gmail:400:invalidArgument"));
    let transient = ErrorClass::Transient { retry_after: None };
    assert_eq!(*second, unreadable(1, transient, "gmail:500:backendError"));
    assert_eq!(last.at.0, ids[3]);
}

/// A server that is away for minutes costs no second look at what was read.
#[tokio::test(start_paused = true)]
async fn a_listing_outlives_a_break_of_minutes() {
    let _guard = skip_waits();
    let (google, ids, source, inbox) = inbox_of(3).await;
    let (lists, start) = (count(&google, "maxResults"), Instant::now());
    // Each time the message fails 7 times, and from the fourth time on the profile too: 10 minutes.
    // Both breaks together are longer than one may be, but there was a good answer between them.
    // The fault begins with the request after the act.
    for after in [0, 8] {
        google.before(GET, after, |google| {
            google.fault("*", 11, Fault::DropConnection);
        });
    }
    let found: Vec<_> = metas(&*source, &inbox).await;
    assert_eq!(found.into_iter().map(|m| m.at.0).collect::<Vec<_>>(), ids);
    let took = start.elapsed();
    assert!(minutes(20..23).contains(&took), "{took:?}");
    assert_eq!(count(&google, "format=metadata"), 3 + 2 * 7);
    assert_eq!(count(&google, "maxResults"), lists);

    // A throttle is a sign of life too: 8 minutes before it, and 10 after it.
    let (seen, start) = (count(&google, "format=metadata"), Instant::now());
    google.fault("*", 9, Fault::DropConnection);
    google.fault("*", 1, Fault::StatusWithRetryAfter(429, "0".into()));
    google.fault("*", 10, Fault::DropConnection);
    assert_eq!(metas(&*source, &inbox).await.len(), 3);
    assert!(minutes(18..21).contains(&start.elapsed()));
    assert_eq!(count(&google, "format=metadata"), seen + 3 + 6 + 1 + 5);

    // The lists of ids too.
    google.fault("*", 11, Fault::Status(503));
    assert_eq!(source.list_folders().await.unwrap(), [inbox]);
}

/// A sign-in that fails for a while is a break like any other, and one that is refused is not.
#[tokio::test(start_paused = true)]
async fn a_listing_outlives_a_sign_in_server_that_is_away() {
    let _guard = skip_waits();
    let (google, _, source, inbox) = inbox_of(3).await;
    google.before(GET, 1, |google| {
        google.forget_tokens();
        google.fault("POST /token", 5, Fault::Status(503));
    });
    assert_eq!(metas(&*source, &inbox).await.len(), 3);
    assert_eq!(count(&google, "POST /token"), 1 + 6);

    google.forget_tokens();
    google.fault("POST /token", 1_000, Fault::Status(503));
    let start = Instant::now();
    let found = list(&*source, &inbox, ListQuery::default()).await;
    let [Err(error)] = &found[..] else {
        panic!("{found:?}");
    };
    check(error, "gmail:token:unavailable", ErrorClass::Unavailable);
    assert!(minutes(15..18).contains(&start.elapsed()));
    // It needs the same sign-in, so its answer would say nothing more.
    assert_eq!(count(&google, "/profile"), 0);

    // The right is withdrawn in the middle: nothing after it is a bad message.
    let (google, _, source, inbox) = inbox_of(3).await;
    google.before(GET, 0, |google| google.refuse(GET, 403, "forbidden"));
    let found = list(&*source, &inbox, ListQuery::default()).await;
    let [Ok(ListItem::Message(_)), Err(error)] = &found[..] else {
        panic!("{found:?}");
    };
    check(error, "gmail:403:forbidden", ErrorClass::Fatal);
}

/// A server that is away is no bad message: the listing ends with the error, and nothing after it.
/// The class says that the wait is over, so the runner does not wait as long three times more.
#[tokio::test(start_paused = true)]
async fn a_listing_ends_with_its_error() {
    let _guard = skip_waits();
    let (google, _, source, inbox) = inbox_of(3).await;
    google.before(GET, 0, |google| {
        google.fault("*", 1_000, Fault::Status(500));
    });
    let start = Instant::now();
    let found = list(&*source, &inbox, ListQuery::default()).await;
    let [Ok(ListItem::Message(_)), Err(error)] = &found[..] else {
        panic!("{found:?}");
    };
    check(error, "gmail:500:backendError", ErrorClass::Unavailable);
    let took = start.elapsed();
    assert!(minutes(15..18).contains(&took), "{took:?}");
    // After 0 s, 5 s, 35 s, 155 s, and then every two minutes.
    assert_eq!(count(&google, "format=metadata"), 1 + 11);
}

/// How long one call of `list_folders` lasts when nobody is there.
#[tokio::test(start_paused = true)]
async fn a_list_of_folders_ends_once_when_google_is_away() {
    let _guard = skip_waits();
    let silent = Fault::Delay(Duration::from_hours(100));
    for (fault, code, lasts) in [
        (Fault::Status(500), "gmail:500:backendError", 16..17),
        (Fault::DropConnection, "gmail:connection-lost", 16..17),
        (silent, "gmail:timeout", 18..20),
    ] {
        let google = FakeGmail::start(USER).await;
        let source = open(&google).await;
        google.fault("*", 1_000, fault);
        let start = Instant::now();
        let error = source.list_folders().await.unwrap_err();
        let took = start.elapsed();
        check(&error, code, ErrorClass::Unavailable);
        assert!(minutes(lasts).contains(&took), "{code}: {took:?}");
    }
}

/// 0 s, 5 s, 30 s, 2 min: a short break costs a short wait.
#[tokio::test(start_paused = true)]
async fn the_first_waits_of_a_listing_are_short() {
    let _guard = skip_waits();
    let (google, _, source, inbox) = inbox_of(1).await;
    for (faults, seconds) in [(1, 5), (2, 5 + 30), (3, 5 + 30 + 120)] {
        google.fault(GET, faults, Fault::Status(500));
        let start = Instant::now();
        assert_eq!(metas(&*source, &inbox).await.len(), 1);
        let (took, least) = (start.elapsed(), Duration::from_secs(seconds));
        let range = least..least + Duration::from_secs(4);
        assert!(range.contains(&took), "{faults}: {took:?}");
    }
}

/// `r` for a message that was read, `u` for one that is named as unreadable, `e` for an error.
async fn pattern(source: &dyn MailSource, folder: &Folder) -> String {
    let found = list(source, folder, ListQuery::default()).await;
    let letter = |item: &Result<ListItem, MailError>| match item {
        Ok(ListItem::Message(_)) => 'r',
        Ok(ListItem::Unreadable { .. }) => 'u',
        Err(_) => 'e',
    };
    found.iter().map(letter).collect()
}

fn one(id: &str) -> String {
    format!("GET /messages/{id}")
}

/// However many messages Google cannot give, the others are read, as long as it gives one of them.
#[tokio::test(start_paused = true)]
async fn messages_that_always_fail_never_hold_back_the_others() {
    let _guard = skip_waits();
    for (messages, bad, expected) in [
        // The last one that was read decides.
        (10, 1..6, "ruuuuurrrr"),
        (13, 1..12, "ruuuuuuuuuuur"),
        // None was read before: the others of the folder.
        (7, 0..5, "uuuuurr"),
        // There is no other message, so the profile alone decides.
        (5, 0..5, "uuuuu"),
        (4, 0..4, "uuuu"),
    ] {
        let (google, ids, source, inbox) = inbox_of(messages).await;
        for id in &ids[bad.clone()] {
            google.fault(&one(id), 1_000, Fault::Status(500));
        }
        assert_eq!(pattern(&*source, &inbox).await, expected, "{bad:?}");
    }
}

/// The folders as (path, pattern), in the order in which the runner lists them.
async fn patterns(source: &dyn MailSource) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for folder in source.list_folders().await.unwrap() {
        found.push((folder.path.to_string(), pattern(source, &folder).await));
    }
    found
}

/// Puts messages under a label, and gives their ids.
fn put(google: &FakeGmail, label: &str, messages: usize) -> Vec<String> {
    let new = |n| google.add_message(&[label], MS, &mail(&format!("{label}{n}")));
    (0..messages).map(new).collect()
}

fn always_fail<'a>(google: &FakeGmail, ids: impl IntoIterator<Item = &'a String>) {
    for id in ids {
        google.fault(&one(id), 1_000, Fault::Status(500));
    }
}

/// The last message of the folder is broken too, but Google has just given the inbox.
#[tokio::test(start_paused = true)]
async fn a_message_of_another_folder_shows_that_google_is_there() {
    let _guard = skip_waits();
    let google = FakeGmail::start(USER).await;
    google.add_label("Label_1", "Old");
    google.add_label("Label_2", "Work");
    let inbox = put(&google, "INBOX", 3);
    let sent = put(&google, "SENT", 10);
    let old = put(&google, "Label_1", 6);
    put(&google, "Label_2", 2);
    always_fail(&google, sent[..5].iter().chain(&sent[9..]).chain(&old));
    let source = open(&google).await;
    let expected = [
        ("INBOX", "rrr"),
        ("SENT", "uuuuurrrru"),
        ("Old", "uuuuuu"),
        ("Work", "rr"),
    ];
    let expected = expected.map(|(path, pattern)| (path.to_owned(), pattern.to_owned()));
    assert_eq!(patterns(&*source).await, expected);
    // Only the last one that was read is asked again: here of the inbox, and then of `SENT`. That
    // one at the end of `SENT`, after five of `Old`, and at the end of `Old`.
    assert_eq!(count(&google, &inbox[2]), 2);
    assert_eq!(count(&google, &sent[8]), 1 + 3);
}

/// Nothing was read before, and the message that is asked first can be a bad one too.
#[tokio::test(start_paused = true)]
async fn bad_messages_at_the_beginning_stop_nothing() {
    let _guard = skip_waits();
    for (bad, good, last) in [(5, 40, 1), (20, 10, 0), (6, 0, 0), (20, 0, 0)] {
        let google = FakeGmail::start(USER).await;
        let sent = put(&google, "SENT", bad + good + last);
        // When the whole folder is bad, a message of another one shows that Google is there.
        let inbox = put(&google, "INBOX", 12);
        always_fail(&google, sent[..bad].iter().chain(&sent[bad + good..]));
        always_fail(&google, &inbox[11..]);
        let source = open(&google).await;
        let expected = ["u".repeat(bad), "r".repeat(good), "u".repeat(last)].concat();
        let shown = pattern(&*source, &stored("SENT")).await;
        assert_eq!(shown, expected, "{bad} {good} {last}");
    }
}

/// The first message of every label is bad, and good ones stand behind it.
#[tokio::test(start_paused = true)]
async fn good_messages_behind_the_first_of_each_label_are_found() {
    let _guard = skip_waits();
    let google = FakeGmail::start(USER).await;
    let mut bad = put(&google, "INBOX", 1);
    for n in 0..20 {
        let label = format!("Label_{n}");
        google.add_label(&label, &format!("Work {n}"));
        let ids = put(&google, &label, 5);
        // Whatever Google calls the first.
        bad.extend([ids[0].clone(), ids[4].clone()]);
    }
    always_fail(&google, &bad);
    let source = open(&google).await;
    assert_eq!(pattern(&*source, &stored("INBOX")).await, "u");
}

/// The middle one of the label and those at both of its ends are bad.
#[tokio::test(start_paused = true)]
async fn good_messages_between_bad_ones_of_another_label_are_found() {
    let _guard = skip_waits();
    let google = FakeGmail::start(USER).await;
    let mut bad = put(&google, "INBOX", 1);
    google.add_label("Label_1", "Work");
    let work = put(&google, "Label_1", 40);
    bad.extend(work[..12].iter().chain(&work[16..]).cloned());
    always_fail(&google, &bad);
    let source = open(&google).await;
    assert_eq!(pattern(&*source, &stored("INBOX")).await, "u");
}

/// Only whole messages are away, and all the other messages of the mailbox are outside the dates.
#[tokio::test(start_paused = true)]
async fn a_message_outside_the_dates_can_be_asked_too() {
    let _guard = skip_waits();
    for is_newer in [true, false] {
        let google = FakeGmail::start(USER).await;
        for n in 0..36 {
            let is_wanted = n < 6;
            let day = if is_wanted == is_newer { 0 } else { 5 };
            let at = MS + day * 86_400_000 + n;
            google.add_message(&["INBOX"], at, &mail(&format!("m{n}")));
        }
        let between = datetime!(2026-01-04 0:00 UTC);
        let (since, before) = if is_newer {
            (None, Some(between))
        } else {
            (Some(between), None)
        };
        let query = ListQuery {
            window: Window { since, before },
            attachments: true,
        };
        let source = open(&google).await;
        let inbox = source.list_folders().await.unwrap().remove(0);
        google.fault("GET /messages/*?format=raw", 1_000_000, Fault::Status(500));
        let found = list(&*source, &inbox, query).await;
        let [Err(error)] = &found[..] else {
            panic!("{is_newer}: {found:?}");
        };
        check(error, "gmail:500:backendError", ErrorClass::Unavailable);
    }
}

/// The next messages wait for seconds only after five proven bad ones. A short break ends no
/// listing for that, and a long one blames nobody.
#[tokio::test(start_paused = true)]
async fn a_break_of_a_minute_after_five_bad_messages_ends_nothing() {
    tick(50);
    let run = |seconds: u64, expected: String| async move {
        let (google, ids, source, inbox) = inbox_of(40).await;
        always_fail(&google, &ids[..5]);
        let mut items = source.list_messages(&inbox, ListQuery::default());
        for _ in 0..10 {
            items.next().await.unwrap().unwrap();
        }
        google.fault(GET, 1_000_000, Fault::Status(500));
        let healed = google.clone();
        tokio::spawn(async move {
            sleep(Duration::from_secs(seconds)).await;
            healed.heal();
        });
        let start = Instant::now();
        let rest: Vec<_> = items.collect().await;
        assert!(start.elapsed() < Duration::from_mins(6), "{seconds}");
        let sign = |item: &Result<_, MailError>| match item {
            Ok(ListItem::Message(_)) => 'r',
            Ok(ListItem::Unreadable { .. }) => 'u',
            Err(error) => {
                check(error, "gmail:500:backendError", ErrorClass::Unavailable);
                'e'
            }
        };
        let rest: String = rest.iter().map(sign).collect();
        assert_eq!(rest, expected, "{seconds}");
    };
    let short = [10, 30, 60, 120].map(|seconds| run(seconds, "r".repeat(30)));
    join_all(short.into_iter().chain([run(3_600, "e".into())])).await;
}

/// Whole messages are away, and the headers are not. A message that needs only its headers is no
/// proof that Google gives whole ones.
#[tokio::test(start_paused = true)]
async fn only_the_request_that_failed_shows_that_google_is_there() {
    let _guard = skip_waits();
    let google = FakeGmail::start(USER).await;
    put(&google, "INBOX", 20);
    for n in 0..3 {
        let raw = message(None, &format!("s{n}"), "text", &[]);
        google.add_message(&["SENT"], MS + n, &raw);
    }
    let source = open(&google).await;
    google.fault("GET /messages/*?format=raw", 1_000_000, Fault::Status(500));
    let expected = [("INBOX", "r".repeat(20)), ("SENT", "e".into())];
    let expected = expected.map(|(path, pattern)| (path.to_owned(), pattern));
    assert_eq!(patterns(&*source).await, expected);
    // Four for each of the three, and ten other messages.
    let whole = count(&google, "format=raw");
    assert_eq!(whole, 3 * 4 + 10);
}

/// Its headers come at the last look, and then nobody gives a whole message. So others are asked for
/// theirs before it is named.
#[tokio::test(start_paused = true)]
async fn each_request_that_failed_is_asked_for_another_message() {
    let _guard = skip_waits();
    let google = FakeGmail::start(USER).await;
    put(&google, "INBOX", 20);
    let raw = message(None, "s", "text", &[]);
    let sent = google.add_message(&["SENT"], MS, &raw);
    let source = open(&google).await;
    let headers = format!("{}?format=metadata", one(&sent));
    google.fault(&headers, 4, Fault::Status(500));
    google.fault("GET /messages/*?format=raw", 1_000_000, Fault::Status(500));
    assert_eq!(pattern(&*source, &stored("SENT")).await, "e");
    // Its headers four times and once more, and then the whole of it.
    assert_eq!(count(&google, &sent), 4 + 1 + 3);
}

/// A server that fails now and then must not make a good message unreadable. And its files are not
/// forgotten.
#[tokio::test(start_paused = true)]
async fn a_held_message_is_read_again_with_patience() {
    let _guard = skip_waits();
    let google = FakeGmail::start(USER).await;
    let ids: Vec<_> = (0..3)
        .map(|n| {
            let id = format!("<m{n}@x.example>");
            let raw = message(Some(&id), "s", "text", &[("a.pdf", 5)]);
            google.add_message(&["INBOX"], MS + n, &raw)
        })
        .collect();
    let source = open(&google).await;
    let inbox = source.list_folders().await.unwrap().remove(0);
    // Four times at first, and twice more after another message was read well.
    google.fault(&one(&ids[1]), 4 + 2, Fault::Status(500));
    let query = ListQuery {
        attachments: true,
        ..ListQuery::default()
    };
    let found = list(&*source, &inbox, query).await;
    assert_eq!(found.len(), 3);
    for (item, id) in found.into_iter().zip(&ids) {
        let found = meta(item);
        assert_eq!(found.at.0, *id);
        let Attachments::Known(files) = found.attachments else {
            panic!("the files are not known");
        };
        assert_eq!(files[0].name.as_deref(), Some("a.pdf"));
    }
}

/// 155 seconds for each of 50 would be more than two hours.
#[tokio::test(start_paused = true)]
async fn after_five_bad_messages_the_next_ones_cost_less() {
    let _guard = skip_waits();
    let (google, ids, source, inbox) = inbox_of(60).await;
    always_fail(&google, &ids[..50]);
    let start = Instant::now();
    let expected = ["u".repeat(50), "r".repeat(10)].concat();
    assert_eq!(pattern(&*source, &inbox).await, expected);
    let took = start.elapsed();
    assert!(minutes(12..40).contains(&took), "{took:?}");
}

/// After a restart nothing was read yet. The others of the folder are asked, then one outside it.
/// When there is nobody else to ask, the profile alone decides.
#[tokio::test(start_paused = true)]
async fn without_a_message_read_before_all_others_are_asked() {
    let _guard = skip_waits();
    for is_there in [true, false] {
        let google = FakeGmail::start(USER).await;
        let sent = put(&google, "SENT", 7);
        // A chat is no message to ask for.
        let [inbox, chat] = ["INBOX", "CHAT"].map(|label| put(&google, label, 1).remove(0));
        always_fail(&google, &sent);
        if !is_there {
            always_fail(&google, [&inbox]);
        }
        let source = open(&google).await;
        assert_eq!(pattern(&*source, &stored("SENT")).await, "uuuuuuu");
        // It is asked for the first five. Later it has its own turn with one wait, because five are
        // proven, and one more look with two waits before it is named.
        assert_eq!(count(&google, &sent[6]), 1 + 2 + 3);
        // After five, and at the end.
        assert_eq!(count(&google, &inbox), 2);
        assert_eq!(count(&google, &chat), 0);
    }
}

/// The right is withdrawn just then. That is neither a bad message nor a server that is away.
#[tokio::test(start_paused = true)]
async fn a_refusal_of_the_other_message_keeps_its_class() {
    let _guard = skip_waits();
    let (google, ids, source, inbox) = inbox_of(8).await;
    always_fail(&google, &ids[1..6]);
    let first = one(&ids[0]);
    google.before(&one(&ids[5]), 0, move |google| {
        google.refuse(&first, 403, "forbidden");
    });
    let found = list(&*source, &inbox, ListQuery::default()).await;
    let [Ok(ListItem::Message(_)), Err(error)] = &found[..] else {
        panic!("{found:?}");
    };
    check(error, "gmail:403:forbidden", ErrorClass::Fatal);
}

/// Google still says who the user is, and gives no message any more. That is no fault of the
/// messages, so none is named, and the folder is tried again later.
#[tokio::test(start_paused = true)]
async fn a_listing_ends_when_google_gives_no_message_any_more() {
    let _guard = skip_waits();
    let (google, ids, source, inbox) = inbox_of(10).await;
    google.before(GET, 1, |google| {
        google.fault(GET, 5 * 4 + 5, Fault::Status(500));
    });
    assert_eq!(pattern(&*source, &inbox).await, "rre");
    // Read before, and asked again, with the four others.
    assert_eq!(count(&google, &ids[1]), 1 + 1);
    assert_eq!(pattern(&*source, &inbox).await, "rrrrrrrrrr");

    // From the first one on.
    let seen = count(&google, &ids[9]);
    google.fault(GET, 5 * 4 + 5, Fault::Status(500));
    assert_eq!(pattern(&*source, &inbox).await, "e");
    assert_eq!(count(&google, &ids[9]), seen + 1);
}

/// Google has just answered about a message, so the count begins anew. A refusal is no answer.
#[tokio::test(start_paused = true)]
async fn a_deleted_message_is_an_answer() {
    let _guard = skip_waits();
    let (google, ids, source, inbox) = inbox_of(12).await;
    for n in [1, 2, 3, 4, 6, 7, 8, 10, 11] {
        google.fault(&one(&ids[n]), 1_000, Fault::Status(500));
    }
    google.remove_message(&ids[5]);
    google.fault(&one(&ids[9]), 1_000, Fault::Status(400));
    assert_eq!(pattern(&*source, &inbox).await, "ruuuuuuuuuu");
    // The one that was read is asked again after five in a row, from the seventh to the eleventh, and at the end.
    assert_eq!(count(&google, &ids[0]), 1 + 2);

    // The same when it is the one that is asked after five.
    for is_gone in [true, false] {
        let (google, ids, source, inbox) = inbox_of(7).await;
        for id in &ids[1..6] {
            google.fault(&one(id), 1_000, Fault::Status(500));
        }
        let first = ids[0].clone();
        google.before(&one(&ids[5]), 0, move |google| {
            if is_gone {
                google.remove_message(&first);
            } else {
                google.refuse(&one(&first), 400, "invalidArgument");
            }
        });
        assert_eq!(pattern(&*source, &inbox).await, "ruuuuur");
        assert_eq!(count(&google, &ids[0]), 2);
    }
}

/// Google goes on listing it, and each request for it says that it is not there. Without a word the old mailbox would be
/// deleted with it.
#[tokio::test(start_paused = true)]
async fn a_message_that_google_lists_and_does_not_find_is_named() {
    let _guard = skip_waits();
    for bad in 0..3 {
        let (google, ids, source, inbox) = inbox_of(3).await;
        google.fault(&one(&ids[bad]), 1_000, Fault::Status(404));
        let found = list(&*source, &inbox, ListQuery::default()).await;
        let named: Vec<_> = found
            .into_iter()
            .filter_map(|item| match item.unwrap() {
                ListItem::Message(_) => None,
                ListItem::Unreadable { at, error } => Some((at.0, error)),
            })
            .collect();
        let [(id, error)] = &named[..] else {
            panic!("{bad}: {named:?}");
        };
        assert_eq!(*id, ids[bad]);
        check(error, "gmail:404:notFound", ErrorClass::Gone);
        // Once more after the ids, and no more.
        assert_eq!(count(&google, &ids[bad]), 2);
    }
}

/// The second answer counts, whatever it is.
#[tokio::test(start_paused = true)]
async fn one_wrong_404_hides_no_message() {
    let _guard = skip_waits();
    // The message that was not found comes last.
    for (then, expected) in [(None, "rrr"), (Some(500), "rru"), (Some(400), "rru")] {
        let (google, ids, source, inbox) = inbox_of(3).await;
        google.fault(&one(&ids[1]), 1, Fault::Status(404));
        if let Some(status) = then {
            google.fault(&one(&ids[1]), 1_000, Fault::Status(status));
        }
        assert_eq!(pattern(&*source, &inbox).await, expected, "{then:?}");
    }
    // Held back at first, because Google failed, and not found at the last look.
    let (google, ids, source, inbox) = inbox_of(3).await;
    google.fault(&one(&ids[1]), 4, Fault::Status(500));
    google.fault(&one(&ids[1]), 1_000, Fault::Status(404));
    assert_eq!(pattern(&*source, &inbox).await, "rru");
}

/// Every message answers so for a while, or for good.
#[tokio::test(start_paused = true)]
async fn a_wave_of_404_hides_no_message() {
    let _guard = skip_waits();
    for (times, expected) in [(30, "r"), (1_000, "u")] {
        let (google, _, source, inbox) = inbox_of(30).await;
        google.fault(GET, times, Fault::Status(404));
        assert_eq!(pattern(&*source, &inbox).await, expected.repeat(30));
    }
}

/// The ids are read once more to tell a deleted message from one that is there. Without them nobody knows.
#[tokio::test(start_paused = true)]
async fn a_listing_does_not_end_well_without_the_look_for_a_message_that_is_not_found() {
    let _guard = skip_waits();
    let (google, ids, source, inbox) = inbox_of(3).await;
    google.fault(&one(&ids[1]), 1, Fault::Status(404));
    google.fault(LIST, 1_000, Fault::Status(500));
    assert_eq!(pattern(&*source, &inbox).await, "rre");
    // Nothing is asked when each message was found.
    google.heal();
    let lists = count(&google, "/messages?");
    assert_eq!(pattern(&*source, &inbox).await, "rrr");
    assert_eq!(count(&google, "/messages?"), lists);
}

/// The profile answers all the time, and for some minutes no message is given. That blames none of
/// them: the listing gives them all, or it ends with an error.
#[tokio::test(start_paused = true)]
async fn a_break_of_minutes_makes_no_good_message_unreadable() {
    tick(50);
    let run = |minutes: u64, good_before: usize| async move {
        // Five that fail and ten others: with fewer nobody can tell a break from bad messages.
        let (google, ids, source, inbox) = inbox_of(20).await;
        let mut items = source.list_messages(&inbox, ListQuery::default());
        for _ in 0..good_before {
            meta(items.next().await.unwrap());
        }
        google.fault(GET, 1_000_000, Fault::Status(500));
        let healed = google.clone();
        tokio::spawn(async move {
            sleep(Duration::from_mins(minutes)).await;
            healed.heal();
        });
        let rest: Vec<_> = items.collect().await;
        let what = format!("{minutes} minutes after {good_before}");
        let blamed = |item: &Result<_, _>| matches!(item, Ok(ListItem::Unreadable { .. }));
        assert!(!rest.iter().any(blamed), "{what}");
        let ends = matches!(rest.last(), Some(Err(_)));
        assert!(ends || rest.len() == ids.len() - good_before, "{what}");
    };
    let mut cases = Vec::new();
    for minutes in [1, 3, 4, 10, 14, 15, 20, 40] {
        cases.extend([0, 1, 8].map(|good| run(minutes, good)));
    }
    join_all(cases).await;
}

/// Folders of four messages: the fifth failure never comes, and the end of a folder is no reason to
/// blame them while the inbox shows that no message is given.
#[tokio::test(start_paused = true)]
async fn small_folders_blame_no_message_during_a_break() {
    tick(10);
    let google = FakeGmail::start(USER).await;
    google.add_label("Label_1", "Old");
    google.add_label("Label_2", "Work");
    put(&google, "INBOX", 1);
    put(&google, "SENT", 4);
    put(&google, "Label_1", 4);
    put(&google, "Label_2", 5);
    let source = open(&google).await;
    google.before(GET, 0, |google| {
        google.fault(GET, 1_000_000, Fault::Status(500));
    });
    let expected = [("INBOX", "r"), ("SENT", "e"), ("Old", "e"), ("Work", "e")];
    let expected = expected.map(|(path, pattern)| (path.to_owned(), pattern.to_owned()));
    assert_eq!(patterns(&*source).await, expected);
    // Nothing was read in this session, and ten others give nothing.
    let source = open(&google).await;
    assert_eq!(pattern(&*source, &stored("SENT")).await, "e");
}

/// The check after the run lists a folder once more. The message that was read well the last time can
/// be one of those that fail now, and then another one is asked.
#[tokio::test(start_paused = true)]
async fn a_message_that_fails_is_not_asked_whether_google_is_there() {
    tick(10);
    let google = FakeGmail::start(USER).await;
    put(&google, "INBOX", 1);
    let sent = put(&google, "SENT", 5);
    let source = open(&google).await;
    source.list_folders().await.unwrap();
    assert_eq!(pattern(&*source, &stored("SENT")).await, "rrrrr");
    always_fail(&google, &sent);
    assert_eq!(pattern(&*source, &stored("SENT")).await, "uuuuu");
}

/// The messages come in the order of the folder, also the ones that were held back.
#[tokio::test(start_paused = true)]
async fn a_refused_message_comes_after_the_ones_that_were_held_back() {
    tick(10);
    let (google, ids, source, inbox) = inbox_of(5).await;
    always_fail(&google, &ids[1..3]);
    google.fault(&one(&ids[3]), 1_000, Fault::Status(400));
    let found = list(&*source, &inbox, ListQuery::default()).await;
    let id = |item: Result<ListItem, MailError>| match item.unwrap() {
        ListItem::Message(meta) => meta.at.0,
        ListItem::Unreadable { at, .. } => at.0,
    };
    assert_eq!(found.into_iter().map(id).collect::<Vec<_>>(), ids);
}

/// The profile has answered once. A fault right after it says nothing about the message.
#[tokio::test(start_paused = true)]
async fn the_profile_is_asked_once_for_a_message_that_fails() {
    let _guard = skip_waits();
    for fault in [
        Fault::DropConnection,
        Fault::Status(503),
        Fault::StatusWithRetryAfter(429, "1".into()),
    ] {
        let (google, ids, source, inbox) = inbox_of(3).await;
        google.fault(&one(&ids[1]), 1_000, Fault::Status(500));
        let shown = format!("{fault:?}");
        google.before("GET /profile", 0, |google| {
            google.fault("GET /profile", 1, fault);
        });
        assert_eq!(pattern(&*source, &inbox).await, "rur", "{shown}");
        // And once more when the message was read again, which met the fault.
        assert_eq!(count(&google, "/profile"), 1 + 2, "{shown}");
    }
}

/// The name of a label that came after the list of labels is asked with patience too.
#[tokio::test(start_paused = true)]
async fn a_fault_at_the_name_of_a_label_ends_no_listing() {
    tick(10);
    let (google, ids, source, inbox) = inbox_of(3).await;
    google.add_label("Label_77", "later");
    google.set_labels(&ids[1], &["INBOX", "Label_77"]);
    google.fault("GET /labels", 1, Fault::DropConnection);
    let found = metas(&*source, &inbox).await;
    assert_eq!(found[1].labels, ["later"]);
    assert_eq!((found.len(), count(&google, "/labels")), (3, 1 + 2));
}

/// Messages that Google always refuses are named, however many there are, and the rest of the folder is copied. But only
/// when Google still answers.
#[tokio::test(start_paused = true)]
async fn refused_messages_never_end_a_folder() {
    let _guard = skip_waits();
    let refuse = |google: &FakeGmail, ids: &[String]| {
        for id in ids {
            google.fault(&one(id), 1_000, Fault::Status(400));
        }
    };
    let (google, ids, source, inbox) = inbox_of(8).await;
    refuse(&google, &ids[..7]);
    let found = list(&*source, &inbox, ListQuery::default()).await;
    for (item, id) in found.iter().zip(&ids).take(7) {
        let Ok(ListItem::Unreadable { at, error }) = item else {
            panic!("{item:?}");
        };
        assert_eq!(at.0, *id);
        check(error, "gmail:400:badRequest", ErrorClass::Rejected);
    }
    assert!(matches!(found[7], Ok(ListItem::Message(_))));
    assert_eq!(found.len(), 8);

    // No other message is left. The profile is asked with patience, and any answer in the end is one.
    for faults in [0, 1, 4] {
        let (google, ids, source, inbox) = inbox_of(7).await;
        refuse(&google, &ids);
        google.fault("GET /profile", faults, Fault::Status(503));
        assert_eq!(pattern(&*source, &inbox).await, "uuuuuuu", "{faults}");
    }
    for (status, code) in [
        (503, "gmail:503:backendError"),
        (400, "gmail:400:badRequest"),
    ] {
        let (google, ids, source, inbox) = inbox_of(7).await;
        refuse(&google, &ids);
        google.fault("GET /profile", 1_000, Fault::Status(status));
        let found = list(&*source, &inbox, ListQuery::default()).await;
        let [Err(error)] = &found[..] else {
            panic!("{found:?}");
        };
        check(error, code, ErrorClass::Unavailable);
    }
}

/// Something between this program and Google refuses every message for a while. None is to blame, and the class is not the
/// one with which the runner would leave the whole folder out.
#[tokio::test(start_paused = true)]
async fn a_refusal_of_every_message_blames_none() {
    let _guard = skip_waits();
    for (status, code) in [(400, "gmail:400:badRequest"), (410, "gmail:410:badRequest")] {
        for good_before in [0, 3] {
            let (google, _, source, inbox) = inbox_of(20).await;
            let mut items = source.list_messages(&inbox, ListQuery::default());
            for _ in 0..good_before {
                meta(items.next().await.unwrap());
            }
            google.fault(GET, 1_000_000, Fault::Status(status));
            let mut rest: Vec<_> = items.collect().await;
            let error = rest.pop().unwrap().unwrap_err();
            check(&error, code, ErrorClass::Unavailable);
            assert!(rest.is_empty(), "{status} after {good_before}: {rest:?}");
        }
    }
}

/// Half a minute is enough: a refusal that passes names no message of a mailbox in which nobody else can be asked.
#[tokio::test(start_paused = true)]
async fn a_short_refusal_blames_no_message_of_a_small_mailbox() {
    tick(10);
    for n in [12, 1] {
        let (google, ids, source, inbox) = inbox_of(n).await;
        google.fault(GET, 1_000_000, Fault::Status(400));
        let healed = google.clone();
        tokio::spawn(async move {
            sleep(Duration::from_secs(25)).await;
            healed.heal();
        });
        assert_eq!(pattern(&*source, &inbox).await, "r".repeat(ids.len()));
    }
}

/// One refusal is no proof: the message is asked again after another one was read.
#[tokio::test(start_paused = true)]
async fn one_wrong_refusal_hides_no_message() {
    let _guard = skip_waits();
    for (messages, refused) in [(3, 1), (12, 5), (12, 1)] {
        let (google, ids, source, inbox) = inbox_of(messages).await;
        google.fault(GET, refused, Fault::Status(400));
        let expected = "r".repeat(ids.len());
        assert_eq!(pattern(&*source, &inbox).await, expected, "{refused}");
    }
}

/// A page of a proxy with status 200 does not say that Google is there.
#[tokio::test(start_paused = true)]
async fn only_a_real_profile_blames_the_message() {
    let _guard = skip_waits();
    let (google, _, source, inbox) = inbox_of(1).await;
    google.fault(GET, 4, Fault::Status(500));
    google.answer("GET /profile", 200, "<html>please sign in</html>");
    assert_eq!(metas(&*source, &inbox).await.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_long_wait_of_a_listing_stands_in_the_log() {
    tick(10);
    let (log, _guard) = Log::start();
    let (google, _, source, inbox) = inbox_of(1).await;
    // The first two waits are short, and a wait that the server names counts.
    for fault in [
        Fault::StatusWithRetryAfter(429, "20".into()),
        Fault::Status(500),
        Fault::StatusWithRetryAfter(500, "7".into()),
        Fault::StatusWithRetryAfter(500, "300".into()),
        Fault::StatusWithRetryAfter(429, "400".into()),
    ] {
        google.fault(GET, 1, fault);
    }
    let start = Instant::now();
    assert_eq!(metas(&*source, &inbox).await.len(), 1);
    let took = start.elapsed();
    let least = Duration::from_secs(20 + 5 + 30 + 300 + 400);
    assert!(
        (least..least + Duration::from_mins(2)).contains(&took),
        "{took:?}"
    );
    let log = log.text();
    let lines = log.lines().filter(|line| line.contains("a listing waits"));
    let lines: Vec<_> = lines.filter_map(|l| l.split_once("WARN")).collect();
    let ends = [
        "code=gmail:500:backendError seconds=300",
        "code=gmail:429:userRateLimitExceeded seconds=400",
    ];
    assert_eq!(lines.len(), ends.len(), "{log}");
    for ((_, line), end) in lines.iter().zip(ends) {
        assert!(line.ends_with(end), "{line}");
    }
    assert!(!log.contains(USER), "{log}");
}

/// Google names no wait, or a short one, and goes on for minutes: one line, also when four lists
/// wait at the same time. The next throttle has its own.
#[tokio::test(start_paused = true)]
async fn a_long_throttle_stands_in_the_log_once() {
    tick(10);
    let (log, _guard) = Log::start();
    let (google, _) = v9().await;
    let source = open(&google).await;
    let lines = || {
        let log = log.text();
        let lines = log.lines().filter(|line| line.contains("throttle"));
        lines.map(str::to_owned).collect::<Vec<_>>()
    };
    let named = |seconds: &str| Fault::StatusWithRetryAfter(429, seconds.into());
    // Shorter than a minute.
    google.fault(LIST, 2, named("20"));
    source.list_folders().await.unwrap();
    assert!(lines().is_empty(), "{:?}", lines());
    for (n, fault) in [(1, Fault::Status(429)), (2, named("20"))] {
        google.before(LIST, 1, move |google| google.fault(LIST, 60, fault));
        let start = Instant::now();
        source.list_folders().await.unwrap();
        assert!(start.elapsed() > Duration::from_mins(2));
        assert_eq!(lines().len(), n, "{:?}", lines());
    }
    // A long wait that Google names has its own line, and needs no second one.
    for seconds in ["25", "25", "20", "90"] {
        google.fault(LIST, 1, named(seconds));
    }
    source.list_folders().await.unwrap();
    assert_eq!(lines().len(), 2, "{:?}", lines());
    assert!(log.text().contains("seconds=90"));
    // Also when short ones follow it.
    for seconds in ["90", "30", "30", "30", "30"] {
        google.fault(LIST, 1, named(seconds));
    }
    source.list_folders().await.unwrap();
    assert_eq!(lines().len(), 2, "{:?}", lines());
    let code = "code=gmail:429:userRateLimitExceeded";
    assert!(lines().iter().all(|line| line.contains(code)));
    assert!(!log.text().contains(USER));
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
    google.set_labels(&ids[1], &["Label_77"]);
    let opened = source.open(&stored("Label_10"), &at(&ids[1])).await;
    assert_eq!(opened.unwrap().labels, ["later"]);
    // One that no list has keeps its id as name.
    google.set_labels(&ids[1], &["Label_78"]);
    let opened = source.open(&stored("Label_10"), &at(&ids[1])).await;
    assert_eq!(opened.unwrap().labels, ["Label_78"]);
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
        // The id of a message leads to it.
        &id,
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

/// A server that sends one piece each minute, `pieces` times, and then the end or nothing more.
async fn slow_google(id: &str, pieces: u32, ends: bool) -> String {
    let answer = json!({ "id": id, "raw": "SGk" }).to_string();
    let app = Router::new().fallback(move || async move {
        let pieces = stream::iter(0..pieces).then(|_| async {
            sleep(Duration::from_mins(1)).await;
            Ok::<_, Infallible>(" ".to_owned())
        });
        let rest = stream::once(async move {
            if !ends {
                pending::<()>().await;
            }
            Ok(answer)
        });
        Body::from_stream(pieces.chain(rest))
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    // Else a small piece waits in real time until the one before it is acknowledged.
    let listener = listener.tap_io(|tcp| tcp.set_nodelay(true).unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    address
}

/// 50 MB on a slow line take longer than two minutes. Two minutes without a byte are the end, and
/// half an hour in all.
#[tokio::test(start_paused = true)]
async fn a_large_message_may_come_slowly_but_steadily() {
    tick(10);
    let google = FakeGmail::start(USER).await;
    let google = &google;
    let download = |(pieces, ends, is_read, took)| async move {
        let urls = BaseUrls {
            google: slow_google("m1", pieces, ends).await,
            ..google.urls()
        };
        let connectors = connectors_at(urls, fast());
        let source = connectors.source(&endpoint(&google.key_file())).await;
        let (source, start) = (source.unwrap(), Instant::now());
        let opened = source.open(&stored("INBOX"), &at("m1")).await;
        let elapsed = start.elapsed();
        assert!(minutes(took).contains(&elapsed), "{pieces}: {elapsed:?}");
        match opened {
            Ok(opened) => assert_eq!((is_read, &opened.raw.0[..]), (true, &b"Hi"[..])),
            Err(error) => {
                assert!(!is_read, "{pieces}: {error:?}");
                let transient = ErrorClass::Transient { retry_after: None };
                check(&error, "gmail:timeout", transient);
            }
        }
    };
    let cases = [
        (20, true, true, 20..21),
        (2, false, false, 4..5),
        (100, true, false, 30..31),
    ];
    // At the same time: half an hour in small steps is work enough for the computer.
    join_all(cases.map(download)).await;
}
