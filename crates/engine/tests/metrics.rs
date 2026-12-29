//! The four counters, on the page that a Prometheus server reads.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{sync::Arc, time::Duration};

use common::{Db, Fake, Msg, approved, db, engine, finished, msg, ready, run_to_end};
use emaigrator_core::{ErrorClass, ErrorCode, JobStatus, MailError};
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};
use sqlx::AssertSqlSafe;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");

fn error(class: ErrorClass) -> MailError {
    MailError {
        class,
        code: ErrorCode::new("imap:command-no"),
    }
}

/// The value of this counter on the page, 0 when it is not there.
fn count(page: &PrometheusHandle, name: &str) -> u64 {
    let page = page.render();
    let value = page
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name} ")));
    value.map_or(0, |value| value.parse().unwrap())
}

#[tokio::test]
async fn g47_counters_move_with_the_ledger() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let page = recorder.handle();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let counts = || {
        [
            count(&page, "emaigrator_messages_migrated"),
            count(&page, "emaigrator_ratelimit_429"),
            count(&page, "emaigrator_dlq_parked"),
            count(&page, "emaigrator_messages_possible_duplicate"),
        ]
    };

    let (first, fake) = (db().await, Fake::new());
    fake.put(A.0, &["Inbox"], (1..=4).map(msg).collect());
    let throttled = ErrorClass::Throttled { retry_after: None };
    fake.fail("write 2", 1, error(throttled));
    fake.fail("write 3", 1, error(ErrorClass::Rejected));
    let job = approved(&first, &[A]).await;
    assert_eq!(run_to_end(&first, &fake, job).await, JobStatus::Partial);
    // A message with a Message-ID that is written again is no possible duplicate.
    assert_eq!(counts(), [3, 1, 1, 0]);

    let (second, fake) = (db().await, Fake::new());
    let mut bare = msg(1);
    bare.message_id = None;
    fake.put(A.0, &["Inbox"], vec![bare]);
    let passing = ErrorClass::Transient { retry_after: None };
    fake.fail("write 1", 1, error(passing));
    // The throttle of a scan counts too.
    fake.fail("list_folders", 1, error(throttled));
    let job = ready(&second, &[A]).await;
    second.store.start_preflight(second.me, job).await.unwrap();
    let engine = common::engine(&second, &fake);
    let scanned = engine.run_job(job, tokio_util::sync::CancellationToken::new());
    assert_eq!(scanned.await.unwrap(), JobStatus::AwaitingApproval);
    assert_eq!(counts(), [3, 2, 1, 0]);
    second
        .store
        .approve(second.me, job, 1, vec![])
        .await
        .unwrap();
    assert_eq!(run_to_end(&second, &fake, job).await, JobStatus::Completed);
    assert_eq!(counts(), [4, 2, 1, 1]);

    // A repair that fails is parked too.
    let (third, fake) = (db().await, Fake::new());
    let source = msg(1).with("a.pdf", "application/pdf", b"%PDF-1.7");
    fake.put(A.0, &["Inbox"], vec![source]);
    fake.put(A.1, &["Inbox"], vec![msg(1)]);
    let refused = error(ErrorClass::Rejected);
    fake.fail("add_attachments 1", 1, refused);
    let job = ready(&third, &[A]).await;
    third.store.reconcile(third.me, job).await.unwrap();
    assert_eq!(run_to_end(&third, &fake, job).await, JobStatus::Partial);
    assert_eq!(counts(), [4, 2, 2, 1]);
}

/// An approved job of one message.
async fn one(message: Msg) -> (Db, Arc<Fake>, Uuid) {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, &["Inbox"], vec![message]);
    let job = approved(&db, &[A]).await;
    (db, fake, job)
}

fn bare() -> Msg {
    let mut message = msg(1);
    message.message_id = None;
    message
}

fn passing() -> MailError {
    error(ErrorClass::Transient { retry_after: None })
}

/// The commit of a transaction that leaves a row like this is refused. A sequence keeps its number
/// when the transaction is rolled back, so it says that this happened.
async fn refuse_commit(db: &Db, when: &str) {
    let text = format!(
        "create sequence refusals;
         create function refuse() returns trigger language plpgsql
             as $$ begin perform nextval('refusals'); raise exception 'away'; end $$;
         create constraint trigger refused after update on ledger deferrable initially deferred
             for each row when ({when}) execute function refuse()"
    );
    sqlx::raw_sql(AssertSqlSafe(text))
        .execute(&db.pool)
        .await
        .unwrap();
}

/// Runs the job until the database has refused a commit, then stops.
async fn until_refused(db: &Db, fake: &Arc<Fake>) {
    let stop = CancellationToken::new();
    let running = tokio::spawn(engine(db, fake).run(stop.clone()));
    let refused = async {
        let text = "select is_called from refusals";
        while !sqlx::query_scalar::<_, bool>(text)
            .fetch_one(&db.pool)
            .await
            .unwrap()
        {
            sleep(Duration::from_millis(10)).await;
        }
    };
    let came = timeout(Duration::from_secs(20), refused).await;
    assert!(came.is_ok(), "no commit was refused");
    stop.cancel();
    running.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_row_that_is_done_before_the_write_ends_is_not_counted() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let page = recorder.handle();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let (db, fake, job) = one(msg(1)).await;
    let block = fake.block("write 1");
    let stop = CancellationToken::new();
    let running = tokio::spawn(engine(&db, &fake).run(stop.clone()));
    block.reached().await;
    let done = "update ledger set status = 'Migrated', dest_id = 'x'";
    sqlx::query(done).execute(&db.pool).await.unwrap();
    drop(block);
    assert_eq!(finished(&db, job).await, JobStatus::Completed);
    stop.cancel();
    running.await.unwrap().unwrap();
    // All four are there from the start of the engine, so that an `increase()` sees the first one.
    let page = page.render();
    for name in [
        "emaigrator_messages_migrated",
        "emaigrator_ratelimit_429",
        "emaigrator_dlq_parked",
        "emaigrator_messages_possible_duplicate",
    ] {
        assert!(
            page.lines().any(|line| line == format!("{name} 0")),
            "{page}"
        );
    }
}

#[tokio::test]
async fn a_row_whose_commit_is_refused_is_not_counted_as_migrated() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let page = recorder.handle();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let (db, fake, _) = one(msg(1)).await;
    refuse_commit(&db, "new.status = 'Migrated'").await;
    until_refused(&db, &fake).await;
    assert_eq!(fake.mail_in(A.1, &["Inbox"]).len(), 1, "it was written");
    assert_eq!(count(&page, "emaigrator_messages_migrated"), 0);
}

#[tokio::test]
async fn a_repeat_whose_start_is_refused_is_not_counted_as_possible_duplicate() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let page = recorder.handle();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let (db, fake, _) = one(bare()).await;
    fake.fail("write 1", 1, passing());
    refuse_commit(&db, "new.status = 'Writing' and new.attempts > 1").await;
    until_refused(&db, &fake).await;
    assert_eq!(count(&page, "emaigrator_messages_possible_duplicate"), 0);
}

#[tokio::test]
async fn a_repeat_that_knows_its_draft_is_not_counted_as_possible_duplicate() {
    let recorder = PrometheusBuilder::new().build_recorder();
    let page = recorder.handle();
    let _guard = metrics::set_default_local_recorder(&recorder);
    let (db, fake, job) = one(bare()).await;
    fake.fail("answer to write 1", 1, passing());
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(count(&page, "emaigrator_messages_migrated"), 1);
    assert_eq!(count(&page, "emaigrator_messages_possible_duplicate"), 0);
}
