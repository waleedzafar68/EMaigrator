//! The IMAP source against servers that refuse, break off and answer nonsense. The clock is
//! paused, so a wait of minutes costs nothing.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::{
    collections::VecDeque,
    fmt::Write as _,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use common::{Step, scripted};
use emaigrator_connectors::{
    ConnectionSpec, Credential, Endpoint, ImapTls, Pacer, Rates,
    imap::{self, Dialed, Dialer, Limits},
};
use emaigrator_core::{
    Account, Attachments, AuthMethod, ErrorClass, ErrorCode, Folder, FolderPath, FolderRole,
    ImapSettings, LimitSettings, ListItem, ListQuery, MailError, MailSource, MessageMeta, Opened,
    SourceRef,
};
use emaigrator_testkit::FakeImap;
use futures_util::StreamExt as _;
use secrecy::SecretString;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    net::TcpListener,
    time::Instant,
};

const GREETING: &str = "* OK [CAPABILITY IMAP4rev1 SASL-IR AUTH=PLAIN] ready\r\n";
const LIMITS: Limits = Limits {
    idle: Duration::from_secs(120),
    response: 200 * 1024 * 1024,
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

fn signed_in(then: impl IntoIterator<Item = Step>) -> Vec<Step> {
    let mut steps = vec![cmd("AUTHENTICATE PLAIN ", "{tag} OK done\r\n")];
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
        ("{tag} OK done\r\n", "imap:message-gone"),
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
        cmd("LOGIN user@old.example.com ", "{tag} OK done\r\n"),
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
                 * LIST () \"/\" \"R&D\"\r\n* LIST () \"/\" \"a//b\"\r\n";
    let steps = signed_in([
        answer(lines),
        status("STATUS INBOX "),
        status("STATUS R&D "),
        status("STATUS a//b "),
        cmd("EXAMINE R&D\r", "{tag} NO [NOPERM] x\r\n"),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let folders = source.list_folders().await.unwrap();
    let paths: Vec<_> = folders.iter().map(|f| f.path.0.join("|")).collect();
    assert_eq!(paths, ["INBOX", "R&D", "a|b"]);
    let found: Vec<_> = source.list_messages(&folders[1], LIST).collect().await;
    check(
        found[0].as_ref().unwrap_err(),
        "imap:command-no",
        ErrorClass::Rejected,
    );

    // A name that is no text cannot be sent back. That is no empty folder.
    let latin = b"* LIST () \"/\" INBOX\r\n* LIST () \"/\" {4}\r\nGr\xfcn\r\n{tag} OK done\r\n";
    let steps = signed_in([
        Step::Cmd("LIST", latin.to_vec()),
        status("STATUS INBOX "),
        cmd("STATUS", "{tag} NO [NONEXISTENT] x\r\n"),
        cmd("EXAMINE", "{tag} NO [NONEXISTENT] x\r\n"),
    ]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    let folders = source.list_folders().await.unwrap();
    let found: Vec<_> = source.list_messages(&folders[1], LIST).collect().await;
    check(
        found[0].as_ref().unwrap_err(),
        "imap:command-no",
        ErrorClass::Rejected,
    );

    // A line that cannot be read is a folder that would be missing. The next answer is the same.
    for odd in [&b"* LIST () / Projects"[..], b"* LIST () \"/\" \"Gr\xfcn\""] {
        let lines = [b"* LIST () \"/\" INBOX\r\n", odd, b"\r\n{tag} OK done\r\n"].concat();
        let source = Servers::new(vec![signed_in([Step::Cmd("LIST", lines)])]);
        let source = source.open().await.unwrap();
        check(
            &source.list_folders().await.unwrap_err(),
            "imap:protocol-error",
            ErrorClass::Fatal,
        );
    }

    // A lost session in the middle is no shorter list.
    let steps = signed_in([answer("* LIST () \"/\" INBOX\r\n"), cmd("STATUS", "")]);
    let source = Servers::new(vec![steps]).open().await.unwrap();
    check(
        &source.list_folders().await.unwrap_err(),
        "imap:connection-lost",
        TRANSIENT,
    );
}
