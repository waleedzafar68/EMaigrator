//! What `runner.rs` leaves open: the test of a connection, a lease that somebody else has, a lost
//! answer, several messages in progress, and folders without mail.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::time::Duration;

use common::{Db, Fake, approved, awaiting, db, engine, engine_with, msg, ready, run_to_end};
use emaigrator_core::{
    EngineSettings, ErrorClass, ErrorCode, JobStatus, MailError, ProviderId, Side,
};
use emaigrator_engine::StoreError;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const INBOX: &[&str] = &["Inbox"];

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

async fn until(check: impl AsyncFn() -> bool) {
    let wait = async {
        while !check().await {
            sleep(ms(10)).await;
        }
    };
    timeout(ms(10_000), wait).await.unwrap();
}

/// Status of each ledger row of the job, in the order of the messages.
async fn rows(db: &Db, job: Uuid) -> Vec<String> {
    let rows = "select l.status from ledger l join mailboxes m on m.id = l.mailbox_id
                where m.job_id = $1 order by l.source_ref";
    let rows = sqlx::query_scalar(rows).bind(job).fetch_all(&db.pool);
    rows.await.unwrap()
}

async fn item(db: &Db, job: Uuid) -> String {
    let state = "select state from work where job_id = $1 and kind = 'mailbox'";
    let state = sqlx::query_scalar(state).bind(job).fetch_one(&db.pool);
    state.await.unwrap()
}

fn writes(fake: &Fake) -> Vec<String> {
    let mut writes = fake.journal();
    writes.retain(|call| call.starts_with("write"));
    writes.sort();
    writes
}

#[tokio::test]
async fn a_connection_is_tested_with_its_own_mailbox_or_the_first_pair() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, vec![]);
    let job = ready(&db, &[A]).await;
    let engine = engine(&db, &fake);
    let is_tested = async |side: &str| {
        let ok = "select test_ok from connections where job_id = $1 and side = $2";
        let ok = sqlx::query_scalar::<_, bool>(ok).bind(job).bind(side);
        ok.fetch_one(&db.pool).await.unwrap()
    };

    let probe = engine.test_connection(db.me, job, Side::From).await;
    assert_eq!(probe.unwrap().unwrap().folders, 1);
    let probe = engine.test_connection(db.me, job, Side::To).await;
    assert_eq!(probe.unwrap().unwrap().folders, 0);
    let probes = ["probe a@old.example.com", "probe x@new.example.com"];
    assert_eq!(fake.journal(), probes);

    let refused = ErrorCode::new("imap:auth-failed");
    let error = MailError {
        class: ErrorClass::Fatal,
        code: refused.clone(),
    };
    fake.fail(probes[0], 1, error);
    assert!(is_tested("from").await);
    let probe = engine.test_connection(db.me, job, Side::From).await;
    assert_eq!(probe.unwrap().unwrap_err(), refused);
    assert!(!is_tested("from").await);

    let gone = sqlx::query("delete from credentials where job_id = $1").bind(job);
    gone.execute(&db.pool).await.unwrap();
    let probe = engine.test_connection(db.me, job, Side::From).await;
    let unreadable = ErrorCode::new("engine:secret-unreadable");
    assert_eq!(probe.unwrap().unwrap_err(), unreadable);

    let empty = db.store.create_job(db.tenant, None).await.unwrap().id;
    let probe = engine.test_connection(db.me, empty, Side::From).await;
    assert!(matches!(
        probe,
        Err(StoreError::NotReady("CONNECTION_NOT_TESTED"))
    ));
    let (from, to) = (ProviderId::Imap, ProviderId::Graph);
    let saved = db.store.set_providers(db.me, empty, from, to).await;
    saved.unwrap();
    let connection = common::graph();
    db.store
        .set_connection(db.me, empty, connection)
        .await
        .unwrap();
    let probe = engine.test_connection(db.me, empty, Side::To).await;
    assert!(matches!(probe, Err(StoreError::NotReady("NO_MAILBOXES"))));
}

#[tokio::test]
async fn a_worker_without_its_lease_writes_nothing_more() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, (1..=3).map(msg).collect());
    let job = approved(&db, &[A]).await;
    let block = fake.block("write 2");
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine(&db, &fake).run(stop.clone()));
    block.reached().await;
    let steal =
        "update work set lease_token = gen_random_uuid(), lease_until = now() + interval '1 hour'
                 where job_id = $1 and state = 'leased'";
    sqlx::query(steal)
        .bind(job)
        .execute(&db.pool)
        .await
        .unwrap();
    assert!(block.is_waiting());
    // The fence would stop only the ledger. The guard drops the request itself.
    until(async || !block.is_waiting()).await;
    drop(block);
    sleep(ms(300)).await;
    assert_eq!(fake.mail_in(A.1, INBOX).len(), 1);
    assert_eq!(rows(&db, job).await, ["Migrated", "Writing", "Pending"]);
    assert_eq!(item(&db, job).await, "leased");
    stop.cancel();
    run.await.unwrap().unwrap();

    let expire = "update work set lease_until = now() where job_id = $1 and state = 'leased'";
    sqlx::query(expire)
        .bind(job)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(fake.mail_in(A.1, INBOX).len(), 3);
}

#[tokio::test]
async fn a_lost_answer_doubles_nothing() {
    let classes = [
        ErrorClass::Transient { retry_after: None },
        ErrorClass::Throttled { retry_after: None },
        ErrorClass::Unavailable,
    ];
    for class in classes {
        let (db, fake) = (db().await, Fake::new());
        fake.put(A.0, INBOX, (1..=3).map(msg).collect());
        let job = approved(&db, &[A]).await;
        let code = ErrorCode::new("graph:lost");
        fake.fail("answer to write 2", 1, MailError { class, code });
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
        assert_eq!(fake.mail_in(A.1, INBOX).len(), 3);
        assert_eq!(rows(&db, job).await, ["Migrated"; 3]);
    }
}

#[tokio::test]
async fn a_new_claim_lists_only_what_is_missing() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, vec![msg(1)]);
    fake.put(A.0, &["Projects"], vec![msg(2)]);
    let job = approved(&db, &[A]).await;
    let away = MailError {
        class: ErrorClass::Unavailable,
        code: ErrorCode::new("imap:unreachable"),
    };
    for call in ["list_messages Projects", "write 1"] {
        fake.fail(call, 1, away.clone());
    }
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    let mut journal = fake.journal();
    let last = journal.iter().rposition(|call| call.starts_with("write"));
    let check = journal.split_off(last.unwrap() + 1);
    // The check reads each folder once at both ends.
    assert_eq!(
        check,
        [
            "list_folders",
            "list_messages Inbox",
            "list_entries Inbox",
            "list_messages Projects",
            "list_entries Projects",
        ]
    );
    let times = |name| journal.iter().filter(|call| *call == name).count();
    assert_eq!(times("source a@old.example.com"), 3);
    // Each claim first asks whether both mailboxes are there.
    assert_eq!(times("list_folders"), 3);
    assert_eq!(times("list_messages Inbox"), 1);
    assert_eq!(times("list_messages Projects"), 2);
    assert_eq!(rows(&db, job).await, ["Migrated"; 2]);
}

#[tokio::test]
async fn mail_that_left_the_source_does_not_stay_open() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, vec![msg(1), msg(2)]);
    fake.put(A.0, &["Projects"], vec![msg(3)]);
    let job = approved(&db, &[A]).await;
    let refused = MailError {
        class: ErrorClass::Rejected,
        code: ErrorCode::new("graph:refused"),
    };
    for call in ["write 2", "write 3"] {
        fake.fail(call, 1, refused.clone());
    }
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    fake.remove(A.0, INBOX, 2);
    fake.remove_folder(A.0, &["Projects"]);
    db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(rows(&db, job).await, ["Migrated", "Skipped", "Skipped"]);
}

#[tokio::test]
async fn a_pause_lets_every_message_in_progress_finish() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, (1..=5).map(msg).collect());
    let job = approved(&db, &[A]).await;
    let (one, two) = (fake.block("write 1"), fake.block("write 2"));
    let copies = EngineSettings {
        copies_per_mailbox: 2,
        ..EngineSettings::default()
    };
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine_with(&db, &fake, copies).run(stop.clone()));
    one.reached().await;
    two.reached().await;
    db.store.pause(db.me, job).await.unwrap();
    sleep(ms(100)).await;
    drop(one);
    sleep(ms(300)).await;
    assert_eq!(item(&db, job).await, "leased");
    drop(two);
    until(async || item(&db, job).await == "held").await;
    let expected = ["Migrated", "Migrated", "Pending", "Pending", "Pending"];
    assert_eq!(rows(&db, job).await, expected);
    assert_eq!(writes(&fake), ["write 1", "write 2"]);
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_folder_that_holds_no_mail_is_made_and_not_listed() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, &["Clients", "Old"], vec![msg(1)]);
    fake.put_container(A.0, &["Clients"]);
    let job = ready(&db, &[A]).await;
    awaiting(&db, job, vec![]).await;
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    let journal = fake.journal();
    assert!(journal.iter().any(|call| call == "ensure_folder Clients"));
    assert!(!journal.iter().any(|call| call == "list_messages Clients"));
    assert_eq!(fake.mail_in(A.1, &["Clients", "Old"]).len(), 1);
}
