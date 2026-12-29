//! Both sides of IMAP against servers that refuse, break off and answer nonsense. The clock is
//! paused, so a wait of minutes costs nothing.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;
mod log;

use std::{
    collections::VecDeque,
    fmt::Write as _,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use common::{Step, scripted};
use emaigrator_connectors::{
    ConnectionSpec, Credential, Endpoint, ImapTls, Pacer, Rates,
    imap::{self, Dialed, Dialer, Limits},
};
use emaigrator_core::{
    Account, Attachments, Attempt, AuthMethod, DestId, ErrorClass, ErrorCode, Flags, Folder,
    FolderPath, FolderRole, IdentityKey, ImapSettings, ItemKind, LimitSettings, ListItem,
    ListQuery, MailDestination, MailError, MailSource, MessageMeta, MigrationKey, Opened,
    RawMessage, SourceRef, WriteJournal, WriteRequest, Written,
};
use emaigrator_testkit::FakeImap;
use futures_util::StreamExt as _;
use log::Log;
use secrecy::SecretString;
use time::macros::datetime;
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream},
    net::TcpListener,
    time::Instant,
};

const GREETING: &str = "* OK [CAPABILITY IMAP4rev1 SASL-IR AUTH=PLAIN] ready\r\n";
const LIMITS: Limits = Limits {
    idle: Duration::from_secs(120),
    line: 8 * 1024 * 1024,
    response: 200 * 1024 * 1024,
    counting: None,
};
const THROTTLED: ErrorClass = ErrorClass::Throttled { retry_after: None };
const TRANSIENT: ErrorClass = ErrorClass::Transient { retry_after: None };
const LIST: ListQuery = ListQuery {
    window: emaigrator_core::Window {
        since: None,
        before: None,
    },
    attachments: false,
};

fn cmd(want: &'static str, reply: &str) -> Step {
    Step::Cmd(want, reply.as_bytes().to_vec())
}

/// The server says that it does not have `NAMESPACE`, so nobody asks.
fn signed_in(then: impl IntoIterator<Item = Step>) -> Vec<Step> {
    let told = "{tag} OK [CAPABILITY IMAP4rev1] done\r\n";
    let mut steps = vec![cmd("AUTHENTICATE PLAIN ", told)];
    steps.extend(then);
    steps
}

fn examine(exists: u32) -> Step {
    let reply =
        format!("* {exists} EXISTS\r\n* OK [UIDVALIDITY 7] v\r\n{{tag}} OK [READ-ONLY] open\r\n");
    cmd("EXAMINE INBOX", &reply)
}

fn search(uids: &str) -> Step {
    cmd(
        "UID SEARCH ALL",
        &format!("* SEARCH{uids}\r\n{{tag}} OK done\r\n"),
    )
}

/// The line of a listing for one message. The sequence number is not the UID.
fn line(seq: u32, uid: u32) -> String {
    format!(
        "* {seq} FETCH (UID {uid} FLAGS (\\Seen) INTERNALDATE \"05-Jan-2026 10:00:00 +0000\" \
         RFC822.SIZE 10 ENVELOPE (NIL \"s\" NIL NIL NIL NIL NIL NIL NIL \"<{uid}@example.com>\"))\r\n"
    )
}

/// A server for each connection, in this order. After the last one nobody answers.
struct Servers {
    waiting: Arc<Mutex<VecDeque<DuplexStream>>>,
    dials: Arc<AtomicUsize>,
}

fn refused() -> MailError {
    MailError {
        class: ErrorClass::Unavailable,
        code: ErrorCode::new("imap:connect-failed"),
    }
}

impl Servers {
    fn new(scripts: Vec<Vec<Step>>) -> Self {
        let streams = scripts.into_iter().map(|steps| scripted(GREETING, steps).0);
        Self::over(streams.collect())
    }

    fn over(streams: VecDeque<DuplexStream>) -> Self {
        Self {
            waiting: Arc::new(Mutex::new(streams)),
            dials: Arc::default(),
        }
    }

    fn dialer(&self) -> Dialer {
        let (waiting, dials) = (self.waiting.clone(), self.dials.clone());
        Box::new(move || {
            dials.fetch_add(1, Ordering::Relaxed);
            let next = waiting.lock().unwrap().pop_front();
            Box::pin(async move {
                let io = next.ok_or_else(refused)?;
                Ok(Dialed {
                    io: Box::new(io),
                    greets: true,
                })
            })
        })
    }

    fn dials(&self) -> usize {
        self.dials.load(Ordering::Relaxed)
    }

    async fn open_with(
        &self,
        pacer: Arc<Pacer>,
        limits: Limits,
    ) -> Result<Box<dyn MailSource>, MailError> {
        let secret = SecretString::from("Sup3rSecretAppPassw0rd!");
        imap::open_over(self.dialer(), "user@old.example.com", secret, pacer, limits).await
    }

    async fn open(&self) -> Result<Box<dyn MailSource>, MailError> {
        self.open_with(pacer(), LIMITS).await
    }
}

fn pacer() -> Arc<Pacer> {
    // One connection: a session that is lost must give its place back before the next one.
    Pacer::new(Rates::imap(&LimitSettings {
        imap_connections: 1,
        ..LimitSettings::default()
    }))
}

fn inbox() -> Folder {
    Folder {
        path: FolderPath(vec!["INBOX".into()]),
        native: "INBOX".into(),
        role: FolderRole::Inbox,
        selectable: true,
        hidden: false,
        count: None,
    }
}

async fn list(source: &dyn MailSource) -> Vec<Result<ListItem, MailError>> {
    source.list_messages(&inbox(), LIST).collect().await
}

fn meta(item: &Result<ListItem, MailError>) -> &MessageMeta {
    match item {
        Ok(ListItem::Message(meta)) => meta,
        other => panic!("{other:?}"),
    }
}

fn at(uid: u32) -> SourceRef {
    SourceRef(format!("7:{uid}"))
}

async fn read(source: &dyn MailSource, uid: u32) -> Result<Opened, MailError> {
    source.open(&inbox(), &at(uid)).await
}

#[track_caller]
fn check(error: &MailError, code: &str, class: ErrorClass) {
    assert_eq!((error.code.as_str(), error.class), (code, class));
    let shown = format!("{error} {error:?}");
    assert!(!shown.contains("Sup3r") && !shown.contains("hunter2"));
}

/// The error of a sign-in that is answered with this line.
async fn sign_in(answer: &str) -> MailError {
    let servers = Servers::new(vec![vec![cmd("AUTHENTICATE", answer)]]);
    let error = servers.open().await.err().unwrap();
    assert_eq!(servers.dials(), 1);
    error
}

/// The error of `open` when the fetch is answered with this line.
async fn fetch(answer: &str) -> MailError {
    let steps = signed_in([examine(1), cmd("UID FETCH 5 ", answer)]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    read(&*source, 5).await.unwrap_err()
}

/// The error of a listing whose folder is opened with this answer.
async fn enter(answer: &str) -> MailError {
    let steps = signed_in([cmd("EXAMINE INBOX", answer)]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let mut found = list(&*source).await;
    assert_eq!(found.len(), 1);
    found.remove(0).unwrap_err()
}

#[tokio::test(start_paused = true)]
async fn mail_new_7_every_server_answer_has_its_own_code_and_class() {
    use ErrorClass::{Fatal, Gone, Rejected, Unavailable};

    for (answer, code, class) in [
        (
            "{tag} NO [AUTHENTICATIONFAILED] Sup3rSecretAppPassw0rd!\r\n",
            "imap:auth-failed",
            Fatal,
        ),
        (
            "{tag} NO [UNAVAILABLE] x\r\n",
            "imap:unavailable",
            Unavailable,
        ),
        ("* BYE hunter2\r\n", "imap:unavailable", Unavailable),
        ("{tag} NO [LIMIT] x\r\n", "imap:limit", Unavailable),
        ("{tag} NO [THROTTLED] x\r\n", "imap:throttled", THROTTLED),
        ("{tag} NO [INUSE] x\r\n", "imap:throttled", THROTTLED),
        (
            "{tag} NO [PRIVACYREQUIRED] x\r\n",
            "imap:auth-failed",
            Fatal,
        ),
        (
            "{tag} NO [AUTHORIZATIONFAILED] x\r\n",
            "imap:auth-failed",
            Fatal,
        ),
        ("{tag} NO [EXPIRED] x\r\n", "imap:auth-failed", Fatal),
        ("{tag} NO [NOPERM] x\r\n", "imap:auth-failed", Fatal),
        ("{tag} NO LOGIN failed\r\n", "imap:auth-failed", Fatal),
        ("{tag} BAD hunter2\r\n", "imap:command-bad", Rejected),
        // The connection ends without a word. No message is at fault.
        ("", "imap:connection-lost", Unavailable),
    ] {
        check(&sign_in(answer).await, code, class);
    }

    for (answer, code, class) in [
        ("{tag} NO [LIMIT] x\r\n", "imap:limit", Rejected),
        ("{tag} NO [THROTTLED] x\r\n", "imap:throttled", THROTTLED),
        ("{tag} no [inuse] x\r\n", "imap:throttled", THROTTLED),
        (
            "{tag} NO [NOPERM] not allowed\r\n",
            "imap:command-no",
            Rejected,
        ),
        (
            "{tag} NO [SERVERBUG] hunter2\r\n",
            "imap:command-no",
            Rejected,
        ),
        ("{tag} NO [NONEXISTENT] x\r\n", "imap:command-no", Rejected),
        (
            "{tag} NO mailbox does not exist\r\n",
            "imap:command-no",
            Rejected,
        ),
        // Passing, also after the sign-in.
        (
            "{tag} NO [UNAVAILABLE] x\r\n",
            "imap:unavailable",
            Unavailable,
        ),
        ("{tag} BAD hunter2\r\n", "imap:command-bad", Rejected),
        (
            "* 1 FETCH (UID 5 FLAGS () BODY[] {100}\r\nhalf",
            "imap:connection-lost",
            TRANSIENT,
        ),
        ("* BYE hunter2\r\n", "imap:connection-lost", TRANSIENT),
        ("+ what\r\n", "imap:protocol-error", TRANSIENT),
    ] {
        check(&fetch(answer).await, code, class);
    }

    for (answer, code, class) in [
        (
            "{tag} NO [NONEXISTENT] x\r\n",
            "imap:folder-not-found",
            Gone,
        ),
        (
            "{tag} NO mailbox does not exist\r\n",
            "imap:command-no",
            Rejected,
        ),
        ("{tag} NO [NOPERM] x\r\n", "imap:command-no", Rejected),
    ] {
        check(&enter(answer).await, code, class);
    }
}

#[tokio::test(start_paused = true)]
async fn a_silent_server_is_a_timeout_and_its_session_is_dropped() {
    let body = "* 1 FETCH (UID 5 FLAGS () BODY[] {2}\r\nhi)\r\n{tag} OK done\r\n";
    let servers = Servers::new(vec![
        signed_in([
            examine(1),
            cmd("UID FETCH 5 ", "* 1 FETCH (UID 5 FLAGS () BODY[] {2}\r\n"),
            Step::Hang,
        ]),
        signed_in([examine(1), cmd("UID FETCH 5 ", body)]),
    ]);
    let source = servers.open().await.unwrap();
    let start = Instant::now();
    check(
        &read(&*source, 5).await.unwrap_err(),
        "imap:timeout",
        TRANSIENT,
    );
    let waited = start.elapsed().as_secs();
    assert!((120..125).contains(&waited), "{waited}");
    // The next one has its own session, and reads no rest of the old answer.
    assert_eq!(&read(&*source, 5).await.unwrap().raw.0[..], b"hi");
    assert_eq!(servers.dials(), 2);

    // A server that never greets holds nobody for ever.
    let (client, _server) = tokio::io::duplex(64);
    let silent = Servers::over([client].into());
    check(
        &silent.open().await.err().unwrap(),
        "imap:timeout",
        ErrorClass::Unavailable,
    );
}

#[tokio::test(start_paused = true)]
async fn a_slow_body_is_read_to_its_end() {
    let (client, mut server) = tokio::io::duplex(1024);
    tokio::spawn(async move {
        let mut seen = [0; 1024];
        server.write_all(GREETING.as_bytes()).await.unwrap();
        for reply in [
            "* CAPABILITY IMAP4rev1\r\n{tag} OK done\r\n",
            "* 1 EXISTS\r\n* OK [UIDVALIDITY 7] v\r\n{tag} OK done\r\n",
            "* 1 FETCH (UID 5 FLAGS () BODY[] {10}\r\n",
        ] {
            let n = server.read(&mut seen).await.unwrap();
            let tag = String::from_utf8_lossy(&seen[..n]);
            let reply = reply.replace("{tag}", tag.split(' ').next().unwrap());
            server.write_all(reply.as_bytes()).await.unwrap();
        }
        let tag = String::from_utf8_lossy(&seen)
            .split(' ')
            .next()
            .unwrap()
            .to_owned();
        // 1,000 seconds in all, but never 120 without a byte.
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_secs(100)).await;
            server.write_all(b"x").await.unwrap();
        }
        let end = format!(")\r\n{tag} OK done\r\n");
        server.write_all(end.as_bytes()).await.unwrap();
        std::future::pending::<()>().await;
    });
    let source = Servers::over([client].into()).open().await.unwrap();
    assert_eq!(read(&*source, 5).await.unwrap().raw.0.len(), 10);
}

#[tokio::test(start_paused = true)]
async fn a_body_over_the_limit_is_too_big_and_the_next_one_works() {
    let big = format!(
        "* 1 FETCH (UID 5 FLAGS () BODY[] {{300000}}\r\n{})\r\n{{tag}} OK done\r\n",
        "x".repeat(300_000)
    );
    let small = "* 2 FETCH (UID 6 FLAGS () BODY[] {2}\r\nhi)\r\n{tag} OK done\r\n";
    let servers = Servers::new(vec![signed_in([
        examine(2),
        cmd("UID FETCH 5 ", &big),
        cmd("UID FETCH 6 ", small),
    ])]);
    let limits = Limits {
        response: 100_000,
        ..LIMITS
    };
    let source = servers.open_with(pacer(), limits).await.unwrap();
    check(
        &read(&*source, 5).await.unwrap_err(),
        "imap:too-big",
        ErrorClass::Rejected,
    );
    assert_eq!(&read(&*source, 6).await.unwrap().raw.0[..], b"hi");
    assert_eq!(servers.dials(), 1);
}

/// The rest of an answer with a line that is too long belongs to that answer, and not to the next.
#[tokio::test(start_paused = true)]
async fn a_line_over_the_limit_costs_only_its_message() {
    let long = line(2, 6).replace("\"s\"", &format!("\"{}\"", "s".repeat(3_000)));
    let answer = |lines: &[&str]| lines.concat() + "{tag} OK done\r\n";
    let (five, nine) = (line(1, 5), line(3, 9));
    let servers = Servers::new(vec![signed_in([
        examine(3),
        search(" 5 6 9"),
        cmd("UID FETCH 5:6,9 ", &answer(&[&five, &long, &long, &nine])),
        cmd("UID FETCH 5:6 ", &answer(&[&five, &long])),
        cmd("UID FETCH 5 ", &answer(&[&five])),
        cmd("UID FETCH 6 ", &answer(&[&long])),
        cmd("UID FETCH 9 ", &answer(&[&nine])),
    ])]);
    let limits = Limits {
        line: 2_000,
        ..LIMITS
    };
    let source = servers.open_with(pacer(), limits).await.unwrap();
    let found = list(&*source).await;
    assert_eq!(found.len(), 3);
    assert_eq!(meta(&found[0]).at, at(5));
    let Ok(ListItem::Unreadable { at: which, error }) = &found[1] else {
        panic!("{:?}", found[1])
    };
    assert_eq!(which, &at(6));
    check(error, "imap:too-big", ErrorClass::Rejected);
    assert_eq!(meta(&found[2]).at, at(9));
    assert_eq!(servers.dials(), 1);
}

/// A `SEARCH` answer is one line, so the limit is also the largest folder.
#[tokio::test(start_paused = true)]
async fn a_folder_of_a_million_messages_fits_into_a_line() {
    // The last server is gone after the search, so a listing that goes on ends there.
    for (count, code, class) in [
        (1_000_000, "imap:connect-failed", ErrorClass::Unavailable),
        (1_200_000, "imap:too-big", ErrorClass::Rejected),
    ] {
        let mut uids = String::new();
        for uid in 1_000_000..1_000_000 + count {
            write!(uids, " {uid}").unwrap();
        }
        let steps = signed_in([examine(count), search(&uids)]);
        let servers = Servers::new(vec![steps]);
        let source = servers.open_with(pacer(), Limits::default()).await.unwrap();
        let found = list(&*source).await;
        assert_eq!(found.len(), 1);
        check(found[0].as_ref().unwrap_err(), code, class);
    }
}

/// Mass mail: 200 messages with 200 KB of recipients each are 40 MB for one set.
#[tokio::test(start_paused = true)]
async fn a_set_that_is_too_large_is_asked_for_in_halves() {
    let one = format!("(NIL NIL \"{}\" \"example.com\")", "x".repeat(974));
    let people = one.repeat(200);
    let messages = |uids: std::ops::RangeInclusive<u32>| {
        let no_one = "NIL NIL NIL NIL \"<";
        let some = format!("({people}) NIL NIL NIL \"<");
        let lines = uids.map(|uid| line(uid, uid).replace(no_one, &some));
        lines.collect::<String>() + "{tag} OK done\r\n"
    };
    assert!(messages(1..=200).len() > 40_000_000);
    let mut all = String::new();
    for uid in 1..=200 {
        write!(all, " {uid}").unwrap();
    }
    let steps = signed_in([
        examine(200),
        search(&all),
        cmd("UID FETCH 1:200 ", &messages(1..=200)),
        cmd("UID FETCH 1:100 ", &messages(1..=100)),
        cmd("UID FETCH 1:50 ", &messages(1..=50)),
        cmd("UID FETCH 51:100 ", &messages(51..=100)),
        cmd("UID FETCH 101:200 ", &messages(101..=200)),
        cmd("UID FETCH 101:150 ", &messages(101..=150)),
        cmd("UID FETCH 151:200 ", &messages(151..=200)),
    ]);
    let servers = Servers::new(vec![steps]);
    let source = servers.open_with(pacer(), Limits::default()).await.unwrap();
    let found = list(&*source).await;
    let refs: Vec<_> = found.iter().map(|item| meta(item).at.clone()).collect();
    assert_eq!(refs, (1..=200).map(at).collect::<Vec<_>>());
    assert_eq!(servers.dials(), 1);
}

/// The same answer would come again, so no new session helps.
#[tokio::test(start_paused = true)]
async fn an_answer_that_is_too_large_costs_no_new_session() {
    let flood = format!("* OK {}\r\n", "x".repeat(1_000_000)).repeat(17);
    let done = "{tag} OK done\r\n";
    let steps = signed_in([
        cmd("LIST", &format!("* LIST () \"/\" INBOX\r\n{flood}{done}")),
        examine(2),
        cmd("UID SEARCH ALL", &format!("* SEARCH 5 6\r\n{flood}{done}")),
        examine(2),
        search(" 5 6"),
        cmd(
            "UID FETCH 5:6 ",
            &format!("{}{}{flood}{done}", line(1, 5), line(2, 6)),
        ),
        cmd("UID FETCH 5 ", &format!("{}{done}", line(1, 5))),
        cmd("UID FETCH 6 ", &format!("{}{flood}{done}", line(2, 6))),
    ]);
    let servers = Servers::new(vec![steps]);
    let source = servers.open().await.unwrap();
    let too_big = |error: &MailError| check(error, "imap:too-big", ErrorClass::Rejected);
    check(
        &source.list_folders().await.unwrap_err(),
        "imap:folder-list-too-big",
        ErrorClass::Fatal,
    );
    let found = list(&*source).await;
    assert_eq!(found.len(), 1);
    too_big(found[0].as_ref().unwrap_err());

    let found = list(&*source).await;
    assert_eq!(found.len(), 2);
    assert_eq!(meta(&found[0]).at, at(5));
    let Ok(ListItem::Unreadable { at: which, error }) = &found[1] else {
        panic!("{:?}", found[1])
    };
    assert_eq!(which, &at(6));
    too_big(error);
    assert_eq!(servers.dials(), 1);
}

/// Many short words take far more memory than they are long, so only a literal may be large.
#[tokio::test]
async fn only_the_body_itself_may_be_large() {
    let words = "a ".repeat(600_000);
    let flags = format!("* FLAGS ({words}a)\r\n");
    check(
        &sign_in(&format!("{flags}{{tag}} OK done\r\n")).await,
        "imap:protocol-error",
        ErrorClass::Unavailable,
    );
    for lines in [
        flags.clone(),
        format!("* 1 FETCH (UID 5 FLAGS ({words}a) BODY[] {{2}}\r\nhi)\r\n"),
        // Behind a literal, and in many lines.
        format!("* 1 FETCH (UID 5 BODY[] {{2}}\r\nhi FLAGS ({words}a))\r\n"),
        "* OK a a a a a a a a\r\n".repeat(60_000),
    ] {
        let error = fetch(&format!("{lines}{{tag}} OK done\r\n")).await;
        check(&error, "imap:protocol-error", TRANSIENT);
    }

    let body = "x {9}\r\n".repeat(300_000);
    let answer = format!(
        "* 1 FETCH (UID 5 FLAGS () BODY[] {{{}}}\r\n{body})\r\n{{tag}} OK done\r\n",
        body.len()
    );
    let steps = signed_in([
        examine(1),
        cmd("UID FETCH 5 ", &answer),
        cmd("UID FETCH 5 ", &answer),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    for _ in 0..2 {
        assert_eq!(read(&*source, 5).await.unwrap().raw.0.len(), body.len());
    }
}

fn endpoint(port: u16, tls: ImapTls) -> Endpoint {
    Endpoint {
        spec: ConnectionSpec::Imap {
            host: "localhost".into(),
            port,
            tls,
            account: None,
        },
        credential: Credential {
            auth: AuthMethod::ImapBasic,
            secret: SecretString::from("x"),
        },
        mailbox: Account::parse("user@old.example.com").unwrap(),
    }
}

fn settings(port: u16) -> ImapSettings {
    ImapSettings {
        allowed_private_hosts: vec!["localhost".into()],
        allowed_ports: vec![port],
        extra_ca_file: None,
    }
}

#[tokio::test]
async fn mail_new_7_a_server_that_cannot_be_reached_or_trusted() {
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let nobody = imap::open(
        &endpoint(closed, ImapTls::Implicit),
        &settings(closed),
        pacer(),
    )
    .await;
    check(
        &nobody.err().unwrap(),
        "imap:connect-failed",
        ErrorClass::Unavailable,
    );

    // The authority of the fake server is not in the settings.
    let fake = FakeImap::start('/').await;
    for (port, tls) in [
        (fake.port(), ImapTls::Implicit),
        (fake.starttls_port(), ImapTls::StartTls),
    ] {
        let stranger = imap::open(&endpoint(port, tls), &settings(port), pacer()).await;
        check(
            &stranger.err().unwrap(),
            "imap:tls-handshake-failed",
            ErrorClass::Fatal,
        );
    }
    assert_eq!(fake.commands(), ["STARTTLS"]);
}

#[tokio::test]
async fn bytes_before_the_starttls_handshake_end_the_session() {
    for answer in [
        "{tag} OK begin\r\n* OK [CAPABILITY IMAP4rev1 AUTH=PLAIN] hello\r\n",
        "{tag} NO not here\r\n",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await.unwrap();
            tcp.write_all(b"* OK [CAPABILITY IMAP4rev1 STARTTLS] hi\r\n")
                .await
                .unwrap();
            let mut seen = vec![0; 1024];
            let n = tcp.read(&mut seen).await.unwrap();
            let tag = String::from_utf8_lossy(&seen[..n]);
            let tag = tag.split(' ').next().unwrap();
            tcp.write_all(answer.replace("{tag}", tag).as_bytes())
                .await
                .unwrap();
            seen.truncate(n);
            tcp.read_to_end(&mut seen).await.unwrap();
            String::from_utf8(seen).unwrap()
        });
        let result = imap::open(&endpoint(port, ImapTls::StartTls), &settings(port), pacer()).await;
        check(
            &result.err().unwrap(),
            "imap:tls-handshake-failed",
            ErrorClass::Fatal,
        );
        let seen = server.await.unwrap();
        assert!(seen.ends_with(" STARTTLS\r\n"), "{seen}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_failed_command_is_never_an_empty_folder() {
    let failing = |answer: &str| signed_in([examine(3), cmd("UID SEARCH", answer)]);
    for (answer, code, class, dials) in [
        ("{tag} NO x\r\n", "imap:command-no", ErrorClass::Rejected, 1),
        ("* BYE x\r\n", "imap:connection-lost", TRANSIENT, 4),
        ("", "imap:connection-lost", TRANSIENT, 4),
        // Numbers that are none.
        (
            "* SEARCH 5 6 99999999999\r\n{tag} OK done\r\n",
            "imap:protocol-error",
            TRANSIENT,
            4,
        ),
    ] {
        let servers = Servers::new((0..4).map(|_| failing(answer)).collect());
        let source = servers.open().await.unwrap();
        let found = list(&*source).await;
        assert_eq!(found.len(), 1, "{answer}");
        check(found[0].as_ref().unwrap_err(), code, class);
        assert_eq!(servers.dials(), dials, "{answer}");
    }

    // Fewer numbers than messages, twice.
    for answer in [
        "* SEARCH 5 6 9\r\n",
        "* SEARCH 5 6 9 9 9\r\n",
        "* SEARCH\r\n",
        "",
    ] {
        let short = || cmd("UID SEARCH ALL", &format!("{answer}{{tag}} OK done\r\n"));
        let steps = signed_in([examine(5), short(), short()]);
        let source = Servers::new(vec![steps]).open().await.unwrap();
        let found = list(&*source).await;
        assert_eq!(found.len(), 1);
        check(
            found[0].as_ref().unwrap_err(),
            "imap:short-listing",
            TRANSIENT,
        );
    }

    // No number of messages, or no UIDVALIDITY: the folder cannot be checked.
    for answer in [
        "* OK [UIDVALIDITY 7] v\r\n{tag} OK done\r\n",
        "* 5 EXISTS\r\n{tag} OK done\r\n",
    ] {
        let scripts = (0..4).map(|_| signed_in([cmd("EXAMINE", answer)]));
        let source = Servers::new(scripts.collect()).open().await.unwrap();
        let found = list(&*source).await;
        assert_eq!(found.len(), 1);
        check(
            found[0].as_ref().unwrap_err(),
            "imap:protocol-error",
            TRANSIENT,
        );
    }
}

/// A window has no number to compare with, so an answer without the SEARCH line counts as none.
#[tokio::test(start_paused = true)]
async fn a_search_without_its_line_is_no_empty_answer() {
    let query = ListQuery {
        window: emaigrator_core::Window {
            since: Some(time::macros::datetime!(2026-01-10 00:00 UTC)),
            before: None,
        },
        attachments: false,
    };
    let silent = || cmd("UID SEARCH SINCE", "{tag} OK done\r\n");
    let steps = signed_in([examine(5), silent(), silent()]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let folder = inbox();
    let found: Vec<_> = source.list_messages(&folder, query).collect().await;
    assert_eq!(found.len(), 1);
    check(
        found[0].as_ref().unwrap_err(),
        "imap:short-listing",
        TRANSIENT,
    );

    let none = cmd("UID SEARCH SINCE", "* SEARCH\r\n{tag} OK done\r\n");
    let steps = signed_in([examine(5), none]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let found: Vec<_> = source.list_messages(&folder, query).collect().await;
    assert_eq!(
        found,
        [] as [std::result::Result<emaigrator_core::ListItem, emaigrator_core::MailError>; 0]
    );
}

#[tokio::test(start_paused = true)]
async fn a_search_answer_in_several_lines_is_one_answer() {
    let answer = "* SEARCH 9 5\r\n* SEARCH 6\r\n* 2 EXPUNGE\r\n{tag} OK done\r\n";
    let lines = [line(1, 5), line(2, 6), line(3, 9)].concat();
    let steps = signed_in([
        // One of four was deleted in the meantime.
        examine(4),
        cmd("UID SEARCH ALL", answer),
        cmd("UID FETCH 5:6,9 ", &format!("{lines}{{tag}} OK done\r\n")),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let found = list(&*source).await;
    let refs: Vec<_> = found.iter().map(|item| meta(item).at.clone()).collect();
    assert_eq!(refs, [at(5), at(6), at(9)]);
}

fn lines(uids: std::ops::RangeInclusive<u32>) -> String {
    let mut out = uids.map(|uid| line(uid - 100, uid)).collect::<String>();
    out.push_str("{tag} OK done\r\n");
    out
}

fn all_uids() -> Step {
    let uids = (101..=550).fold(String::new(), |mut all, uid| {
        let _ = write!(all, " {uid}");
        all
    });
    search(&uids)
}

#[tokio::test(start_paused = true)]
async fn a_lost_session_goes_on_after_the_last_uid() {
    let servers = Servers::new(vec![
        signed_in([
            examine(450),
            all_uids(),
            cmd("UID FETCH 101:300 ", &lines(101..=300)),
        ]),
        signed_in([
            examine(450),
            cmd("UID FETCH 301:500 ", &lines(301..=500)),
            cmd("UID FETCH 501:550 ", &lines(501..=550)),
        ]),
    ]);
    let source = servers.open().await.unwrap();
    let found = list(&*source).await;
    let ids: Vec<_> = found
        .iter()
        .map(|item| meta(item).message_id.clone().unwrap())
        .collect();
    let expected: Vec<_> = (101..=550)
        .map(|uid| format!("{uid}@example.com"))
        .collect();
    assert_eq!(ids, expected);
    assert_eq!(servers.dials(), 2);

    // Four times in a row: the first session and three more.
    let first = signed_in([
        examine(450),
        all_uids(),
        cmd("UID FETCH 101:300 ", &lines(101..=300)),
    ]);
    let mut scripts = vec![first];
    scripts.extend((0..4).map(|_| signed_in([examine(450)])));
    let servers = Servers::new(scripts);
    let source = servers.open().await.unwrap();
    let start = Instant::now();
    let found = list(&*source).await;
    assert_eq!(found.len(), 201);
    check(
        found[200].as_ref().unwrap_err(),
        "imap:connection-lost",
        TRANSIENT,
    );
    assert_eq!(servers.dials(), 4);
    // 1, 2 and 4 seconds.
    assert_eq!(start.elapsed().as_secs(), 7);
}

#[tokio::test(start_paused = true)]
async fn a_folder_renumbered_in_the_middle_ends_the_listing() {
    let other = "* 450 EXISTS\r\n* OK [UIDVALIDITY 8] v\r\n{tag} OK done\r\n";
    let source = Servers::new(vec![
        signed_in([
            examine(450),
            all_uids(),
            cmd("UID FETCH 101:300 ", &lines(101..=300)),
        ]),
        signed_in([cmd("EXAMINE INBOX", other)]),
    ])
    .open()
    .await
    .unwrap();
    let found = list(&*source).await;
    assert_eq!(found.len(), 201);
    check(
        found[200].as_ref().unwrap_err(),
        "imap:uidvalidity-changed",
        TRANSIENT,
    );
}

/// The line of message `uid` with an envelope that has too few fields.
fn broken(seq: u32, uid: u32) -> String {
    format!(
        "* {seq} FETCH (UID {uid} FLAGS (\\Flagged) INTERNALDATE \"05-Jan-2026 10:00:00 +0000\" \
         RFC822.SIZE 10 ENVELOPE (NIL \"hunter2\"))\r\n"
    )
}

#[tokio::test(start_paused = true)]
async fn a_broken_envelope_gives_one_item_and_the_stream_goes_on() {
    let set = [line(1, 5), broken(2, 6), line(3, 9)].concat() + "{tag} OK done\r\n";
    let header = "Subject: =?utf-8?Q?Gr=C3=BC=C3=9Fe?=\r\nMessage-ID:\r\n <Long@x.example>\r\n\r\n";
    let good = format!(
        "* 2 FETCH (UID 6 BODY[HEADER] {{{}}}\r\n{header})\r\n{{tag}} OK done\r\n",
        header.len()
    );
    let steps = signed_in([
        examine(3),
        search(" 5 6 9"),
        cmd("UID FETCH 5:6,9 ", &set),
        cmd(
            "UID FETCH 6 (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER])",
            &good,
        ),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let found = list(&*source).await;
    assert_eq!(found.len(), 3);
    let second = meta(&found[1]);
    assert_eq!(second.at, at(6));
    assert_eq!(second.message_id.as_deref(), Some("Long@x.example"));
    assert_eq!(second.identity.as_str(), "mid:long@x.example");
    assert_eq!(second.subject.as_deref(), Some("Grüße"));
    assert!(second.flags.flagged && !second.flags.seen);
    assert_eq!(meta(&found[2]).at, at(9));

    for (answer, code) in [
        ("{tag} NO hunter2\r\n", "imap:command-no"),
        ("{tag} BAD hunter2\r\n", "imap:command-bad"),
        // The line came, but it has two blanks.
        (
            "* 2 FETCH (UID 6  FLAGS ())\r\n{tag} OK done\r\n",
            "imap:protocol-error",
        ),
    ] {
        let steps = signed_in([
            examine(3),
            search(" 5 6 9"),
            cmd("UID FETCH 5:6,9 ", &set),
            cmd(
                "UID FETCH 6 (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER])",
                answer,
            ),
        ]);
        let source = Servers::new(vec![steps]).open().await.unwrap();
        let found = list(&*source).await;
        assert_eq!(found.len(), 3);
        let Ok(ListItem::Unreadable { at: which, error }) = &found[1] else {
            panic!("{:?}", found[1])
        };
        assert_eq!(which, &at(6));
        assert_eq!(error.code.as_str(), code);
        assert_eq!(meta(&found[2]).at, at(9));
    }
}

/// The envelope and the header block give one key, also when the server leaves the line break inside
/// the id.
#[tokio::test(start_paused = true)]
async fn a_folded_message_id_gives_one_key_in_both_forms() {
    for id in [
        "<a\r\n b@x.example>",
        "<a\r\n\tb@x.example>",
        "<a\tb@x.example>",
    ] {
        let envelope = format!(
            "* 1 FETCH (UID 5 FLAGS () INTERNALDATE \"05-Jan-2026 10:00:00 +0000\" RFC822.SIZE 10 \
             ENVELOPE (NIL NIL NIL NIL NIL NIL NIL NIL NIL {{{}}}\r\n{id}))\r\n",
            id.len()
        );
        let set = [envelope, broken(2, 6)].concat() + "{tag} OK done\r\n";
        let header = format!("Message-ID: {id}\r\n\r\n");
        let alone = format!(
            "* 2 FETCH (UID 6 BODY[HEADER] {{{}}}\r\n{header})\r\n{{tag}} OK done\r\n",
            header.len()
        );
        let steps = signed_in([
            examine(2),
            search(" 5 6"),
            cmd("UID FETCH 5:6 ", &set),
            cmd(ALONE, &alone),
        ]);
        let source = Servers::new(vec![steps]).open().await.unwrap();
        let found = list(&*source).await;
        let keys: Vec<_> = found.iter().map(|m| meta(m).identity.as_str()).collect();
        assert_eq!(keys, ["mid:a b@x.example"; 2], "{id:?}");
    }
}

const ALONE: &str = "UID FETCH 6 (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER])";

/// Asked for alone, the message has no line. Only the search can say that it was deleted.
#[tokio::test(start_paused = true)]
async fn a_message_is_left_out_only_when_the_search_says_so() {
    let set = [line(1, 5), broken(2, 6), line(3, 9)].concat() + "{tag} OK done\r\n";
    for (answer, there) in [
        ("* SEARCH 6\r\n{tag} OK done\r\n", true),
        ("{tag} OK done\r\n", true),
        ("{tag} NO hunter2\r\n", true),
        ("* SEARCH\r\n{tag} OK done\r\n", false),
    ] {
        let (log, _guard) = Log::start();
        let steps = signed_in([
            examine(3),
            search(" 5 6 9"),
            cmd("UID FETCH 5:6,9 ", &set),
            cmd(ALONE, "{tag} OK done\r\n"),
            cmd("UID SEARCH UID 6\r", answer),
        ]);
        let source = Servers::new(vec![steps]).open().await.unwrap();
        let mut found = list(&*source).await;
        if there {
            assert_eq!(found.len(), 3, "{answer}");
            unreadable(&found.remove(1), 6);
        }
        let refs: Vec<_> = found.iter().map(|item| meta(item).at.clone()).collect();
        assert_eq!(refs, [at(5), at(9)]);
        let vanished = log
            .text()
            .lines()
            .any(|l| l.contains("INFO") && l.contains("gone=1"));
        assert_eq!(vanished, !there);
    }
}

/// The line of UID 6 cannot be read, and the search says only `OK`.
#[tokio::test(start_paused = true)]
async fn a_search_without_its_line_makes_no_message_vanish() {
    let odd = line(2, 6).replace("FLAGS", " FLAGS");
    let set = [line(1, 5), odd.clone(), line(3, 9)].concat() + "{tag} OK done\r\n";
    for answer in ["{tag} OK done\r\n", "{tag} NO x\r\n", "{tag} BAD x\r\n"] {
        let steps = signed_in([
            examine(3),
            search(" 5 6 9"),
            cmd("UID FETCH 5:6,9 ", &set),
            cmd("UID SEARCH UID 6\r", answer),
            cmd(ALONE, &format!("{odd}{{tag}} OK done\r\n")),
        ]);
        let source = Servers::new(vec![steps]).open().await.unwrap();
        let found = list(&*source).await;
        assert_eq!(found.len(), 3, "{answer}");
        assert_eq!(meta(&found[0]).at, at(5));
        unreadable(&found[1], 6);
        assert_eq!(meta(&found[2]).at, at(9));
    }
}

/// The message is there, and nobody knows what is wrong with it.
#[track_caller]
fn unreadable(item: &Result<ListItem, MailError>, uid: u32) {
    let Ok(ListItem::Unreadable { at: which, error }) = item else {
        panic!("{item:?}")
    };
    assert_eq!(which, &at(uid));
    check(error, "imap:protocol-error", TRANSIENT);
}

/// A line with a damaged word may be the one that names the message.
#[tokio::test(start_paused = true)]
async fn a_damaged_search_line_makes_no_message_vanish() {
    let begin = |answer: &str| [examine(2), cmd("UID FETCH 5:6 ", &(line(1, 5) + answer))];
    for word in ["SE?RCH", "SEA RCH", "SEARC", "?"] {
        let mut first = signed_in(begin("{tag} OK done\r\n"));
        first.insert(2, search(" 5 6"));
        let half = format!("* SEARCH\r\n* {word} 6\r\n{{tag}} OK done\r\n");
        first.push(cmd("UID SEARCH UID 6\r", &half));
        let whole = line(2, 6) + "{tag} OK done\r\n";
        let servers = Servers::new(vec![first, signed_in(begin(&whole))]);
        let found = list(&*servers.open().await.unwrap()).await;
        let refs: Vec<_> = found.iter().map(|item| meta(item).at.clone()).collect();
        assert_eq!(refs, [at(5), at(6)], "{word}");
    }
}

/// A name that holds no mail takes no path away from a folder that does.
#[tokio::test(start_paused = true)]
async fn a_folder_with_mail_goes_before_a_name_without() {
    let lines: [&[u8]; 8] = [
        b"* LIST () \"/\" INBOX",
        // One name, and one of its lines says that it can be opened.
        b"* LIST (\\Noselect) \"/\" A",
        b"* LIST () \"/\" A",
        // `/b` comes first in the order of the bytes.
        b"* LIST (\\Noselect \\Sent) \"/\" /b",
        b"* LIST () \"/\" b",
        // Two names without mail, and no other folder has their path.
        b"* LIST (\\Noselect) \"/\" c/",
        b"* LIST (\\Noselect) \"/\" c",
        b"* LIST () \"/\" Sent",
    ];
    let mut backwards = lines;
    backwards.reverse();
    for lines in [lines, backwards] {
        let folders = folders(&lines, 4).await;
        let mut found: Vec<_> = folders
            .iter()
            .map(|f| (f.path.0.join("|"), f.native.as_str(), f.selectable, f.role))
            .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        let none = FolderRole::None;
        assert_eq!(
            found,
            [
                ("A".to_owned(), "A", true, none),
                ("INBOX".to_owned(), "INBOX", true, FolderRole::Inbox),
                ("Sent".to_owned(), "Sent", true, FolderRole::Sent),
                ("b".to_owned(), "b", true, none),
                ("c".to_owned(), "c", false, none),
                ("c (2)".to_owned(), "c/", false, none),
            ]
        );
    }
}

/// The name in a damaged line is a guess. The folder that really has this name keeps its mail and
/// its path, and the damaged line stays a folder of its own.
#[tokio::test(start_paused = true)]
async fn a_damaged_folder_line_changes_no_other_folder() {
    let mail = &b"* LIST () \"/\" Mail"[..];
    for odd in [
        &b"* LIST () \"/\" \"Mail\" of Ann\""[..],
        b"* LIST () \"/\" {4}\r\nMail2025",
    ] {
        for lines in [[mail, odd], [odd, mail]] {
            let (log, _guard) = Log::start();
            let mut answer = lines.join(&b"\r\n"[..]);
            answer.extend_from_slice(b"\r\n{tag} OK done\r\n");
            let steps = signed_in([
                Step::Cmd("LIST", answer),
                cmd(
                    "STATUS Mail ",
                    "* STATUS Mail (MESSAGES 1)\r\n{tag} OK done\r\n",
                ),
                cmd(
                    "EXAMINE Mail\r",
                    "* 1 EXISTS\r\n* OK [UIDVALIDITY 7] v\r\n{tag} OK done\r\n",
                ),
                search(" 5"),
                cmd("UID FETCH 5 ", &(line(1, 5) + "{tag} OK done\r\n")),
            ]);
            let source = Servers::new(vec![steps]).open().await.unwrap();
            let folders = source.list_folders().await.unwrap();
            assert_eq!(folders.len(), 2);
            let find = |path: &str| folders.iter().find(|f| f.path.0 == [path]).unwrap();
            let (good, bad) = (find("Mail"), find("Mail (2)"));
            assert_eq!((good.native.as_str(), good.count), ("Mail", Some(1)));
            let found: Vec<_> = source.list_messages(good, LIST).collect().await;
            assert_eq!(meta(&found[0]).at, at(5));
            rejected(&*source, bad).await;
            assert!(log.text().contains("folders=1"), "{}", log.text());
        }
    }
}

/// The server has nothing under such a name. Its answer would mean that the folder is empty.
#[tokio::test(start_paused = true)]
async fn a_damaged_folder_line_opens_no_name_without_mail() {
    let name = &b"* LIST (\\Noselect) \"/\" \"a\""[..];
    // It has the same path, and the guess `a` comes before it in the order of the bytes.
    let longer = b"* LIST (\\Noselect) \"/\" a/";
    let odd = b"* LIST () \"/\" \"a\" b\"";
    // Two damaged lines with one guess are two folders.
    let more = b"* LIST () \"/\" \"a\" c\"";
    for lines in [
        [name, odd, more],
        [more, odd, name],
        [longer, odd, more],
        [more, odd, longer],
    ] {
        // No STATUS and no EXAMINE: the script has no step for them.
        let mut answer = lines.join(&b"\r\n"[..]);
        answer.extend_from_slice(b"\r\n{tag} OK done\r\n");
        let source = Servers::new(vec![signed_in([Step::Cmd("LIST", answer)])]);
        let source = source.open().await.unwrap();
        let folders = source.list_folders().await.unwrap();
        let mut found: Vec<_> = folders
            .iter()
            .map(|f| (f.path.0.join("|"), f.selectable, f.native.contains(" b")))
            .collect();
        found.sort_unstable();
        assert_eq!(
            found,
            [
                ("a".to_owned(), false, false),
                ("a (2)".to_owned(), true, true),
                ("a (3)".to_owned(), true, false),
            ]
        );
        for folder in folders.iter().filter(|f| f.selectable) {
            rejected(&*source, folder).await;
        }
    }
}

async fn rejected(source: &dyn MailSource, folder: &Folder) {
    let found: Vec<_> = source.list_messages(folder, LIST).collect().await;
    assert_eq!(found.len(), 1);
    check(
        found[0].as_ref().unwrap_err(),
        "imap:command-no",
        ErrorClass::Rejected,
    );
}

/// `/INBOX` comes first in the order of the bytes.
#[tokio::test(start_paused = true)]
async fn the_inbox_keeps_its_path() {
    let lines: [&[u8]; 2] = [b"* LIST () \"/\" INBOX", b"* LIST () \"/\" /INBOX"];
    for lines in [lines, [lines[1], lines[0]]] {
        let folders = folders(&lines, 2).await;
        let found: Vec<_> = folders
            .iter()
            .map(|f| (f.path.0.join("|"), f.native.as_str(), f.role))
            .collect();
        assert_eq!(
            found,
            [
                ("INBOX".to_owned(), "INBOX", FolderRole::Inbox),
                ("INBOX (2)".to_owned(), "/INBOX", FolderRole::None),
            ]
        );
    }
}

/// It cannot be read either, but it is clearly about something else.
#[tokio::test(start_paused = true)]
async fn an_odd_line_of_another_kind_disturbs_nothing() {
    let odd = "* 1 FETCH (X-A foo)\r\n* STATUS x (X-A foo)\r\n* flags x\r\n";
    let done = "{tag} OK done\r\n";
    let steps = signed_in([
        cmd("LIST", &format!("{odd}* LIST () \"/\" INBOX\r\n{done}")),
        cmd(
            "STATUS INBOX ",
            &format!("* STATUS INBOX (MESSAGES 1)\r\n{done}"),
        ),
        examine(1),
        cmd("UID SEARCH ALL", &format!("{odd}* SEARCH 5\r\n{done}")),
        cmd("UID FETCH 5 ", &format!("{}{done}", line(1, 5))),
    ]);
    let servers = Servers::new(vec![steps]);
    let source = servers.open().await.unwrap();
    assert_eq!(source.list_folders().await.unwrap().len(), 1);
    assert_eq!(meta(&list(&*source).await[0]).at, at(5));
    assert_eq!(servers.dials(), 1);
}

/// A server may say something between two commands, and the read of the last answer brings it.
#[tokio::test(start_paused = true)]
async fn what_came_too_early_is_read_with_the_next_answer() {
    let steps = signed_in([
        examine(1),
        cmd(
            "UID SEARCH ALL",
            "* SEARCH 5\r\n{tag} OK done\r\n* OK still here\r\n* 1 EXI",
        ),
        cmd(
            "UID FETCH 5 ",
            &format!("STS\r\n{}{{tag}} OK done\r\n", line(1, 5)),
        ),
    ]);
    let servers = Servers::new(vec![steps]);
    let found = list(&*servers.open().await.unwrap()).await;
    assert_eq!(found.len(), 1);
    assert_eq!(meta(&found[0]).at, at(5));
    assert_eq!(servers.dials(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_cannot_be_read_is_never_gone() {
    for line in [
        // A length that is one too small or one too large.
        "* 1 FETCH (UID 5 FLAGS () BODY[] {1}\r\nhi)",
        "* 1 FETCH (UID 5 FLAGS () BODY[] {3}\r\nhi)",
        // Blanks where none belong.
        "* 1 FETCH (UID 5  FLAGS () BODY[] {2}\r\nhi)",
        "* 1 FETCH (UID 5 FLAGS () BODY[] {2}\r\nhi )",
        "* 1 FETCH (UID 5 FLAGS () BODY[] {2}\r\nhi) ",
        // Items that nobody knows.
        "* 1 FETCH (UID 5 FLAGS () X-A foo BODY[] {2}\r\nhi)",
        "* 1 FETCH (UID 5 FLAGS () X-A -1 BODY[] {2}\r\nhi)",
        // No word that says whose line it is.
        "* 1 FETCH (UI? 5 FLAGS () BODY[] {2}\r\nhi)",
        "* 1 FETCH (UID x FLAGS () BODY[] {2}\r\nhi)",
        "* 1 FETCH (FLAGS () BODY[] {2}\r\nhi)",
        "* 1 FETCH (UID x FLAGS () BODY[] {3}\r\na\0b)",
        "* 1 FE?CH (UID 5 FLAGS () BODY[] {2}\r\nhi)",
        // A NUL byte where the length is no use.
        "* 1 FETCH (UID 5 FLAGS () BODY[] {2}\r\na\0b)",
        "* 1 FETCH (UID 5 FLAGS () BODY[] \"a\0b\")",
        // No message has 0 bytes.
        "* 1 FETCH (UID 5 FLAGS () BODY[] {0}\r\n)",
        "* 1 FETCH (UID 5 FLAGS () BODY[] \"\")",
    ] {
        let error = fetch(&format!("{line}\r\n{{tag}} OK done\r\n")).await;
        check(&error, "imap:protocol-error", TRANSIENT);
    }
}

/// The bytes are in the first answer. A second one could be about another message.
#[tokio::test(start_paused = true)]
async fn a_body_with_a_nul_byte_is_read_with_one_command() {
    let answer = "* 2 FETCH (UID 9 FLAGS () X-GM-LABELS ({3}\r\nx\0y))\r\n\
                  * 1 FETCH (UID 5 FLAGS (\\Seen) BODY[] {5}\r\na\0)\r\n)\r\n{tag} OK done\r\n";
    let steps = signed_in([
        examine(2),
        cmd("UID FETCH 5 (UID FLAGS BODY.PEEK[])", answer),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let opened = read(&*source, 5).await.unwrap();
    assert_eq!(&opened.raw.0[..], b"a\0)\r\n");
    assert!(opened.flags.seen);
}

/// A body that nobody can parse has no known list of files, not an empty one.
#[tokio::test(start_paused = true)]
async fn the_files_of_a_body_that_cannot_be_parsed_are_unknown() {
    let set = line(1, 5) + "{tag} OK done\r\n";
    let empty = "* 1 FETCH (UID 5 FLAGS () BODY[] {0}\r\n)\r\n{tag} OK done\r\n";
    let steps = signed_in([
        examine(1),
        search(" 5"),
        cmd("BODYSTRUCTURE)", &set),
        cmd("UID FETCH 5 (UID FLAGS BODY.PEEK[])", empty),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let query = ListQuery {
        attachments: true,
        ..LIST
    };
    let folder = inbox();
    let found: Vec<_> = source.list_messages(&folder, query).collect().await;
    assert_eq!(meta(&found[0]).attachments, Attachments::Unknown);
}

/// One line a minute is no answer. A body may take an hour, a sign-in and a search may not.
#[tokio::test(start_paused = true)]
async fn a_server_that_trickles_holds_nobody_for_hours() {
    let trickle = |pause: u64, lines: usize| {
        let (client, mut server) = tokio::io::duplex(1024);
        tokio::spawn(async move {
            let mut io = tokio::io::BufReader::new(&mut server);
            for word in GREETING.split_inclusive(' ') {
                tokio::time::sleep(Duration::from_secs(pause)).await;
                io.write_all(word.as_bytes()).await.unwrap();
            }
            for answer in ["{tag} OK in\r\n"; 9].iter().take(lines) {
                let mut line = String::new();
                tokio::io::AsyncBufReadExt::read_line(&mut io, &mut line)
                    .await
                    .unwrap();
                let answer = answer.replace("{tag}", line.split(' ').next().unwrap());
                io.write_all(answer.as_bytes()).await.unwrap();
            }
            while io.write_all(b"* OK wait\r\n").await.is_ok() {
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
        client
    };
    // The greeting alone takes 280 seconds. The five minutes are for the whole sign-in.
    for pause in [0, 40] {
        let start = Instant::now();
        let error = Servers::over([trickle(pause, 0)].into()).open().await;
        check(
            &error.err().unwrap(),
            "imap:timeout",
            ErrorClass::Unavailable,
        );
        assert!((300..310).contains(&start.elapsed().as_secs()));
    }

    let source = Servers::over([trickle(0, 1)].into()).open().await.unwrap();
    let start = Instant::now();
    check(
        &source.list_folders().await.unwrap_err(),
        "imap:timeout",
        TRANSIENT,
    );
    assert!((300..310).contains(&start.elapsed().as_secs()));
}

/// The count is only a hint, so one lost session costs only the count of that folder.
#[tokio::test(start_paused = true)]
async fn a_status_that_ends_the_connection_costs_one_count() {
    let names = "* LIST () \"/\" INBOX\r\n* LIST () \"/\" a\r\n* LIST () \"/\" b\r\n* LIST () \"/\" c\r\n{tag} OK done\r\n";
    let count = |want| cmd(want, "* STATUS x (MESSAGES 1)\r\n{tag} OK done\r\n");
    let first = || {
        signed_in([
            cmd("LIST", names),
            count("STATUS INBOX "),
            cmd("STATUS a ", ""),
        ])
    };

    let (log, _guard) = Log::start();
    let refused = cmd("STATUS b ", "{tag} NO [NOPERM] hunter2\r\n");
    let servers = Servers::new(vec![first(), signed_in([refused, count("STATUS c ")])]);
    let folders = servers.open().await.unwrap().list_folders().await.unwrap();
    let counts: Vec<_> = folders.iter().map(|folder| folder.count).collect();
    assert_eq!(counts, [Some(1), None, None, Some(1)]);
    assert_eq!(servers.dials(), 2);
    let log = log.text();
    let warned = |code| log.lines().any(|l| l.contains("WARN") && l.contains(code));
    assert!(
        warned("imap:connection-lost") && warned("imap:command-no"),
        "{log}"
    );
    assert!(!log.contains("hunter2"));

    let servers = Servers::new(vec![first(), signed_in([cmd("STATUS b ", "")])]);
    let error = servers.open().await.unwrap().list_folders().await;
    check(&error.unwrap_err(), "imap:connection-lost", TRANSIENT);
    assert_eq!(servers.dials(), 2);
}

/// What `LIST` answers with these lines, with a count of 1 for each folder that is asked for.
async fn folders(lines: &[&[u8]], asked: usize) -> Vec<Folder> {
    let mut answer = lines.join(&b"\r\n"[..]);
    answer.extend_from_slice(b"\r\n{tag} OK done\r\n");
    let mut steps = signed_in([Step::Cmd("LIST", answer)]);
    steps.extend((0..asked).map(|_| cmd("STATUS", "* STATUS x (MESSAGES 1)\r\n{tag} OK done\r\n")));
    let source = Servers::new(vec![steps]).open().await.unwrap();
    source.list_folders().await.unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_folder_line_that_cannot_be_read_is_a_folder_that_cannot_be_read() {
    for (line, path) in [
        (&b"* LIST () \"/\" \"a\\b\""[..], &["a\\b"][..]),
        (b"* LIST () \"\" a/b", &["a/b"]),
        (b"* LIST () / a/b", &["a/b"]),
        (
            b"* LIST (\\HasNoChildren) \"/\" \"a/b\" (\"X\" (\"y\"))",
            &["a", "b"],
        ),
        (b"* LIST () \"/\" a//b ", &["a", "b"]),
        (
            b"* LIST () \"\\\\\" \"a\\\\Gr\xfcn\"",
            &["a", "Gr\u{fffd}n"],
        ),
        (b"* LIST () \".\" \"Gr&APw-n.x\" ", &["Gr\u{fc}n", "x"]),
        (b"* LIST () \"/\" {4}\r\nGr\xfcn ", &["Gr\u{fffd}n"]),
        (b"* LIST () \"/\" \"a\0b\"", &["a\u{fffd}b"]),
        (b"* LIST () \"/\" / ", &["/"]),
        (b"* LI?T () \"/\" Sent", &["Sent"]),
        (b"* LIST() \"/\" Sent", &["Sent"]),
        (b"* LI ST () \"/\" Sent", &["Sent"]),
        (b"*  LIST () \"/\" Sent", &["Sent"]),
    ] {
        let (log, _guard) = Log::start();
        let lines = [b"* LIST () \"/\" INBOX", line, b"* LIST () \"/\" z"];
        let mut answer = lines.join(&b"\r\n"[..]);
        answer.extend_from_slice(b"\r\n{tag} OK done\r\n");
        let count = || cmd("STATUS", "* STATUS x (MESSAGES 1)\r\n{tag} OK done\r\n");
        // Two counts, and no EXAMINE: the server would call the folder missing.
        let steps = signed_in([Step::Cmd("LIST", answer), count(), count()]);
        let source = Servers::new(vec![steps]).open().await.unwrap();
        let folders = source.list_folders().await.unwrap();
        assert_eq!(folders.len(), 3);
        let odd = folders.iter().find(|f| f.count.is_none()).unwrap();
        assert_eq!(odd.path.0, path);
        assert!(odd.selectable && odd.role == FolderRole::None);
        let found: Vec<_> = source.list_messages(odd, LIST).collect().await;
        assert_eq!(found.len(), 1);
        check(
            found[0].as_ref().unwrap_err(),
            "imap:command-no",
            ErrorClass::Rejected,
        );
        let log = log.text();
        let warned: Vec<_> = log.lines().filter(|l| l.contains("WARN")).collect();
        assert_eq!(warned.len(), 1, "{log}");
        assert!(warned[0].contains("folders=1"), "{log}");
    }

    // Not even a name. Two lines in one are two folders, and one of them would be missing.
    for line in [
        &b"* LIST () \"/\""[..],
        b"* LIST () \"/\" \"\" ",
        b"* LIST ( \"/\" a",
        b"* ?",
        b"* LIST () \"/\" a\r* LIST () \"/\" b",
        b"* LIST () \"/\" {28}\r\na\r\n* LIST () \"/\" longer-name",
    ] {
        let mut answer = line.to_vec();
        answer.extend_from_slice(b"\r\n{tag} OK done\r\n");
        let source = Servers::new(vec![signed_in([Step::Cmd("LIST", answer)])]);
        let error = source.open().await.unwrap().list_folders().await;
        check(
            &error.unwrap_err(),
            "imap:folder-list-unreadable",
            ErrorClass::Fatal,
        );
    }
}

#[tokio::test(start_paused = true)]
async fn two_folders_never_have_one_path_and_none_is_lost() {
    let lines: [&[u8]; 8] = [
        b"* LIST () \"/\" INBOX",
        b"* LIST () \"/\" {8}\r\nEntw\xfcrfe",
        b"* LIST () \"/\" {8}\r\nEntw\xe4rfe",
        b"* LIST () \"/\" a//b",
        b"* LIST () \"/\" a/b",
        b"* LIST () \"/\" \"a/b (2)\"",
        b"* LIST () \"/\" a/b/",
        b"* LIST () \"/\" z",
    ];
    let mut backwards = lines;
    backwards.reverse();
    for lines in [lines, backwards] {
        let folders = folders(&lines, 6).await;
        let mut paths: Vec<_> = folders
            .iter()
            .filter(|f| !f.native.starts_with('\u{fffd}'))
            .map(|f| (f.native.as_str(), f.path.0.join("|")))
            .collect();
        paths.sort_unstable();
        let expected = [
            ("INBOX", "INBOX"),
            ("a//b", "a|b"),
            ("a/b", "a|b (3)"),
            ("a/b (2)", "a|b (2)"),
            ("a/b/", "a|b (4)"),
            ("z", "z"),
        ];
        assert_eq!(
            paths,
            expected.map(|(native, path)| (native, path.to_owned()))
        );
        let mut odd: Vec<_> = folders
            .iter()
            .filter(|f| f.native.starts_with('\u{fffd}'))
            .map(|f| (f.path.0.join("|"), f.native.contains("xe4")))
            .collect();
        odd.sort_unstable();
        let name = "Entw\u{fffd}rfe";
        assert_eq!(
            odd,
            [(name.to_owned(), true), (format!("{name} (2)"), false)]
        );
    }

    // One folder in two lines. What one of them allows counts.
    let folders = folders(
        &[
            b"* LIST (\\Noselect) \"/\" A",
            b"* LIST (\\Sent) \"/\" A",
            b"* LIST () \"/\" A",
        ],
        1,
    )
    .await;
    assert_eq!(folders.len(), 1);
    assert!(folders[0].selectable && folders[0].role == FolderRole::Sent);
}

/// The first message of the set is not listed twice, and the others are not lost.
#[tokio::test(start_paused = true)]
async fn a_session_lost_inside_a_set_goes_on_with_the_message_it_was_at() {
    let set = [line(1, 5), broken(2, 6), line(3, 9)].concat() + "{tag} OK done\r\n";
    let rest = [line(2, 6), line(3, 9)].concat() + "{tag} OK done\r\n";
    let servers = Servers::new(vec![
        signed_in([
            examine(3),
            search(" 5 6 9"),
            cmd("UID FETCH 5:6,9 ", &set),
            cmd(
                "UID FETCH 6 (UID ",
                "* 2 FETCH (UID 6 BODY[HEADER] {50}\r\nMes",
            ),
        ]),
        signed_in([examine(3), cmd("UID FETCH 6,9 ", &rest)]),
    ]);
    let source = servers.open().await.unwrap();
    let found = list(&*source).await;
    let refs: Vec<_> = found.iter().map(|item| meta(item).at.clone()).collect();
    assert_eq!(refs, [at(5), at(6), at(9)]);
}

/// `OK` with a line too few. A message that is still there is listed, one that is gone is not.
#[tokio::test(start_paused = true)]
async fn a_line_that_is_missing_is_asked_for_again() {
    let set = [line(1, 5), line(3, 9)].concat() + "{tag} OK done\r\n";
    let header = "* 2 FETCH (UID 6 FLAGS (\\Seen) INTERNALDATE \"05-Jan-2026 10:00:00 +0000\" \
                  RFC822.SIZE 3 BODY[HEADER] {31}\r\nMessage-ID: <six@example.com>\r\n)\r\n\
                  {tag} OK done\r\n";
    let steps = |still: &str| {
        signed_in([
            examine(4),
            search(" 5 6 7 9"),
            cmd("UID FETCH 5:7,9 ", &set),
            cmd(
                "UID SEARCH UID 6:7\r",
                &format!("* SEARCH{still}\r\n{{tag}} OK done\r\n"),
            ),
            cmd(
                "UID FETCH 6 (UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER])",
                header,
            ),
        ])
    };
    let source = Servers::new(vec![steps(" 6")]).open().await.unwrap();
    let found = list(&*source).await;
    let refs: Vec<_> = found.iter().map(|item| meta(item).at.clone()).collect();
    assert_eq!(refs, [at(5), at(6), at(9)]);
    assert_eq!(
        meta(&found[1]).message_id.as_deref(),
        Some("six@example.com")
    );

    let source = Servers::new(vec![steps("")]).open().await.unwrap();
    let found = list(&*source).await;
    let refs: Vec<_> = found.iter().map(|item| meta(item).at.clone()).collect();
    assert_eq!(refs, [at(5), at(9)]);
}

#[tokio::test(start_paused = true)]
async fn a_broken_bodystructure_is_read_from_the_body() {
    let set = |structure: &str| {
        let line = line(1, 5);
        let line = line.strip_suffix(")\r\n").unwrap();
        format!("{line} {structure})\r\n{{tag}} OK done\r\n")
    };
    let mime = "Content-Type: application/pdf; name=a.pdf\r\n\r\nx";
    let body = format!(
        "* 1 FETCH (UID 5 FLAGS () BODY[] {{{}}}\r\n{mime})\r\n{{tag}} OK done\r\n",
        mime.len()
    );
    let query = ListQuery {
        attachments: true,
        ..LIST
    };
    let folder = inbox();
    for (structure, answer, known) in [
        ("BODYSTRUCTURE (\"text\")", body.as_str(), true),
        ("BODYSTRUCTURE (\"text\")", "{tag} NO x\r\n", false),
        ("MODSEQ (5)", body.as_str(), true),
    ] {
        let steps = signed_in([
            examine(1),
            search(" 5"),
            cmd("BODYSTRUCTURE)", &set(structure)),
            cmd("UID FETCH 5 (UID FLAGS BODY.PEEK[])", answer),
        ]);
        let source = Servers::new(vec![steps]).open().await.unwrap();
        let found: Vec<_> = source.list_messages(&folder, query).collect().await;
        assert_eq!(found.len(), 1);
        match &meta(&found[0]).attachments {
            Attachments::Known(files) => {
                assert!(known);
                assert_eq!(files[0].name.as_deref(), Some("a.pdf"));
            }
            Attachments::Unknown => assert!(!known),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_line_about_another_message_is_not_the_body() {
    let other =
        "* 4 FETCH (FLAGS (\\Answered))\r\n* 5 FETCH (UID 8 FLAGS (\\Draft) BODY[] {2}\r\nno)\r\n";
    let own = "* 1 FETCH (UID 5 FLAGS (\\Seen) BODY[] {2}\r\nhi)\r\n";
    let steps = signed_in([
        examine(4),
        cmd("UID FETCH 5 ", &format!("{other}{own}{{tag}} OK done\r\n")),
        cmd("UID FETCH 5 ", &format!("{other}{{tag}} OK done\r\n")),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let opened = read(&*source, 5).await.unwrap();
    assert_eq!(&opened.raw.0[..], b"hi");
    assert!(opened.flags.seen && !opened.flags.answered && !opened.flags.draft);
    check(
        &read(&*source, 5).await.unwrap_err(),
        "imap:message-gone",
        ErrorClass::Gone,
    );
}

/// The message is there, but something of it is not: neither gone nor copied without it.
#[tokio::test(start_paused = true)]
async fn a_message_without_body_or_flags_is_an_error() {
    for answer in [
        "* 1 FETCH (UID 5 FLAGS () BODY[] NIL)\r\n{tag} OK done\r\n",
        "* 1 FETCH (UID 5 FLAGS ())\r\n{tag} OK done\r\n",
        "* 1 FETCH (UID 5 BODY[] {2}\r\nhi)\r\n{tag} OK done\r\n",
    ] {
        check(&fetch(answer).await, "imap:protocol-error", TRANSIENT);
    }
    // A keyword that IMAP does not allow hides no other flag.
    let odd = "* 1 FETCH (UID 5 FLAGS (\\Seen Gr\u{fc}n \\FLAGGED) BODY[] {2}\r\nhi)\r\n{tag} OK done\r\n";
    let steps = signed_in([examine(1), cmd("UID FETCH 5 ", odd)]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let opened = read(&*source, 5).await.unwrap();
    assert!(opened.flags.seen && opened.flags.flagged && !opened.flags.draft);
}

#[tokio::test(start_paused = true)]
async fn after_throttled_the_next_session_waits() {
    let body = "* 1 FETCH (UID 5 FLAGS () BODY[] {2}\r\nhi)\r\n{tag} OK done\r\n";
    let servers = Servers::new(vec![
        signed_in([
            examine(1),
            cmd("UID FETCH", "{tag} NO [THROTTLED] x\r\n"),
            Step::Hang,
        ]),
        signed_in([examine(1), cmd("UID FETCH", body)]),
    ]);
    let pacer = pacer();
    let source = servers.open_with(pacer.clone(), LIMITS).await.unwrap();
    let start = Instant::now();
    check(
        &read(&*source, 5).await.unwrap_err(),
        "imap:throttled",
        THROTTLED,
    );
    assert!(pacer.blocked_until().is_some());
    read(&*source, 5).await.unwrap();
    assert_eq!(start.elapsed().as_secs(), 10);
    assert_eq!(servers.dials(), 2);
}

#[tokio::test(start_paused = true)]
async fn login_is_used_where_plain_is_not_offered() {
    let steps = vec![
        cmd(
            "LOGIN user@old.example.com ",
            "* CAPABILITY IMAP4rev1\r\n{tag} OK done\r\n",
        ),
        cmd(
            "LIST \"\" \"*\"",
            "* LIST () NIL INBOX\r\n{tag} OK done\r\n",
        ),
        cmd(
            "STATUS INBOX (MESSAGES)",
            "* STATUS INBOX (MESSAGES 4)\r\n{tag} OK done\r\n",
        ),
    ];
    let (client, _) = scripted("* OK [CAPABILITY IMAP4rev1 AUTH=XOAUTH2] ready\r\n", steps);
    let source = Servers::over([client].into()).open().await.unwrap();
    let folders = source.list_folders().await.unwrap();
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].count, Some(4));
}

/// PostgreSQL refuses U+0000. The server still gets the name that it sent.
#[tokio::test(start_paused = true)]
async fn a_nul_in_a_folder_name_is_replaced_in_the_path_only() {
    let steps = signed_in([
        cmd(
            "LIST",
            "* LIST () \"/\" \"a&AAA-b/x&AAAA5A-\"\r\n{tag} OK done\r\n",
        ),
        cmd("STATUS a&AAA-b/x&AAAA5A- ", "{tag} NO x\r\n"),
        cmd("EXAMINE a&AAA-b/x&AAAA5A-\r", "{tag} NO [NOPERM] x\r\n"),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let folders = source.list_folders().await.unwrap();
    assert_eq!(folders[0].path.0, ["a\u{fffd}b", "x\u{fffd}ä"]);
    assert_eq!(folders[0].native, "a&AAA-b/x&AAAA5A-");
    let found: Vec<_> = source.list_messages(&folders[0], LIST).collect().await;
    check(
        found[0].as_ref().unwrap_err(),
        "imap:command-no",
        ErrorClass::Rejected,
    );
}

#[tokio::test(start_paused = true)]
async fn a_folder_list_is_whole_or_an_error() {
    let answer = |lines: &str| cmd("LIST", &format!("{lines}{{tag}} OK done\r\n"));
    let status = |want| cmd(want, "* STATUS x (MESSAGES 1)\r\n{tag} OK done\r\n");
    // A name in broken UTF-7 is shown and sent as it is. A second INBOX and a repeated name go.
    let lines = "* LIST () \"/\" \"R&D\"\r\n* LIST () \"/\" INBOX\r\n* LIST () \"/\" inbox\r\n\
                 * LIST () \"/\" \"R&D\"\r\n* LIST () \"/\" \"a//b\"\r\n* LIST () \"/\" \"b/ /c\"\r\n";
    let steps = signed_in([
        answer(lines),
        status("STATUS INBOX "),
        status("STATUS R&D "),
        status("STATUS a//b "),
        status("STATUS \"b/ /c\" "),
        cmd("EXAMINE R&D\r", "{tag} NO [NOPERM] x\r\n"),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let folders = source.list_folders().await.unwrap();
    let paths: Vec<_> = folders.iter().map(|f| f.path.0.join("|")).collect();
    // A name of blanks is a name (MAIL-S5).
    assert_eq!(paths, ["INBOX", "R&D", "a|b", "b| |c"]);
    let found: Vec<_> = source.list_messages(&folders[1], LIST).collect().await;
    check(
        found[0].as_ref().unwrap_err(),
        "imap:command-no",
        ErrorClass::Rejected,
    );

    // A name that is no text cannot be sent back. That is no empty folder.
    let latin = b"* LIST () \"/\" INBOX\r\n* LIST () \"/\" {4}\r\nGr\xfcn\r\n{tag} OK done\r\n";
    let steps = signed_in([Step::Cmd("LIST", latin.to_vec()), status("STATUS INBOX ")]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let folders = source.list_folders().await.unwrap();
    let found: Vec<_> = source.list_messages(&folders[1], LIST).collect().await;
    check(
        found[0].as_ref().unwrap_err(),
        "imap:command-no",
        ErrorClass::Rejected,
    );

    // A session that is lost twice is no shorter list.
    let lines = "* LIST () \"/\" INBOX\r\n* LIST () \"/\" a\r\n";
    let steps = signed_in([answer(lines), cmd("STATUS", "")]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    check(
        &source.list_folders().await.unwrap_err(),
        "imap:connect-failed",
        ErrorClass::Unavailable,
    );
}

/// The folders of a `LIST` answer with these lines, none of them counted.
async fn listed(mut answer: Vec<u8>) -> Result<Vec<Folder>, MailError> {
    answer.extend_from_slice(b"{tag} OK done\r\n");
    let steps = signed_in([Step::Cmd("LIST", answer)]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    source.list_folders().await
}

/// Every scan and every test begins with this list, so a hostile server must not fill the memory
/// with it.
#[tokio::test(start_paused = true)]
async fn a_folder_list_has_its_own_limit() {
    let too_big = |error: MailError| check(&error, "imap:folder-list-too-big", ErrorClass::Fatal);
    // Long lines, so that only their size is over a limit, and not their number. No folder of
    // these holds mail, so none is counted.
    let name = "n".repeat(1_000);
    let mut long = Vec::new();
    for number in 0..5_200 {
        let line = format!("* LIST (\\Noselect) \"/\" {name}{number}\r\n");
        long.extend_from_slice(line.as_bytes());
    }
    assert!(long.len() > 5 * 1024 * 1024);
    too_big(listed(long).await.unwrap_err());
    let text = "n".repeat(5 * 1024 * 1024);
    let one = format!("* LIST (\\Noselect) \"/\" {text}\r\n");
    too_big(listed(one.into_bytes()).await.unwrap_err());
    // A line over the limit is never parsed: this one would end the session.
    let bye = format!("* BYE {text}\r\n* LIST (\\Noselect) \"/\" a\r\n");
    too_big(listed(bye.into_bytes()).await.unwrap_err());

    let mut many = Vec::new();
    for number in 0..20_000 {
        let line = format!("* LIST (\\Noselect) \"/\" f{number}\r\n");
        many.extend_from_slice(line.as_bytes());
    }
    assert_eq!(listed(many).await.unwrap().len(), 20_000);

    // Two lines of 1 MiB that cannot be read and differ only in their last byte. Every byte of
    // the second pair is one that takes four in text.
    for filler in [b'x', 0xfc] {
        let damaged = |last: u8| {
            let mut line = b"* LIST () \"/\" \"a\" ".to_vec();
            line.resize(1024 * 1024, filler);
            line.extend_from_slice(&[last, b'"', b'\r', b'\n']);
            line
        };
        let mut two = damaged(b'1');
        two.extend(damaged(b'2'));
        let folders = listed(two).await.unwrap();
        let [one, other] = &folders[..] else {
            panic!("{} folders", folders.len())
        };
        assert!(one.native.len() <= 300, "{}", one.native.len());
        assert!(other.native.len() <= 300, "{}", other.native.len());
        assert_ne!(one.native, other.native);
        assert_ne!(one.path, other.path);
    }
}

/// The count of a folder is one short line, so its answer may hold far less than a list.
#[tokio::test(start_paused = true)]
async fn an_answer_to_a_count_is_small_or_refused() {
    let status = "* STATUS x (MESSAGES 1)\r\n{tag} OK done\r\n";
    let text = "x".repeat(1024 * 1024);
    let lines = format!("* OK {}\r\n", "x".repeat(100)).repeat(11_000);
    for before in [
        format!("* OK {text}\r\n"),
        lines,
        format!("* BYE {text}\r\n"),
    ] {
        let steps = signed_in([
            cmd("LIST", "* LIST () \"/\" INBOX\r\n{tag} OK done\r\n"),
            cmd("STATUS", &(before + status)),
            examine(0),
            search(""),
        ]);
        let servers = Servers::new(vec![steps]);
        let source = servers.open().await.unwrap();
        let folders = source.list_folders().await.unwrap();
        assert_eq!(folders[0].count, None);
        assert_eq!(list(&*source).await.len(), 0);
        assert_eq!(servers.dials(), 1);
    }
}

/// A test of a connection stops counting, and takes what it has. A run counts every folder.
#[tokio::test(start_paused = true)]
async fn only_a_connection_test_stops_counting() {
    let counted = async |folders: usize, counting| {
        let list = (0..folders).map(|number| format!("* LIST () \"/\" f{number}\r\n"));
        let list = list.collect::<Vec<_>>().concat();
        let mut steps = signed_in([cmd("LIST", &(list + "{tag} OK done\r\n"))]);
        for _ in 0..folders {
            steps.push(Step::Wait(Duration::from_secs(1)));
            steps.push(cmd(
                "STATUS",
                "* STATUS x (MESSAGES 1)\r\n{tag} OK done\r\n",
            ));
        }
        let limits = Limits { counting, ..LIMITS };
        let source = Servers::new(vec![steps])
            .open_with(pacer(), limits)
            .await
            .unwrap();
        let start = Instant::now();
        let found = source.list_folders().await.unwrap();
        let counted = found.iter().filter(|folder| folder.count.is_some());
        (found.len(), counted.count(), start.elapsed().as_secs())
    };
    let (found, counted_of_them, took) = counted(1_000, Some(Duration::from_secs(20))).await;
    assert_eq!((found, took), (1_000, 20));
    assert!(
        (18..=20).contains(&counted_of_them),
        "{counted_of_them} were counted"
    );
    assert_eq!(counted(100, None).await, (100, 100, 100));
}

/// What a path weighs in the index of the database: its bytes and 8 for each segment.
fn weight(folder: &Folder) -> usize {
    folder.path.0.iter().map(|segment| segment.len() + 8).sum()
}

/// Ends in `#` and 8 characters of a hash.
fn is_cut(folder: &Folder) -> bool {
    let end = folder.path.name().rsplit_once('#').map(|(_, hash)| hash);
    end.is_some_and(|hash| hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// One folder must never stop a mailbox, because its path does not fit into the database.
#[tokio::test(start_paused = true)]
async fn a_long_path_is_cut_and_its_folder_stays_readable() {
    let long = "n".repeat(3_000);
    let deep = "s/".repeat(100_000);
    let slashes = "/".repeat(3_000);
    let parent = "p".repeat(1_990);
    let mut answer = Vec::new();
    for name in [
        format!("{long}1"),
        format!("{long}2"),
        format!("{deep}end"),
        slashes,
        format!("{parent}/child"),
    ] {
        answer.extend_from_slice(format!("* LIST () \"/\" {name}\r\n").as_bytes());
    }
    // Two damaged lines with one long guess, and one whose guess takes three bytes for one.
    for rest in ["b", "c"] {
        let line = format!("* LIST () \"/\" \"{long}\" {rest}\"\r\n");
        answer.extend_from_slice(line.as_bytes());
    }
    answer.extend_from_slice(b"* LIST () \"/\" \"");
    answer.extend(std::iter::repeat_n(0xfc, 3_000));
    answer.extend_from_slice(b"\" d\"\r\n{tag} OK done\r\n");

    let mut steps = signed_in([Step::Cmd("LIST", answer)]);
    steps.extend((0..5).map(|_| cmd("STATUS", "* STATUS x (MESSAGES 1)\r\n{tag} OK done\r\n")));
    let examine: &'static str = Box::leak(format!("EXAMINE {long}1\r").into_boxed_str());
    steps.extend([
        cmd(
            examine,
            "* 1 EXISTS\r\n* OK [UIDVALIDITY 7] v\r\n{tag} OK done\r\n",
        ),
        search(" 5"),
        cmd("UID FETCH 5 ", &(line(1, 5) + "{tag} OK done\r\n")),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let folders = source.list_folders().await.unwrap();
    assert_eq!(folders.len(), 8);
    let mut paths = std::collections::HashSet::new();
    for folder in &folders {
        assert!(weight(folder) <= 2_000, "{}", weight(folder));
        assert!(paths.insert(&folder.path), "two folders have one path");
    }
    for folder in &folders[..3] {
        assert!(weight(folder) > 1_900, "{}", weight(folder));
        assert!(is_cut(folder), "{}", folder.path);
    }
    // Whole segments from the start.
    let segments = folders[2].path.segments();
    assert!(segments.len() > 100);
    assert!(segments[..segments.len() - 1].iter().all(|s| s == "s"));

    // The name that goes back to the server is whole.
    let good = &folders[0];
    assert_eq!(good.native, format!("{long}1"));
    let found: Vec<_> = source.list_messages(good, LIST).collect().await;
    assert_eq!(meta(&found[0]).at, at(5));
}

/// The authority is trusted here, only the name in the certificate is another one.
#[tokio::test]
async fn a_certificate_for_another_name_is_refused_before_the_sign_in() {
    for (host, trusted) in [("localhost", true), ("other.example.com", false)] {
        let fake = FakeImap::start_as(host, '/').await;
        fake.add_user("user@old.example.com", "x");
        for (port, tls) in [
            (fake.port(), ImapTls::Implicit),
            (fake.starttls_port(), ImapTls::StartTls),
        ] {
            let settings = ImapSettings {
                extra_ca_file: Some(fake.ca_file()),
                ..settings(port)
            };
            let opened = imap::open(&endpoint(port, tls), &settings, pacer()).await;
            assert_eq!(opened.is_ok(), trusted, "{tls:?}");
            if let Err(error) = opened {
                check(&error, "imap:tls-handshake-failed", ErrorClass::Fatal);
            }
        }
        if !trusted {
            assert_eq!(fake.commands(), ["STARTTLS"]);
        }
    }
}

/// Without `SASL-IR` the server has not said that it reads more than the name of the method.
#[tokio::test(start_paused = true)]
async fn without_sasl_ir_the_password_waits_for_the_server() {
    let (client, server) = tokio::io::duplex(1024);
    let server = tokio::spawn(async move {
        let mut io = BufReader::new(server);
        io.write_all(b"* OK [CAPABILITY IMAP4rev1 AUTH=PLAIN] ready\r\n")
            .await
            .unwrap();
        let (mut first, mut second) = (String::new(), String::new());
        io.read_line(&mut first).await.unwrap();
        let more = tokio::time::timeout(Duration::from_secs(60), io.read_line(&mut second)).await;
        assert!(more.is_err(), "nobody asked for {second:?}");
        io.write_all(b"+ \r\n").await.unwrap();
        io.read_line(&mut second).await.unwrap();
        let (tag, command) = first.split_once(' ').unwrap();
        io.write_all(format!("{tag} OK done\r\n").as_bytes())
            .await
            .unwrap();
        (command.to_owned(), second)
    });
    Servers::over([client].into()).open().await.unwrap();
    let (command, answer) = server.await.unwrap();
    assert_eq!(command, "AUTHENTICATE PLAIN\r\n");
    let words = STANDARD.decode(answer.trim_end()).unwrap();
    assert_eq!(words, b"\0user@old.example.com\0Sup3rSecretAppPassw0rd!");
}

#[tokio::test(start_paused = true)]
async fn without_a_date_of_the_server_the_message_has_its_own_or_none() {
    let line = |seq: u32, uid: u32, date: &str| {
        line(seq, uid)
            .replace("INTERNALDATE \"05-Jan-2026 10:00:00 +0000\" ", "")
            .replace("(NIL \"s\"", &format!("({date} \"s\""))
    };
    let lines = [
        line(1, 5, "\"Fri, 2 Jan 2026 09:30:00 +0100\""),
        line(2, 6, "NIL"),
        line(3, 9, "\"no date\""),
    ];
    let steps = signed_in([
        examine(3),
        search(" 5 6 9"),
        cmd("UID FETCH 5:6,9 ", &(lines.concat() + "{tag} OK done\r\n")),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let dates: Vec<_> = list(&*source)
        .await
        .iter()
        .map(|item| meta(item).received_at)
        .collect();
    assert_eq!(dates, [Some(datetime!(2026-01-02 08:30 UTC)), None, None]);
}

// ---------- writing ----------

const MAIL: &[u8] = b"Message-ID: <m1@example.com>\r\n\r\nt1 {3}\r\n";

/// The first write into a folder asks where the next message goes.
const NEXT: &str = "* STATUS x (UIDNEXT 9 UIDVALIDITY 7)";

/// The date of what `write` sends, as a command has it.
const DATED: &str = "\"05-Jan-2026 10:00:00 +0000\"";

/// Answers one command after the other. For each literal of a command it says `go` first, and `seen` gets the command with its
/// literals in it. An answer that comes before a literal has `!` in front: the client must not send the literal then.
fn takes_mail(go: &'static str, answers: &[&str]) -> (DuplexStream, Arc<Mutex<Vec<String>>>) {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let answers: Vec<_> = [&["OK in"][..], answers]
        .concat()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let log = seen.clone();
    tokio::spawn(async move {
        let mut io = tokio::io::BufReader::new(server);
        io.write_all(GREETING.as_bytes()).await.unwrap();
        for answer in answers {
            let mut command = Vec::new();
            loop {
                let read = tokio::io::AsyncBufReadExt::read_until(&mut io, b'\n', &mut command);
                if read.await.unwrap_or(0) == 0 {
                    return;
                }
                let line = String::from_utf8_lossy(&command).into_owned();
                let length = line.strip_suffix("}\r\n").and_then(|l| l.rsplit_once('{'));
                let Some(length) = length.and_then(|(_, n)| n.parse::<usize>().ok()) else {
                    break;
                };
                if answer.starts_with('!') {
                    break;
                }
                io.write_all(go.as_bytes()).await.unwrap();
                let at = command.len();
                command.resize(at + length, 0);
                io.read_exact(&mut command[at..]).await.unwrap();
            }
            let command = String::from_utf8_lossy(&command).into_owned();
            let (tag, rest) = command.split_once(' ').unwrap();
            log.lock().unwrap().push(rest.trim_end().to_owned());
            let answer = answer.trim_start_matches('!');
            let line = match answer {
                _ if answer.starts_with("* BYE") => format!("{answer}\r\n"),
                _ if answer.starts_with('*') => format!("{answer}\r\n{tag} OK done\r\n"),
                _ => format!("{tag} {answer}\r\n"),
            };
            io.write_all(line.as_bytes()).await.unwrap();
            if answer.starts_with("* BYE") {
                return;
            }
        }
        std::future::pending::<()>().await;
    });
    (client, seen)
}

struct NoJournal;

#[async_trait::async_trait]
impl WriteJournal for NoJournal {
    async fn draft_created(&self, _id: &DestId) -> Result<(), MailError> {
        panic!("an IMAP server has no drafts of ours");
    }
}

/// Writes one message into this folder of these servers.
async fn write(
    streams: Vec<DuplexStream>,
    native: &str,
    times: usize,
) -> Vec<Result<Written, MailError>> {
    let servers = Servers::over(streams.into());
    let secret = SecretString::from("Sup3rSecretAppPassw0rd!");
    let to = imap::write_over(
        servers.dialer(),
        "user@new.example.com",
        secret,
        pacer(),
        LIMITS,
    );
    let to: Box<dyn MailDestination> = to.await.unwrap();
    let folder = Folder {
        native: native.into(),
        ..inbox()
    };
    let id = "<m1@example.com>";
    let meta = MessageMeta {
        at: at(1),
        identity: IdentityKey::from_message_id(id).unwrap(),
        message_id: Some(id.into()),
        received_at: Some(time::macros::datetime!(2026-01-05 10:00 UTC)),
        subject: None,
        flags: Flags::default(),
        labels: Vec::new(),
        size: None,
        attachments: Attachments::Unknown,
        kind: ItemKind::Mail,
    };
    let mut done = Vec::new();
    for _ in 0..times {
        let request = WriteRequest {
            meta: &meta,
            raw: RawMessage(MAIL.to_vec().into()),
            key: MigrationKey([7; 32]),
            attempt: Attempt::First,
            taken: &[],
        };
        done.push(to.write(&folder, request, &NoJournal).await);
    }
    done
}

fn created(done: &Result<Written, MailError>) -> &str {
    match done {
        Ok(Written::Created(id)) => &id.0,
        other => panic!("{other:?}"),
    }
}

/// At most two requests more for each mailbox, and none where the server has said that it cannot tell.
#[tokio::test(start_paused = true)]
async fn a_source_asks_once_which_folders_are_ours() {
    let has = "* CAPABILITY IMAP4rev1 NAMESPACE\r\n{tag} OK done\r\n";
    let has_not = "* CAPABILITY IMAP4rev1\r\n{tag} OK done\r\n";
    let ours = "* NAMESPACE ((\"\" \"/\")) NIL NIL\r\n{tag} OK done\r\n";
    let bad = "{tag} BAD unknown command\r\n";
    for (told, can, answer) in [
        ("[CAPABILITY IMAP4rev1 NAMESPACE] ", None, Some(ours)),
        ("[CAPABILITY IMAP4rev1 NAMESPACE] ", None, Some(bad)),
        ("[CAPABILITY IMAP4rev1] ", None, None),
        // It did not say what it can do.
        ("", Some(has), Some(ours)),
        ("", Some(has_not), None),
    ] {
        let told = format!("{{tag}} OK {told}done\r\n");
        let mut steps = vec![cmd("AUTHENTICATE PLAIN ", &told)];
        steps.extend(can.map(|can| cmd("CAPABILITY", can)));
        steps.extend(answer.map(|answer| cmd("NAMESPACE", answer)));
        for _ in 0..2 {
            steps.push(cmd("LIST", "* LIST () \"/\" INBOX\r\n{tag} OK done\r\n"));
            steps.push(cmd("STATUS", "{tag} NO not now\r\n"));
        }
        let source = Servers::new(vec![steps]).open().await.unwrap();
        for _ in 0..2 {
            let folders = source.list_folders().await.unwrap();
            assert_eq!(folders.len(), 1, "{told} {answer:?}");
        }
    }
}

/// A list without the answer would hold the folders of others. The next one asks again.
#[tokio::test(start_paused = true)]
async fn a_server_that_cannot_tell_now_is_asked_again() {
    let steps = vec![
        cmd(
            "AUTHENTICATE PLAIN ",
            "{tag} OK [CAPABILITY IMAP4rev1 NAMESPACE] done\r\n",
        ),
        cmd("NAMESPACE", "{tag} NO not now\r\n"),
        cmd(
            "NAMESPACE",
            "* NAMESPACE NIL ((\"user/\" \"/\")) NIL\r\n{tag} OK done\r\n",
        ),
        cmd(
            "LIST",
            "* LIST (\\Noselect) \"/\" user/ann\r\n{tag} OK done\r\n",
        ),
    ];
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let refused = source.list_folders().await.unwrap_err();
    check(&refused, "imap:protocol-error", TRANSIENT);
    assert!(source.list_folders().await.unwrap()[0].hidden);
}

/// Then nobody knows whose the folders are, and all of them are copied.
#[tokio::test(start_paused = true)]
async fn an_ok_without_the_namespaces_is_in_the_log() {
    let warning = "the server does not say which folders are those of others";
    for (answer, warns) in [
        ("{tag} OK done\r\n", true),
        ("* NAMESPACE hunter2\r\n{tag} OK done\r\n", true),
        ("* NAMESPACE NIL NIL NIL\r\n{tag} OK done\r\n", false),
    ] {
        let told = "{tag} OK [CAPABILITY IMAP4rev1 NAMESPACE] done\r\n";
        let steps = vec![
            cmd("AUTHENTICATE PLAIN ", told),
            cmd("NAMESPACE", answer),
            cmd(
                "LIST",
                "* LIST (\\Noselect) \"/\" user/ann\r\n{tag} OK done\r\n",
            ),
        ];
        let source = Servers::new(vec![steps]).open().await.unwrap();
        let (log, _guard) = Log::start();
        assert!(!source.list_folders().await.unwrap()[0].hidden);
        let log = log.text();
        assert_eq!(log.contains(warning), warns, "{log}");
        assert!(!log.contains("hunter2"));
    }
}

/// Cyrus gives the shared folders an empty prefix. Then ours are those below a prefix of ours, when it tells one.
#[tokio::test(start_paused = true)]
async fn below_an_empty_prefix_of_others_only_ours_count() {
    for (spaces, expected) in [
        (
            "((\"INBOX.\" \".\")) ((\"user.\" \".\")) ((\"\" \".\"))",
            &["INBOX", "INBOX.Sent"][..],
        ),
        (
            "NIL ((\"user.\" \".\")) ((\"\" \".\"))",
            &["INBOX", "INBOX.Sent", "team"],
        ),
        // It names none of ours, and still tells which ones are not.
        (
            "NIL ((\"user.\" \".\")) NIL",
            &["INBOX", "INBOX.Sent", "team"],
        ),
        (
            "((\"\" \".\")) NIL NIL",
            &["INBOX", "INBOX.Sent", "team", "user.ann.Sent"],
        ),
    ] {
        let list = "* LIST () \".\" INBOX\r\n* LIST () \".\" INBOX.Sent\r\n* LIST () \".\" team\r\n\
                    * LIST (\\Sent) \".\" user.ann.Sent\r\n{tag} OK done\r\n";
        let steps = vec![
            cmd(
                "AUTHENTICATE PLAIN ",
                "{tag} OK [CAPABILITY IMAP4rev1 NAMESPACE] done\r\n",
            ),
            cmd(
                "NAMESPACE",
                &format!("* NAMESPACE {spaces}\r\n{{tag}} OK done\r\n"),
            ),
            cmd("LIST", list),
        ];
        let to = imap::write_over(
            Servers::new(vec![steps]).dialer(),
            "user@new.example.com",
            SecretString::from("Sup3rSecretAppPassw0rd!"),
            pacer(),
            LIMITS,
        );
        let folders = to.await.unwrap().list_folders().await.unwrap();
        let names: Vec<_> = folders.iter().map(|f| f.native.as_str()).collect();
        assert_eq!(names, expected, "{spaces}");
    }
}

/// The text after the plus, or its absence, and what a server says in between, mean nothing.
#[tokio::test(start_paused = true)]
async fn a_message_goes_out_after_the_server_has_asked() {
    for go in [
        "+ go\r\n",
        "+ \r\n",
        "* 3 EXISTS\r\n* OK still here\r\n+ Ready for 41 bytes\r\n",
    ] {
        let (server, seen) = takes_mail(go, &[NEXT, "OK [APPENDUID 7 9] done"]);
        let done = write(vec![server], "INBOX", 1).await;
        assert_eq!(created(&done[0]), "7:9:INBOX", "{go:?}");
        let mail = String::from_utf8_lossy(MAIL);
        let size = MAIL.len();
        let command = format!("APPEND INBOX {DATED} {{{size}}}\r\n{}", mail.trim_end());
        let seen = seen.lock().unwrap();
        assert_eq!(seen[1..], ["STATUS INBOX (UIDNEXT UIDVALIDITY)", &command]);
    }
}

/// Without `APPENDUID` the folder is searched. The person can have put other mail with this Message-ID there since the write.
#[tokio::test(start_paused = true)]
async fn the_number_of_a_copy_is_that_of_its_second() {
    let mail = |uid: u32, second: u32| {
        format!(
            "* {uid} FETCH (UID {uid} INTERNALDATE \"05-Jan-2026 10:00:0{second} +0000\" ENVELOPE (NIL NIL NIL NIL NIL NIL NIL NIL \
             NIL \"<m1@example.com>\"))"
        )
    };
    for (seconds, expected) in [
        ([0, 1], "7:9:INBOX"),
        ([1, 0], "7:10:INBOX"),
        ([1, 1], "7:0:INBOX"),
    ] {
        let both = format!("{}\r\n{}", mail(9, seconds[0]), mail(10, seconds[1]));
        let answers = [
            NEXT,
            "OK done",
            "* 2 EXISTS\r\n* OK [UIDVALIDITY 7] v",
            "* SEARCH 9 10",
            &both,
        ];
        let (server, _) = takes_mail("+ go\r\n", &answers);
        let done = write(vec![server], "INBOX", 1).await;
        assert_eq!(created(&done[0]), expected, "{seconds:?}");
    }
}

/// Not a byte of it is sent, or the server would read it as commands. The session goes on.
#[tokio::test(start_paused = true)]
async fn a_refusal_before_the_message_keeps_it_here() {
    let answers = [NEXT, "!NO [TOOBIG] hunter2", "OK [APPENDUID 7 9] done"];
    let (server, seen) = takes_mail("+ go\r\n", &answers);
    let done = write(vec![server], "INBOX", 2).await;
    check(
        done[0].as_ref().unwrap_err(),
        "imap:too-big",
        ErrorClass::Rejected,
    );
    assert_eq!(created(&done[1]), "7:9:INBOX");
    let seen = seen.lock().unwrap();
    let command = format!("APPEND INBOX {DATED} {{{}}}", MAIL.len());
    assert_eq!(seen[2], command);
    assert_eq!(seen.len(), 4);
}

/// Nor does anybody when the answer cannot be read. A refusal would say that nothing is there.
#[tokio::test(start_paused = true)]
async fn an_answer_that_is_too_long_does_not_refuse_a_message() {
    let size = LIMITS.line + 1;
    let long = "x".repeat(size as usize);
    let long = format!("* 1 FETCH (UID 1 BODY[] {{{size}}}\r\n{long})");
    let (server, _) = takes_mail("+ go\r\n", &[NEXT, &long]);
    let done = write(vec![server], "INBOX", 1).await;
    check(
        done[0].as_ref().unwrap_err(),
        "imap:protocol-error",
        TRANSIENT,
    );
}

/// Nobody knows whether the message arrived, so the runner has to look before it writes again.
#[tokio::test(start_paused = true)]
async fn a_server_that_leaves_during_an_append_is_asked_again() {
    for (answer, code) in [
        ("* BYE shutting down (hunter2)", "imap:connection-lost"),
        // It never says a word again.
        ("", "imap:timeout"),
    ] {
        let answers = [NEXT, answer];
        let answers = if answer.is_empty() {
            &[NEXT][..]
        } else {
            &answers
        };
        let (first, _) = takes_mail("+ go\r\n", answers);
        let (second, seen) = takes_mail("+ go\r\n", &[NEXT, "OK [APPENDUID 7 9] done"]);
        let done = write(vec![first, second], "INBOX", 2).await;
        check(done[0].as_ref().unwrap_err(), code, TRANSIENT);
        // In a new session, and it asks where the next message goes: the lost one may be there.
        assert_eq!(created(&done[1]), "7:9:INBOX");
        assert_eq!(seen.lock().unwrap().len(), 3);
    }
}

/// Old servers send names as they are, in whatever alphabet. No quoted string holds one, so it travels as a literal.
#[tokio::test(start_paused = true)]
async fn a_name_with_other_signs_goes_back_as_it_came() {
    let (server, seen) = takes_mail("+ go\r\n", &[NEXT, "OK [APPENDUID 7 9] done"]);
    let done = write(vec![server], "Grüße", 1).await;
    assert_eq!(created(&done[0]), "7:9:Grüße");
    let command = &seen.lock().unwrap()[2];
    let size = MAIL.len();
    let start = format!("APPEND {{7}}\r\nGrüße {DATED} {{{size}}}\r\nMessage-ID");
    assert!(command.starts_with(&start), "{command:?}");
}
