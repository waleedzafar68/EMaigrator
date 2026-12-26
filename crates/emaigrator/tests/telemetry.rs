//! What leaves the process: the log on standard error, and spans when a collector is set. None of it
//! holds an address, a password or a subject.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

#[path = "../../engine/tests/common/mod.rs"]
mod common;

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::Command,
    sync::Arc,
};

use common::{Db, Fake, Log, approved, db, imap, msg, ready, run_to_end, scope, tested};
use emaigrator::telemetry::{init, subscriber};
use emaigrator_connectors::Credential;
use emaigrator_core::{AuthMethod, ErrorClass, ErrorCode, JobStatus, MailError, TelemetrySettings};
use emaigrator_engine::{NewConnection, Scope};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

const OLD: &str = "canary-7319@example.com";
const NEW: &str = "x@new.example.com";
const PASSWORD: &str = "pw-canary-7319";
/// Says that this process is the child that `child_logs_one_event` describes.
const CHILD: &str = "TELEMETRY_CHILD";
/// The `otlp_endpoint` of the child, when it has one.
const ENDPOINT: &str = "TELEMETRY_ENDPOINT";

async fn collector() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    server
}

/// This test binary again, as the child. `(stdout, stderr)`.
fn child(env: &[(&str, &str)]) -> (String, String) {
    let ran = Command::new(std::env::current_exe().unwrap())
        .args(["child_logs_one_event", "--exact", "--nocapture"])
        .env(CHILD, "1")
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    assert!(ran.status.success(), "{}", text(ran.stderr));
    (text(ran.stdout), text(ran.stderr))
}

/// Not a test of its own: `core_new_2…` and `g47_a_run…` start it in a process of its own, because
/// `init` can be called once.
#[test]
fn child_logs_one_event() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    let settings = TelemetrySettings {
        otlp_endpoint: std::env::var(ENDPOINT).ok(),
        ..TelemetrySettings::default()
    };
    let telemetry = init(&settings, false).unwrap();
    // A span, so that a trace export that should not be there would have something to send.
    tracing::info_span!(target: "emaigrator", "child")
        .in_scope(|| tracing::info!(target: "emaigrator", "one event"));
    let caught = std::panic::catch_unwind(|| panic!("{PASSWORD}"));
    assert!(caught.is_err());
    drop(telemetry);
}

#[tokio::test]
async fn core_new_2_a_secret_value_reaches_no_output() {
    let credential = Credential {
        auth: AuthMethod::ImapBasic,
        secret: PASSWORD.into(),
    };
    let secrets = common::secret_settings(Some(PASSWORD), &[PASSWORD]);
    let log = Log::default();
    let writer = log.clone();
    let settings = TelemetrySettings::default();
    let first = subscriber(&settings, false, move || writer.clone());
    tracing::subscriber::with_default(first, || {
        tracing::info!(target: "emaigrator", "{credential:?} {secrets:?}");
    });
    let text = log.text();
    assert!(text.contains("[REDACTED]"), "{text}");
    assert!(!text.contains(PASSWORD), "{text}");
    assert_eq!(text.lines().count(), 1, "{text}");

    let as_json = TelemetrySettings {
        json_logs: true,
        ..TelemetrySettings::default()
    };
    let log = Log::default();
    let writer = log.clone();
    let lines = subscriber(&as_json, false, move || writer.clone());
    tracing::subscriber::with_default(lines, || {
        tracing::info!(target: "emaigrator", "one event");
    });
    assert!(log.text().starts_with('{'), "{}", log.text());

    // Refused before anything is set, and without the value.
    for address in [
        "collector-7319:4318",
        "grpc://collector-7319:4317",
        "http://user@collector-7319:4318",
        "http://:pw@collector-7319:4318",
        "http://collector-7319:4318?key=x",
        "http://collector-7319:4318#x",
        "http://collector-7319:4318/v1/traces",
        "http://collector-7319:4318/otlp/v1/traces/",
    ] {
        let bad = TelemetrySettings {
            otlp_endpoint: Some(address.into()),
            ..TelemetrySettings::default()
        };
        let refused = init(&bad, false).err();
        assert_eq!(
            refused.as_deref(),
            Some("telemetry.otlp_endpoint: is not an address such as http://host:4318"),
            "{address}"
        );
    }
    // An empty one means off.
    child(&[(ENDPOINT, "")]);

    let (out, errors) = child(&[]);
    assert!(!out.contains("one event"), "{out}");
    assert!(!out.contains(PASSWORD), "{out}");
    let lines: Vec<&str> = errors.lines().collect();
    assert_eq!(lines.len(), 2, "{errors}");
    assert!(lines[0].contains("one event"), "{errors}");
    assert!(lines[1].contains("ERROR"), "{errors}");
    assert!(
        lines[1].contains("telemetry.rs") && lines[1].contains("line="),
        "{errors}"
    );
    assert!(!errors.contains(PASSWORD), "{errors}");
}

#[tokio::test]
async fn g47_a_run_sends_the_mailbox_span_to_the_trace_endpoint() {
    let (server, other) = (collector().await, collector().await);
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut settings = TelemetrySettings {
        otlp_endpoint: Some(format!("{}/", server.uri())),
        metrics_listen: Some(taken.local_addr().unwrap()),
        ..TelemetrySettings::default()
    };
    let refused = init(&settings, false).err().unwrap();
    assert!(
        refused.starts_with("telemetry.metrics_listen: "),
        "{refused}"
    );
    // Free again, and nothing is set yet.
    drop(taken);
    let telemetry = init(&settings, false).unwrap();
    // The hook of `init` hides the message of a failed assert. The one of Rust comes back.
    drop(std::panic::take_hook());
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["Inbox"], vec![msg(1)]);
    let job = ready(&db, &[(OLD, NEW)]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let scanned = common::engine(&db, &fake).run_job(job, CancellationToken::new());
    assert_eq!(scanned.await.unwrap(), JobStatus::AwaitingApproval);
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    // The counters are on the page of `metrics_listen`.
    let address = settings.metrics_listen.take().unwrap();
    let page = tokio::task::spawn_blocking(move || {
        let mut page = TcpStream::connect(address).unwrap();
        let ask = "GET /metrics HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
        page.write_all(ask.as_bytes()).unwrap();
        let mut text = String::new();
        page.read_to_string(&mut text).unwrap();
        text
    });
    let page = page.await.unwrap();
    assert!(
        page.contains("\nemaigrator_messages_migrated 1\n"),
        "{page}"
    );
    drop(telemetry);

    let requests = server.received_requests().await.unwrap();
    assert!(!requests.is_empty(), "nothing was sent");
    let holds = |body: &[u8], text: &str| body.windows(text.len()).any(|at| at == text.as_bytes());
    for request in &requests {
        assert_eq!(request.method.as_str(), "POST");
        assert_eq!(request.url.path(), "/v1/traces");
        assert!(!holds(&request.body, "canary-7319"));
        // Traces only: the lines of the log stay on standard error (R-40).
        assert!(!holds(&request.body, "mailbox finished"));
    }
    let sent = |text: &str| requests.iter().any(|r| holds(&r.body, text));
    assert!(sent("emaigrator"));
    // The name of a span, as protobuf writes it: field 5, its length, the text.
    assert!(sent("*\u{7}mailbox") && sent("*\u{4}scan"));
    assert!(sent(&job.to_string()));

    // No `OTEL_` variable stops the export or adds to it.
    let third = collector().await;
    child(&[
        (ENDPOINT, &third.uri()),
        ("OTEL_TRACES_SAMPLER", "always_off"),
        ("OTEL_RESOURCE_ATTRIBUTES", "owner=attribute-7319"),
    ]);
    let requests = third.received_requests().await.unwrap();
    assert!(
        !requests.is_empty(),
        "the sampler of the environment was used"
    );
    for request in &requests {
        assert!(!holds(&request.body, "attribute-7319"));
    }

    child(&[
        ("OTEL_EXPORTER_OTLP_ENDPOINT", &other.uri()),
        ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", &other.uri()),
    ]);
    assert!(other.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn g50_default_logs_hold_no_sql_and_no_double_line() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["Inbox"], (1..=10).map(msg).collect());
    let job = approved(&db, &[(OLD, NEW)]).await;
    // The first claim gives the mailbox back: that is no end of it.
    let away = failure(ErrorClass::Transient { retry_after: None }, "imap:timeout");
    fake.fail(&format!("source {OLD}"), 4, away);
    let log = Log::default();
    let writer = log.clone();
    let settings = TelemetrySettings::default();
    let defaults = subscriber(&settings, false, move || writer.clone());
    let guard = tracing::subscriber::set_default(defaults);
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    sqlx::query("select pg_sleep(1.1)")
        .execute(db.store.pool())
        .await
        .unwrap();
    drop(guard);

    let text = log.text().to_lowercase();
    for sql in ["select ", "insert into", "update ", "pg_sleep"] {
        assert!(!text.contains(sql), "{sql}: {text}");
    }
    assert_eq!(text.matches("mailbox finished").count(), 1, "{text}");
    assert_eq!(text.matches("work on a mailbox ended").count(), 1, "{text}");
    let mailbox = db.store.mailboxes(db.me, job).await.unwrap()[0].id;
    let span = format!("mailbox{{job={job} mailbox={mailbox} run=1}}");
    assert!(text.contains(&span), "{span}: {text}");
    // A debug line of ours is for `verbose` only.
    assert!(!text.contains("mailbox claimed"), "{text}");

    // The filter itself: `warn,emaigrator=info`, with `verbose` `warn,emaigrator=debug`.
    for (verbose, shown) in [(false, "ace"), (true, "abce")] {
        let log = Log::default();
        let writer = log.clone();
        let found = subscriber(&settings, verbose, move || writer.clone());
        tracing::subscriber::with_default(found, || {
            tracing::info!(target: "emaigrator_engine", "a");
            tracing::debug!(target: "emaigrator_engine", "b");
            tracing::warn!(target: "sqlx", "c");
            tracing::info!(target: "sqlx", "d");
            tracing::error!(target: "sqlx", "e");
        });
        let text = log.text();
        let found: String = text
            .lines()
            .filter_map(|line| line.chars().last())
            .collect();
        assert_eq!(found, shown, "{text}");
    }
}

fn failure(class: ErrorClass, code: &str) -> MailError {
    MailError {
        class,
        code: ErrorCode::new(code),
    }
}

/// An approved job whose source address, password and one subject are canaries, and whose subjects
/// are stored.
async fn canary_job(db: &Db, fake: &Arc<Fake>) -> Uuid {
    let mut first = msg(1);
    first.subject = "subject-canary-7319".into();
    fake.put(OLD, &["Inbox"], vec![first, msg(2)]);
    let job = ready(db, &[(OLD, NEW)]).await;
    let own = NewConnection {
        secret: Some(PASSWORD.into()),
        ..imap(OLD)
    };
    db.store
        .set_connection(db.me, job, own.clone())
        .await
        .unwrap();
    assert!(tested(db, job, &own, Ok(())).await);
    let stored = Scope {
        store_subjects: true,
        ..scope(&[(OLD, NEW)])
    };
    db.store.set_scope(db.me, job, stored).await.unwrap();
    db.store.start_preflight(db.me, job).await.unwrap();
    let engine = common::engine(db, fake);
    let scanned = engine.run_job(job, CancellationToken::new());
    assert_eq!(scanned.await.unwrap(), JobStatus::AwaitingApproval);
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    job
}

#[tokio::test]
async fn g88_no_address_password_or_subject_reaches_the_log() {
    let log = Log::default();
    let guard = log.catch();
    for (fault, ends) in [
        (None, JobStatus::Completed),
        (
            Some((
                format!("source {OLD}"),
                failure(ErrorClass::Fatal, "imap:auth-failed"),
            )),
            JobStatus::Failed,
        ),
        (
            Some((
                "write 1".to_owned(),
                failure(ErrorClass::Rejected, "imap:command-no"),
            )),
            JobStatus::Partial,
        ),
    ] {
        let (db, fake) = (db().await, Fake::new());
        let job = canary_job(&db, &fake).await;
        if let Some((call, error)) = fault {
            fake.fail(&call, 1, error);
        }
        assert_eq!(run_to_end(&db, &fake, job).await, ends);
        let used = (OLD.to_owned(), PASSWORD.to_owned());
        assert!(
            fake.sign_ins().contains(&used),
            "the canaries were not used"
        );
    }
    drop(guard);

    let text = log.text();
    assert!(text.contains("mailbox claimed"), "{text}");
    let leaked: Vec<&str> = text.lines().filter(|l| l.contains("canary-7319")).collect();
    assert!(leaked.is_empty(), "{leaked:#?}");
}
