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
const B: (&str, &str) = ("b@old.example.com", "y@new.example.com");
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
        id: "run-7".into(),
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
    /// After 20 seconds.
    Late(&'static str),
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
                    let act = act(line.trim_end());
                    if matches!(act, Act::Late(_)) {
                        sleep(Duration::from_secs(20)).await;
                    }
                    match act {
                        Act::Say(text) | Act::Late(text) => {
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
            "Auto-Submitted",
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
    for line in [
        "Message-ID: <run-7@example.com>",
        "Auto-Submitted: auto-generated",
    ] {
        assert!(head.lines().any(|found| found == line), "{head}");
    }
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

/// Some servers know no other way to sign in.
#[tokio::test]
async fn a_server_that_offers_only_login_gets_the_name_and_the_password() {
    let (port, heard) = scripted(|line| match line {
        "AUTH LOGIN" => Act::Say("334 VXNlcm5hbWU6"),
        "dXNlcg==" => Act::Say("334 UGFzc3dvcmQ6"),
        "cGFzc3dvcmQ=" => Act::Say("235 welcome"),
        line if line.starts_with("EHLO") => Act::Say("250-hello\r\n250 AUTH LOGIN"),
        line if line.starts_with("AUTH") => Act::Say("504 not this one"),
        line => usual(line),
    })
    .await;
    let settings = SmtpSettings {
        username: Some("user".into()),
        password: Some("password".into()),
        ..settings(port)
    };
    send(&settings, PERSON).await.unwrap();
    let heard = heard.lock().unwrap();
    assert!(heard.contains(&"cGFzc3dvcmQ=".to_owned()), "{heard:?}");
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
    let commands = server.commands();
    for line in [
        "MAIL FROM:<noreply@example.com> SMTPUTF8 BODY=8BITMIME",
        "RCPT TO:<jürgen@bücher.example>",
    ] {
        assert!(commands.iter().any(|said| said == line), "{commands:?}");
    }
    for (from, id) in [
        ("a@bücher.example", "<run-7@xn--bcher-kva.example>"),
        ("a@[192.0.2.1]", "<run-7@[192.0.2.1]>"),
    ] {
        let settings = SmtpSettings {
            from: from.into(),
            ..settings.clone()
        };
        send(&settings, PERSON).await.unwrap();
        let mails = server.mails();
        let line = format!("Message-ID: {id}\r\n");
        assert!(mails.last().unwrap().contains(&line), "{mails:?}");
    }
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
    let cases: [(&str, Say, &str); 11] = [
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
        ("AUTH", || Act::Leave, "smtp:sign-in"),
        ("AUTH", || Act::Say("password-canary-8812"), "smtp:sign-in"),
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
        (".", || Act::Say("554 no password-canary-8812"), "smtp:554"),
        (".", || Act::Say("password-canary-8812"), "smtp:no-answer"),
        (".", || Act::Leave, "smtp:no-answer"),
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
    // Small jumps, or it would jump over the limit while a line is on the wire.
    tokio::spawn(async {
        loop {
            sleep(Duration::from_millis(1)).await;
        }
    });
    for (silent_at, code) in [
        (START, "smtp:unreachable"),
        ("EHLO", "smtp:unreachable"),
        ("AUTH", "smtp:unreachable"),
        ("DATA", "smtp:unreachable"),
        (".", "smtp:no-answer"),
    ] {
        let (port, _) = scripted(move |line| match line.split(' ').next().unwrap() {
            word if word == silent_at => Act::Nothing,
            // The time before counts.
            "RCPT" => Act::Late("250 ok"),
            _ => usual(line),
        })
        .await;
        let settings = SmtpSettings {
            username: Some("user".into()),
            password: Some("password".into()),
            ..settings(port)
        };
        let since = Instant::now();
        let refused = send(&settings, PERSON).await;
        assert_eq!(refused.unwrap_err(), code, "{silent_at}");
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
        assert_eq!(refused.unwrap_err(), "smtp:starttls");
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
            assert_eq!(refused.unwrap_err(), "smtp:starttls", "{host}");
        }
        assert_eq!(server.attempts(), 2);
        assert!(!server.commands().iter().any(is_private));
    }
    // Nobody listens there, so the certificate is not the problem.
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    for tls in [SmtpTls::StartTls, SmtpTls::Implicit] {
        let refused = send(&secret(tls, port), PERSON).await;
        assert_eq!(refused.unwrap_err(), "smtp:unreachable");
    }
    // Offered, and then it fails.
    let cases: [(Say, &str); 3] = [
        (|| Act::Say("454 not now"), "smtp:454"),
        (|| Act::Say("220 go on\r\n250 no TLS"), "smtp:starttls"),
        (|| Act::Leave, "smtp:starttls"),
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
        // In two parts: no file of the repository may hold the first line of a private key (G-91).
        Some(concat!(
            "-----BEGIN PRIVATE",
            " KEY-----\nY2FuYXJ5\n-----END PRIVATE KEY-----\n"
        )),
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
    mailer: Option<Arc<impl Mailer + 'static>>,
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
        mailer.map(|mailer| mailer as Arc<dyn Mailer>),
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
    until("a mail on its way", async || post.count() == 1).await;
    // Not `approved`: it takes the scan itself, and the engine can be faster.
    let job = ready(&db, &[A]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    until("the end of the scan", async || {
        db.store.job(db.me, job).await.unwrap().status == JobStatus::AwaitingApproval
    })
    .await;
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    assert_eq!(finished(&db, job).await, JobStatus::Completed);
    assert_eq!(post.count(), 1);
    run.abort();
}

#[tokio::test]
async fn g56_a_silent_mail_server_does_not_hold_up_a_scan() {
    let (db, fake) = (db().await, Fake::new());
    for (account, _) in [A, B] {
        fake.put(account, &["Inbox"], vec![msg(1)]);
    }
    let block = fake.block("open Inbox 1");
    approved(&db, &[A]).await;
    let post = Post::new(None);
    let engine = engine(&db, &fake, Some(post.clone()), 1, Timing::default());
    let run = tokio::spawn(engine.run(CancellationToken::new()));
    block.reached().await;
    ended(&db, 2).await;
    until("a mail on its way", async || post.count() == 1).await;
    let job = ready(&db, &[B]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    until("the end of the scan", async || {
        db.store.job(db.me, job).await.unwrap().status == JobStatus::AwaitingApproval
    })
    .await;
    assert_eq!(post.count(), 1);
    run.abort();
}

/// The next one goes out when the first has ended, not at the next look at the queue.
#[tokio::test]
async fn mails_go_out_one_after_another() {
    let (db, fake) = (db().await, Fake::new());
    ended(&db, 3).await;
    let post = Post::new(None);
    let timing = Timing {
        poll: Duration::from_hours(1),
        ..QUICK
    };
    let engine = engine(&db, &fake, Some(post.clone()), 1, timing);
    let run = tokio::spawn(engine.run(CancellationToken::new()));
    for sent in 1..=3 {
        until("the next mail", async || post.count() == sent).await;
        post.go.notify_one();
    }
    until("three mails", async || count(&db, SENT).await == 3).await;
    run.abort();
}

/// Neither for the service nor for the command line. The next start sends the mail at once.
#[tokio::test]
async fn g56_a_stop_does_not_wait_for_a_mail_server() {
    let stopped = async |alone: bool| {
        let (db, fake) = (db().await, Fake::new());
        fake.put(A.0, &["Inbox"], vec![msg(1)]);
        let job = approved(&db, &[A]).await;
        started_by_person(&db, job).await;
        // Without the limit of the mail the stop would wait for an hour.
        let timing = Timing {
            shutdown: Duration::from_hours(1),
            unit_waits: [Duration::from_hours(1); 4],
            ..QUICK
        };
        let (post, stop) = (Post::new(None), CancellationToken::new());
        let first = engine(&db, &fake, Some(post.clone()), 1, timing);
        let run = async {
            if alone {
                let ended = first.run_job(job, stop.clone()).await.unwrap();
                assert_eq!(ended, JobStatus::Completed);
            } else {
                first.run(stop.clone()).await.unwrap();
            }
        };
        let act = async {
            until("a mail on its way", async || post.count() == 1).await;
            stop.cancel();
        };
        let ended = timeout(Duration::from_mins(2), async { tokio::join!(run, act) }).await;
        assert!(ended.is_ok(), "the stop waits, alone: {alone}");
        let back =
            "select count(*) from work where kind = 'email' and state = 'ready' and attempt = 0
            and last_error is null and run_at <= now()";
        assert_eq!(count(&db, back).await, 1, "alone: {alone}");
        assert_eq!(count(&db, SENT).await, 0);

        let post = Post::new(Some(Ok(())));
        let next = engine(&db, &fake, Some(post.clone()), 1, timing);
        let run = tokio::spawn(next.run(CancellationToken::new()));
        until("the mail", async || count(&db, SENT).await == 1).await;
        assert_eq!(post.count(), 1);
        run.abort();
    };
    tokio::join!(stopped(false), stopped(true));
}

/// Says yes a moment after the stop.
struct AfterStop(CancellationToken, Notify);

#[async_trait]
impl Mailer for AfterStop {
    async fn send(&self, _: Mail) -> Result<(), MailError> {
        self.1.notify_one();
        self.0.cancelled().await;
        sleep(Duration::from_millis(50)).await;
        Ok(())
    }
}

#[tokio::test]
async fn a_mail_that_is_taken_right_after_a_stop_is_noted() {
    let (db, fake) = (db().await, Fake::new());
    ended(&db, 1).await;
    let stop = CancellationToken::new();
    let mailer = Arc::new(AfterStop(stop.clone(), Notify::new()));
    let run = tokio::spawn(engine(&db, &fake, Some(mailer.clone()), 1, QUICK).run(stop.clone()));
    mailer.1.notified().await;
    stop.cancel();
    run.await.unwrap().unwrap();
    assert_eq!(count(&db, SENT).await, 1);
    assert_eq!(count(&db, DONE).await, 1);
}

/// It may have arrived. So there is one more try, and only when nothing was tried before.
#[tokio::test]
async fn a_mail_without_an_answer_is_tried_twice_at_most() {
    for (tried_before, mails) in [(0, 2), (1, 1)] {
        let log = Log::default();
        let _caught = log.catch();
        let (db, fake) = (db().await, Fake::new());
        ended(&db, 1).await;
        sqlx::query("update work set attempt = $1")
            .bind(tried_before)
            .execute(&db.pool)
            .await
            .unwrap();
        let post = Post::new(Some(Err("smtp:no-answer")));
        let stop = CancellationToken::new();
        let run = tokio::spawn(engine(&db, &fake, Some(post.clone()), 1, QUICK).run(stop.clone()));
        until("the end of the mail", async || {
            count(
                &db,
                "select count(*) from work where state in ('done', 'dead')",
            )
            .await
                == 1
        })
        .await;
        stop.cancel();
        run.await.unwrap().unwrap();
        assert_eq!(count(&db, SENT).await, 0);
        let sent = post.mails.lock().unwrap();
        assert_eq!(sent.len(), mails);
        assert_eq!(sent[0].id, sent[mails - 1].id);
        let text = log.text();
        assert_eq!(text.matches("smtp:no-answer").count(), mails, "{text}");
        assert_eq!(text.matches("given_up=true").count(), 1, "{text}");
    }
}

#[tokio::test]
async fn the_first_retry_comes_after_the_first_wait() {
    let (db, fake) = (db().await, Fake::new());
    ended(&db, 1).await;
    let post = Post::new(Some(Err("smtp:451")));
    let hour = Duration::from_hours(1);
    let timing = Timing {
        unit_waits: [Duration::from_millis(1), hour, hour, hour],
        ..QUICK
    };
    let engine = engine(&db, &fake, Some(post.clone()), 1, timing);
    let run = tokio::spawn(engine.run(CancellationToken::new()));
    until("the second wait", async || {
        let waits = "select count(*) from work where attempt = 2 and run_at > now() + interval '50 minutes'";
        count(&db, waits).await == 1
    })
    .await;
    assert_eq!(post.count(), 2);
    run.abort();
}

async fn started_by_person(db: &Db, job: Uuid) {
    let user = "with u as (insert into users (id, tenant_id, email, password_hash)
             values (gen_random_uuid(), $1, $2, '-')
             on conflict (email) do update set email = excluded.email returning id)
         update jobs set created_by = u.id from u where jobs.id = $3";
    let user = sqlx::query(user).bind(db.tenant.get()).bind(PERSON);
    user.bind(job).execute(&db.pool).await.unwrap();
}

/// The person must not think that all of them were copied.
#[tokio::test]
async fn a_mail_says_how_many_mailboxes_are_not_finished() {
    let (one, two, refused) = (&[B][..], &[A, B][..], "source b@old.example.com");
    let cases = [
        (
            two,
            false,
            ("Needs your attention", "needs your attention"),
            "1 of 2",
            1,
        ),
        (one, false, ("Failed", "failed"), "1 of 1", 0),
        (two, true, ("Cancelled", "was cancelled"), "2 of 2", 0),
    ];
    for (pairs, cancelled, (status, end), unfinished, copied) in cases {
        let (db, fake) = (db().await, Fake::new());
        for (account, _) in [A, B] {
            fake.put(account, &["Inbox"], vec![msg(1)]);
        }
        let error = MailError {
            class: ErrorClass::Fatal,
            code: ErrorCode::new("imap:auth-failed"),
        };
        fake.fail(refused, usize::MAX, error);
        let job = approved(&db, pairs).await;
        started_by_person(&db, job).await;
        if cancelled {
            db.store.cancel(db.me, job).await.unwrap();
        }
        let post = Post::new(Some(Ok(())));
        let engine = engine(&db, &fake, Some(post.clone()), 1, QUICK);
        let run = tokio::spawn(engine.run(CancellationToken::new()));
        until("the mail", async || post.count() == 1).await;
        run.abort();
        let text = post.mails.lock().unwrap()[0].text.clone();
        let expected = format!(
            "Your migration from IMAP to Microsoft 365 {end}.\n\nStatus: {status}\n\
             Mailboxes not finished: {unfinished}\nCopied: {copied}\nAlready there: 0\nFailed: 0\n\n\
             Results and report: http://localhost:8080/migrations/{job}/results\n"
        );
        assert_eq!(text, expected);
    }
}

/// The check cannot always tell apart mail that both had, so the mail does not call it complete.
#[tokio::test]
async fn a_mail_says_when_two_old_mailboxes_went_into_one() {
    // Only A to Z are the same letter in both sizes: the rule of the page and of the scan.
    let team = ["team@new.example.com", "TEAM@new.example.com"];
    let letters = ["\u{e4}@new.example.com", "\u{c4}@new.example.com"];
    let cases = [
        (team, 1, "Completed", Some("Needs your attention")),
        (letters, 1, "Completed", None),
        // Nothing came from the second one.
        (team, 0, "Completed", None),
        // The results page has the reason, and the mail does not say that all is there.
        (team, 1, "Failed", None),
        (team, 1, "Cancelled", None),
    ];
    for (dests, second_total, end, shared) in cases {
        let (db, fake) = (db().await, Fake::new());
        ended(&db, 1).await;
        let second = "insert into mailboxes (id, job_id, position, source_account, dest_account, status)
             select gen_random_uuid(), job_id, 1, 'second@old.example.com', $1, 'Completed' from mailboxes";
        let second = sqlx::query(second).bind(dests[1]);
        second.execute(&db.pool).await.unwrap();
        let first = "with e as (update job_emails set status = $3)
             update mailboxes set total = case position when 0 then 1 else $2 end, dest_account = case position when 0 then $1 else dest_account end";
        let first = sqlx::query(first)
            .bind(dests[0])
            .bind(second_total)
            .bind(end);
        first.execute(&db.pool).await.unwrap();
        // Else the mail says that nothing was copied.
        sqlx::query("insert into folders (mailbox_id, source_path, native, dest_path) select id, '[\"Inbox\"]', 'Inbox', '[\"Inbox\"]' from mailboxes")
            .execute(&db.pool)
            .await
            .unwrap();
        let post = Post::new(Some(Ok(())));
        let engine = engine(&db, &fake, Some(post.clone()), 1, QUICK);
        let run = tokio::spawn(engine.run(CancellationToken::new()));
        until("the mail", async || post.count() == 1).await;
        run.abort();
        let text = post.mails.lock().unwrap()[0].text.clone();
        let line = "More than one old mailbox went into the same new one. Compare by hand the mail that more than one of them had. The results page says how.\n";
        assert_eq!(text.contains(line), shared.is_some(), "{text}");
        let status = shared.unwrap_or(if end == "Completed" { "Complete" } else { end });
        assert!(text.contains(&format!("Status: {status}\n")), "{text}");
    }
}

#[tokio::test]
async fn a_scan_does_not_wait_behind_the_mails() {
    let db = db().await;
    ended(&db, 3).await;
    let job = ready(&db, &[A]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let claim = async |also_mail| {
        let claimed = queue::claim_small(&db.pool, "a", LEASE, also_mail).await;
        claimed.unwrap().map(|leased| leased.kind)
    };
    let [scan, mail] = [queue::Kind::Preflight, queue::Kind::Email];
    assert_eq!(claim(true).await, Some(scan));
    assert_eq!(claim(false).await, None);
    for _ in 0..3 {
        assert_eq!(claim(true).await, Some(mail));
    }
    assert_eq!(claim(true).await, None);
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
        started_by_person(&db, job).await;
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
    let run = tokio::spawn(engine(&db, &fake, None::<Arc<Post>>, 8, QUICK).run(stop.clone()));
    until("three items", async || count(&db, DONE).await == 3).await;
    assert_eq!(count(&db, SENT).await, 0);
    stop.cancel();
    run.await.unwrap().unwrap();
    assert_eq!(log.text().matches("no mail is sent").count(), 1);
}
