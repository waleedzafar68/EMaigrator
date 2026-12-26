//! The way to the mail server, and who sends the mail about a run.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    collections::BTreeMap,
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use common::{Db, FAST, Fake, Log, account, approved, db, finished, msg, ready};
use emaigrator_core::{
    EngineSettings, ErrorClass, ErrorCode, JobStatus, MailError, RetentionSettings, SmtpSettings,
    SmtpTls,
};
use emaigrator_engine::{Engine, LEASE, Mail, Mailer, Timing, queue, smtp_mailer};
use emaigrator_testkit::{FakeSmtp, FakeTls};
use mail_parser::MessageParser;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    sync::Notify,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const PERSON: &str = "person@example.com";

// The mailer

fn settings(port: u16) -> SmtpSettings {
    SmtpSettings {
        host: "localhost".into(),
        port,
        tls: SmtpTls::None,
        username: None,
        password: None,
        from: "EMaigrator <noreply@example.com>".into(),
        extra_ca_file: None,
    }
}

fn mail(to: &str) -> Mail {
    Mail {
        to: account(to),
        subject: "Your WorkMail → Google migration failed".into(),
        text: "One\n.\nThree\n".into(),
    }
}

/// `Err`: the code.
async fn send(settings: &SmtpSettings, to: &str) -> Result<(), String> {
    let sent = smtp_mailer(settings).unwrap().send(mail(to)).await;
    sent.map_err(|error| error.code.to_string())
}

/// The line of a new connection, before the client has said anything.
const START: &str = "(start)";

/// What a server does at one line of the client.
enum Act {
    Say(&'static str),
    Leave,
    Nothing,
}

type Say = fn() -> Act;

/// A server that does what `act` says, also with the lines of the mail. Returns its port and what it heard.
async fn scripted(
    act: impl Fn(&str) -> Act + Send + Sync + 'static,
) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let (act, said) = (Arc::new(act), heard.clone());
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (act, said) = (act.clone(), said.clone());
            tokio::spawn(async move {
                let (mut stream, mut line) = (BufReader::new(tcp), START.to_owned());
                loop {
                    said.lock().unwrap().push(line.trim_end().to_owned());
                    match act(line.trim_end()) {
                        Act::Say(text) => {
                            let sent = stream.write_all(format!("{text}\r\n").as_bytes()).await;
                            sent.unwrap();
                        }
                        Act::Leave => return,
                        Act::Nothing => {}
                    }
                    line.clear();
                    if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                }
            });
        }
    });
    (port, heard)
}

/// A server without a fault.
fn usual(line: &str) -> Act {
    Act::Say(match line.split(' ').next().unwrap() {
        START => "220 hello",
        "EHLO" => "250-hello\r\n250-STARTTLS\r\n250 AUTH PLAIN",
        "AUTH" => "235 welcome",
        "MAIL" | "RCPT" | "." => "250 ok",
        "DATA" => "354 go on",
        "QUIT" => "221 bye",
        _ => return Act::Nothing,
    })
}

/// Everything that can land in a header or in the sign-in, as the server gets it.
#[tokio::test]
async fn a_mail_arrives_as_it_was_written() {
    let server = FakeSmtp::start(&[]).await;
    let password = r#"  pass "word" \ 'ü' with spaces "#;
    let settings = SmtpSettings {
        username: Some("user name@example.com".into()),
        password: Some(password.into()),
        from: r#""Müller, Größe & Söhne" <noreply@example.com>"#.into(),
        ..settings(server.port())
    };
    send(&settings, PERSON).await.unwrap();
    let mails = server.mails();
    let raw = &mails[0];
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    assert!(raw.is_ascii(), "{raw}");
    let mut names: Vec<_> = head
        .lines()
        .filter(|line| !line.starts_with(' '))
        .map(|line| line.split_once(':').unwrap().0)
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "Content-Transfer-Encoding",
            "Content-Type",
            "Date",
            "From",
            "MIME-Version",
            "Message-ID",
            "Subject",
            "To"
        ]
    );
    // The line with one dot is doubled on the way.
    assert_eq!(body, "One\r\n..\r\nThree\r\n.\r\n");
    let read = MessageParser::new().parse(raw.as_bytes()).unwrap();
    let from = read.from().unwrap().first().unwrap();
    assert_eq!(from.name(), Some("Müller, Größe & Söhne"));
    assert_eq!(from.address(), Some("noreply@example.com"));
    assert_eq!(read.to().unwrap().first().unwrap().address(), Some(PERSON));
    assert_eq!(
        read.subject(),
        Some("Your WorkMail → Google migration failed")
    );

    let commands = server.commands();
    let sign_in = commands
        .iter()
        .find_map(|line| line.strip_prefix("AUTH PLAIN "));
    let sign_in = base64_text(sign_in.unwrap());
    assert_eq!(sign_in, format!("\0user name@example.com\0{password}"));
}

fn base64_text(text: &str) -> String {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    String::from_utf8(STANDARD.decode(text).unwrap()).unwrap()
}

#[tokio::test]
async fn an_address_that_no_mail_can_have_reaches_no_server() {
    let server = FakeSmtp::start(&[]).await;
    let settings = settings(server.port());
    for address in [
        "a,b@example.com",
        "<a@example.com",
        "a@exa>mple.com",
        "a@b\"c",
    ] {
        assert_eq!(
            send(&settings, address).await.unwrap_err(),
            "smtp:bad-address",
            "{address}"
        );
    }
    assert_eq!(server.attempts(), 0);
    // Letters outside of ASCII: only for a server that says it can take them.
    send(&settings, "jürgen@bücher.example").await.unwrap();
    assert!(
        server
            .commands()
            .iter()
            .any(|line| line.contains("jürgen@bücher.example"))
    );
    let (port, heard) = scripted(usual).await;
    let refused = send(&self::settings(port), "jürgen@bücher.example").await;
    assert_eq!(refused.unwrap_err(), "smtp:unreachable");
    assert!(
        !heard
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.starts_with("MAIL"))
    );
}

#[tokio::test]
async fn each_refusal_has_its_code_and_nothing_of_the_text() {
    let log = Log::default();
    let _caught = log.catch();
    let password = "password-canary-8812";
    // The place where the server refuses, how, and the code.
    let cases: [(&str, Say, &str); 8] = [
        (
            START,
            || Act::Say("554 no password-canary-8812"),
            "smtp:554",
        ),
        (START, || Act::Leave, "smtp:unreachable"),
        (
            "AUTH",
            || Act::Say("535 no password-canary-8812"),
            "smtp:535",
        ),
        (
            "MAIL",
            || Act::Say("451-later\r\n451 password-canary-8812"),
            "smtp:451",
        ),
        (
            "RCPT",
            || Act::Say("550 no password-canary-8812"),
            "smtp:550",
        ),
        ("DATA", || Act::Leave, "smtp:unreachable"),
        (".", || Act::Say("password-canary-8812"), "smtp:unreachable"),
        (".", || Act::Leave, "smtp:unreachable"),
    ];
    for (place, act, code) in cases {
        let (port, _) = scripted(move |line| {
            if line.split(' ').next() == Some(place) {
                act()
            } else {
                usual(line)
            }
        })
        .await;
        let settings = SmtpSettings {
            username: Some("user".into()),
            password: Some(password.into()),
            ..settings(port)
        };
        let mailer = smtp_mailer(&settings).unwrap();
        let error = mailer.send(mail(PERSON)).await.unwrap_err();
        assert_eq!(error.code.as_str(), code, "at {place:?}");
        assert!(
            !format!("{error:?} {error}").contains("canary"),
            "{error:?}"
        );
    }
    assert!(!log.text().contains("canary"), "{}", log.text());
    assert!(!log.text().contains(PERSON), "{}", log.text());
}

/// The server has the mail then, and a second one would be one too many.
#[tokio::test]
async fn after_the_yes_of_the_server_nothing_counts() {
    for at_the_end in [|| Act::Leave, || Act::Nothing, || Act::Say("421 no")] {
        let (port, heard) = scripted(move |line| match line {
            "QUIT" => at_the_end(),
            line => usual(line),
        })
        .await;
        send(&settings(port), PERSON).await.unwrap();
        let since = Instant::now();
        while heard.lock().unwrap().last().unwrap() != "QUIT" {
            assert!(since.elapsed() < Duration::from_secs(20), "no goodbye");
            sleep(Duration::from_millis(5)).await;
        }
    }
    // The line is gone together with the yes.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = async {
        let mut stream = BufReader::new(listener.accept().await.unwrap().0);
        stream.write_all(b"220 hello\r\n").await.unwrap();
        for answer in ["250 hello", "250 ok", "250 ok", "354 go on"] {
            stream.read_line(&mut String::new()).await.unwrap();
            stream
                .write_all(format!("{answer}\r\n").as_bytes())
                .await
                .unwrap();
        }
        let mut mail = String::new();
        while !mail.ends_with("\r\n.\r\n") {
            stream.read_line(&mut mail).await.unwrap();
        }
        stream.write_all(b"250 taken\r\n").await.unwrap();
    };
    let settings = settings(port);
    let (sent, ()) = tokio::join!(send(&settings, PERSON), server);
    sent.unwrap();
}

/// The clock jumps to the next timer when nothing happens.
#[tokio::test(start_paused = true)]
async fn a_silent_server_is_left_after_30_seconds() {
    for silent_at in [START, "EHLO", "AUTH", "."] {
        let (port, _) = scripted(move |line| {
            let silent = line.split(' ').next() == Some(silent_at);
            if silent { Act::Nothing } else { usual(line) }
        })
        .await;
        let settings = SmtpSettings {
            username: Some("user".into()),
            password: Some("password".into()),
            ..settings(port)
        };
        let since = Instant::now();
        let refused = send(&settings, PERSON).await;
        assert_eq!(refused.unwrap_err(), "smtp:unreachable", "{silent_at}");
        assert!(
            since.elapsed() <= Duration::from_secs(31),
            "{silent_at}: {:?}",
            since.elapsed()
        );
    }
}

/// With the file of its authority, also when that is the second one in the file.
#[tokio::test]
async fn a_mail_goes_over_a_good_tls_connection() {
    let other = FakeSmtp::start(&[]).await;
    for (offered, tls) in [
        (FakeTls::AfterStartTls, SmtpTls::StartTls),
        (FakeTls::AtOnce, SmtpTls::Implicit),
    ] {
        let server = FakeSmtp::start_with(&[], offered).await;
        let both = [other.ca_file(), server.ca_file()].map(|file| fs::read(file).unwrap());
        fs::write(server.ca_file(), both.concat()).unwrap();
        let settings = SmtpSettings {
            tls,
            username: Some("user".into()),
            password: Some("password".into()),
            extra_ca_file: Some(server.ca_file()),
            ..settings(server.port())
        };
        send(&settings, PERSON).await.unwrap();
        assert_eq!(server.mails().len(), 1);
        let commands = server.commands();
        let mut words: Vec<_> = commands
            .iter()
            .filter_map(|line| line.split(' ').next())
            .collect();
        words.truncate(if tls == SmtpTls::StartTls { 7 } else { 5 });
        let signed_in = ["EHLO", "AUTH", "MAIL", "RCPT", "DATA"];
        let expected = match tls {
            SmtpTls::StartTls => [&["EHLO", "STARTTLS"], &signed_in[..]].concat(),
            _ => signed_in.to_vec(),
        };
        assert_eq!(words, expected);
    }
}

/// Neither the password nor the mail goes out in plain text, or to a server that is not the one it says.
#[tokio::test]
async fn without_a_good_tls_connection_nothing_is_said() {
    let secret = |tls, port| SmtpSettings {
        tls,
        username: Some("user".into()),
        password: Some("password".into()),
        ..settings(port)
    };
    let is_private = |line: &String| ["AUTH", "MAIL"].iter().any(|word| line.starts_with(word));
    // Not offered. A certificate of an unknown authority, after STARTTLS and at once. A server without TLS.
    for (offered, wanted) in [
        (FakeTls::Never, SmtpTls::StartTls),
        (FakeTls::AfterStartTls, SmtpTls::StartTls),
        (FakeTls::AtOnce, SmtpTls::Implicit),
        (FakeTls::Never, SmtpTls::Implicit),
    ] {
        let server = FakeSmtp::start_with(&[], offered).await;
        let refused = send(&secret(wanted, server.port()), PERSON).await;
        assert_eq!(refused.unwrap_err(), "smtp:unreachable");
        assert_eq!(server.attempts(), 1);
        assert_eq!(server.mails().len(), 0);
        assert!(
            !server.commands().iter().any(is_private),
            "{:?}",
            server.commands()
        );
    }
    // The authority of another server, and a name that is not in the certificate.
    let other = FakeSmtp::start(&[]).await;
    for (offered, tls) in [
        (FakeTls::AfterStartTls, SmtpTls::StartTls),
        (FakeTls::AtOnce, SmtpTls::Implicit),
    ] {
        let server = FakeSmtp::start_with(&[], offered).await;
        for (host, file) in [
            ("localhost", other.ca_file()),
            ("127.0.0.1", server.ca_file()),
        ] {
            let settings = SmtpSettings {
                host: host.into(),
                extra_ca_file: Some(file),
                ..secret(tls, server.port())
            };
            let refused = send(&settings, PERSON).await;
            assert_eq!(refused.unwrap_err(), "smtp:unreachable", "{host}");
        }
        assert_eq!(server.attempts(), 2);
        assert!(!server.commands().iter().any(is_private));
    }
    // Offered, and then it fails.
    let cases: [(Say, &str); 3] = [
        (|| Act::Say("454 not now"), "smtp:454"),
        (|| Act::Say("220 go on\r\n250 no TLS"), "smtp:unreachable"),
        (|| Act::Leave, "smtp:unreachable"),
    ];
    for (act, code) in cases {
        let (port, heard) = scripted(move |line| match line {
            "STARTTLS" => act(),
            line => usual(line),
        })
        .await;
        let refused = send(&secret(SmtpTls::StartTls, port), PERSON).await;
        assert_eq!(refused.unwrap_err(), code);
        let heard = heard.lock().unwrap();
        assert!(!heard.iter().any(is_private), "{heard:?}");
    }
}

#[test]
fn settings_that_cannot_work_are_refused_by_name() {
    let refused = |change: fn(&mut SmtpSettings)| {
        let mut settings = settings(25);
        change(&mut settings);
        let error = smtp_mailer(&settings).map(drop);
        assert!(error.is_err(), "{}", settings.from);
        let error = error.unwrap_err().to_string();
        assert!(!error.contains("canary"), "{error}");
        error.split_once(": ").unwrap().0.to_owned()
    };
    for change in [
        (|s| s.from = "canary".into()) as fn(&mut SmtpSettings),
        |s| s.from = String::new(),
        |s| s.from = "canary <a@example.com".into(),
        |s| s.from = "canary <a@example.com>, b@example.com".into(),
        |s| s.from = "a@example.com\r\nBcc: canary@example.com".into(),
        |s| s.from = "canary\r\nBcc: b@example.com <a@example.com>".into(),
        |s| s.from = "\"canary\r\n b\" <a@example.com>".into(),
    ] {
        assert_eq!(refused(change), "smtp.from");
    }
    assert_eq!(
        refused(|s| s.username = Some("canary".into())),
        "smtp.username"
    );
    assert_eq!(
        refused(|s| s.password = Some("canary".into())),
        "smtp.username"
    );
    // Missing, also without TLS. No PEM, a key instead of a certificate, a certificate that is none, and one that is cut off.
    let file = std::env::temp_dir().join(format!("emaigrator-no-ca-{}.pem", Uuid::now_v7()));
    for text in [
        None,
        Some("canary"),
        Some("-----BEGIN PRIVATE KEY-----\nY2FuYXJ5\n-----END PRIVATE KEY-----\n"),
        Some("-----BEGIN CERTIFICATE-----\nY2FuYXJ5\n-----END CERTIFICATE-----\n"),
        Some("-----BEGIN CERTIFICATE-----\nY2FuYXJ5\n"),
    ] {
        if let Some(text) = text {
            fs::write(&file, text).unwrap();
        }
        let mut settings = settings(25);
        settings.extra_ca_file = Some(file.clone());
        if text.is_some() {
            settings.tls = SmtpTls::StartTls;
        }
        let error = smtp_mailer(&settings).map(drop).unwrap_err();
        assert_eq!(
            error.to_string(),
            "smtp.extra_ca_file: cannot be read as a file of certificates",
            "{text:?}"
        );
    }
    fs::remove_file(file).unwrap();
    let mut empty = settings(25);
    (empty.username, empty.password) = (Some(String::new()), Some("".into()));
    assert!(smtp_mailer(&empty).is_ok());
    for from in [
        "a@example.com",
        "EMaigrator <a@example.com>",
        "Équipe <a@example.com>",
    ] {
        let settings = SmtpSettings {
            from: from.into(),
            ..settings(25)
        };
        assert!(smtp_mailer(&settings).is_ok(), "{from}");
    }
}

// The runner

/// Keeps who got what. `Err`: every mail is refused. `None`: no answer before `go`, then a yes.
struct Post {
    mails: Mutex<Vec<Mail>>,
    answer: Option<Result<(), &'static str>>,
    go: Notify,
}

impl Post {
    fn new(answer: Option<Result<(), &'static str>>) -> Arc<Self> {
        Arc::new(Self {
            mails: Mutex::default(),
            answer,
            go: Notify::new(),
        })
    }

    fn count(&self) -> usize {
        self.mails.lock().unwrap().len()
    }
}

#[async_trait]
impl Mailer for Post {
    async fn send(&self, mail: Mail) -> Result<(), MailError> {
        self.mails.lock().unwrap().push(mail);
        match self.answer {
            None => {
                self.go.notified().await;
                Ok(())
            }
            Some(answer) => answer.map_err(|code| MailError {
                class: ErrorClass::Unavailable,
                code: ErrorCode::new(code),
            }),
        }
    }
}

/// Short waits, and a lease that a busy computer keeps.
const QUICK: Timing = Timing {
    lease: LEASE,
    ..FAST
};

fn engine(
    db: &Db,
    fake: &Arc<Fake>,
    post: Option<Arc<Post>>,
    max_mailboxes: usize,
    timing: Timing,
) -> Arc<Engine> {
    let settings = EngineSettings {
        max_mailboxes,
        ..EngineSettings::default()
    };
    Engine::with_timing(
        db.store.clone(),
        fake.clone(),
        post.map(|post| post as Arc<dyn Mailer>),
        settings,
        RetentionSettings::default(),
        "http://localhost:8080".into(),
        timing,
    )
}

/// So many jobs of one user that have just ended, each with its mail in the queue.
async fn ended(db: &Db, jobs: i32) {
    let made = "with u as (insert into users (id, tenant_id, email, password_hash)
             values (gen_random_uuid(), $1, $2, '-')
             on conflict (email) do update set email = excluded.email returning id),
         j as (insert into jobs (id, tenant_id, created_by, status, from_provider, to_provider, run_no, finished_at)
             select gen_random_uuid(), $1, u.id, 'Completed', 'imap', 'graph', 1, now() from u, generate_series(1, $3)
             returning id),
         m as (insert into mailboxes (id, job_id, position, source_account, dest_account, status)
             select gen_random_uuid(), id, 0, $4, $5, 'Completed' from j),
         e as (insert into job_emails (job_id, run_no, status) select id, 1, 'Completed' from j)
         insert into work (id, kind, lane, job_id, run_no, max_attempts, priority)
             select gen_random_uuid(), 'email', 'email:' || id || ':1', id, 1, 20, -10 from j";
    let made = sqlx::query(made)
        .bind(db.tenant.get())
        .bind(PERSON)
        .bind(jobs)
        .bind(A.0)
        .bind(A.1);
    made.execute(&db.pool).await.unwrap();
}

async fn count(db: &Db, query: &'static str) -> i64 {
    sqlx::query_scalar(query).fetch_one(&db.pool).await.unwrap()
}

/// Asks every 10 ms. Fails after 20 s.
async fn until(what: &str, check: impl AsyncFn() -> bool) {
    let wait = async {
        while !check().await {
            sleep(Duration::from_millis(10)).await;
        }
    };
    let came = timeout(Duration::from_secs(20), wait).await;
    assert!(came.is_ok(), "never came: {what}");
}

const SENT: &str = "select count(*) from job_emails where sent_at is not null";
const DONE: &str = "select count(*) from work where kind = 'email' and state = 'done'";

/// With the times of the shipped program: a claimed mail keeps its place for as long as the server is silent.
#[tokio::test]
async fn g56_a_silent_mail_server_takes_no_place_of_a_mailbox() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, &["Inbox"], vec![msg(1)]);
    ended(&db, 5).await;
    let post = Post::new(None);
    let stop = CancellationToken::new();
    let engine = engine(&db, &fake, Some(post.clone()), 1, Timing::default());
    let run = tokio::spawn(engine.run(stop));
    until("two mails on their way", async || post.count() == 2).await;
    let job = approved(&db, &[A]).await;
    assert_eq!(finished(&db, job).await, JobStatus::Completed);
    assert_eq!(post.count(), 2);
    run.abort();
}

#[tokio::test]
async fn a_scan_does_not_wait_behind_the_mails() {
    let db = db().await;
    ended(&db, 3).await;
    let job = ready(&db, &[A]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let mut kinds = Vec::new();
    while let Some(leased) = queue::claim_small(&db.pool, "a", LEASE).await.unwrap() {
        kinds.push(leased.kind);
    }
    let [scan, mail] = [queue::Kind::Preflight, queue::Kind::Email];
    assert_eq!(kinds, [scan, mail, mail, mail]);
}

#[tokio::test]
async fn two_engines_send_each_mail_once() {
    let (db, fake) = (db().await, Fake::new());
    ended(&db, 60).await;
    let post = Post::new(Some(Ok(())));
    let stop = CancellationToken::new();
    let runs = [0, 1].map(|_| {
        let engine = engine(&db, &fake, Some(post.clone()), 8, QUICK);
        tokio::spawn(engine.run(stop.clone()))
    });
    until("60 mails", async || count(&db, DONE).await == 60).await;
    assert_eq!(count(&db, SENT).await, 60);
    let mut texts = BTreeMap::new();
    for mail in post.mails.lock().unwrap().iter() {
        *texts.entry(mail.text.clone()).or_insert(0) += 1;
    }
    assert_eq!(texts.len(), 60);
    assert!(texts.values().all(|&times| times == 1), "{texts:?}");
    stop.cancel();
    for run in runs {
        run.await.unwrap().unwrap();
    }
}

/// The other process answers for the mail from then on.
#[tokio::test]
async fn a_mail_whose_lease_was_lost_is_not_noted() {
    let log = Log::default();
    let _caught = log.catch();
    let (db, fake) = (db().await, Fake::new());
    ended(&db, 1).await;
    let post = Post::new(None);
    let engine = engine(&db, &fake, Some(post.clone()), 1, QUICK);
    let run = tokio::spawn(engine.run(CancellationToken::new()));
    until("a mail on its way", async || post.count() == 1).await;
    sqlx::query("update work set lease_token = gen_random_uuid()")
        .execute(&db.pool)
        .await
        .unwrap();
    post.go.notify_one();
    until("the end of it", async || {
        log.text().contains("lease of a mail")
    })
    .await;
    assert_eq!(count(&db, SENT).await, 0);
    assert_eq!(count(&db, DONE).await, 0);
    run.abort();
}

/// Or the lease could end while the mail server is asked, and the next claim sends the same mail.
#[tokio::test]
async fn a_mail_that_starts_late_is_left_to_the_next_claim() {
    let log = Log::default();
    let _caught = log.catch();
    let (db, fake) = (db().await, Fake::new());
    ended(&db, 1).await;
    let mut slow = db.pool.begin().await.unwrap();
    sqlx::query("lock table job_emails")
        .execute(&mut *slow)
        .await
        .unwrap();
    let post = Post::new(Some(Ok(())));
    let timing = Timing {
        lease: Duration::from_secs(24),
        ..QUICK
    };
    let engine = engine(&db, &fake, Some(post.clone()), 1, timing);
    let run = tokio::spawn(engine.run(CancellationToken::new()));
    until("a quarter of the lease", async || {
        log.text().contains("the lease of an item runs out")
    })
    .await;
    assert_eq!(post.count(), 0);
    run.abort();
}

/// 20 attempts, then never again. The log names the job, and no address.
#[tokio::test]
async fn a_mail_is_given_up_after_20_attempts() {
    let log = Log::default();
    let _caught = log.catch();
    let (db, fake) = (db().await, Fake::new());
    ended(&db, 1).await;
    let post = Post::new(Some(Err("smtp:550")));
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine(&db, &fake, Some(post.clone()), 8, QUICK).run(stop.clone()));
    let dead = "select count(*) from work where state = 'dead' and last_error = 'smtp:550'";
    until("the last attempt", async || count(&db, dead).await == 1).await;
    ended(&db, 1).await;
    until("a later mail", async || {
        count(&db, "select count(*) from work where attempt > 0").await == 2
    })
    .await;
    stop.cancel();
    run.await.unwrap().unwrap();
    let job: Uuid = sqlx::query_scalar("select job_id from work where state = 'dead'")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let of_the_first = post
        .mails
        .lock()
        .unwrap()
        .iter()
        .filter(|mail| mail.text.contains(&job.to_string()))
        .count();
    assert_eq!(of_the_first, 20);
    assert_eq!(count(&db, SENT).await, 0);
    let text = log.text();
    assert_eq!(text.matches("given_up=true").count(), 1);
    assert!(text.contains("smtp:550") && text.contains(&job.to_string()));
    for private in [PERSON, A.0, A.1] {
        assert!(!text.contains(private), "{private}");
    }
}

/// The command line: the job of a person is not over before its mail had a try, and one try is all it waits for.
#[tokio::test]
async fn a_run_of_one_job_tries_its_mail_once() {
    for (answer, sent) in [(Ok(()), 1), (Err("smtp:unreachable"), 0)] {
        let (db, fake) = (db().await, Fake::new());
        fake.put(A.0, &["Inbox"], vec![msg(1)]);
        // Somebody else's mail is not touched.
        ended(&db, 1).await;
        let job = approved(&db, &[A]).await;
        sqlx::query("update jobs set created_by = (select id from users) where id = $1")
            .bind(job)
            .execute(&db.pool)
            .await
            .unwrap();
        let post = Post::new(Some(answer));
        let timing = Timing {
            unit_waits: [Duration::from_hours(1); 4],
            ..QUICK
        };
        let engine = engine(&db, &fake, Some(post.clone()), 8, timing);
        let ended = engine.run_job(job, CancellationToken::new()).await.unwrap();
        assert_eq!(ended, JobStatus::Completed);
        assert_eq!(post.count(), 1);
        assert_eq!(count(&db, SENT).await, sent);
    }
}

#[tokio::test]
async fn without_a_mail_server_the_log_says_so_once() {
    let log = Log::default();
    let _caught = log.catch();
    let (db, fake) = (db().await, Fake::new());
    ended(&db, 3).await;
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine(&db, &fake, None, 8, QUICK).run(stop.clone()));
    until("three items", async || count(&db, DONE).await == 3).await;
    assert_eq!(count(&db, SENT).await, 0);
    stop.cancel();
    run.await.unwrap().unwrap();
    assert_eq!(log.text().matches("no mail is sent").count(), 1);
}
