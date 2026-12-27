//! A mailbox whose server is away is tried for a day, however long one attempt takes.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::time::Duration;

use common::{Db, approved, db};
use emaigrator_core::{ErrorCode, JobStatus, MailboxStatus};
use emaigrator_engine::{
    LEASE,
    control::{self, End, Ended},
    queue::{self, Leased},
};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

const PAIR: (&str, &str) = ("a@old.example.com", "x@new.example.com");

async fn claim(db: &Db) -> Leased {
    let claimed = queue::claim(db.store.pool(), "w", LEASE, None).await;
    claimed.unwrap().unwrap()
}

/// One attempt that finds nobody.
async fn fails(db: &Db) -> Ended {
    let lease = claim(db).await;
    let code = ErrorCode::new("gmail:unreachable");
    let wait = Duration::ZERO;
    let end = End::Retry { code: &code, wait };
    control::end_mailbox(&db.store, &lease, end).await.unwrap()
}

async fn sql(db: &Db, query: &str) {
    let done = sqlx::query(AssertSqlSafe(query)).execute(&db.pool).await;
    assert!(done.unwrap().rows_affected() > 0, "{query}");
}

/// So much later. The program tried again and again.
async fn after(db: &Db, time: &str) {
    let failing = format!("update work set failing_since = failing_since - interval '{time}'");
    sql(db, &failing).await;
}

/// So much later. Nobody tried anything.
async fn idle(db: &Db, time: &str) {
    after(db, time).await;
    let due = format!(
        "update work set run_at = run_at - interval '{time}', lease_until = lease_until - interval '{time}'"
    );
    sql(db, &due).await;
}

async fn is_given_up(db: &Db, job: Uuid, ended: Ended) {
    let expected = Ended::Closed {
        mailbox: MailboxStatus::Failed,
        job: Some(JobStatus::Failed),
    };
    assert_eq!(ended, expected);
    let mailbox = db.store.mailboxes(db.me, job).await.unwrap().remove(0);
    let code = mailbox.error_code.unwrap();
    assert_eq!(code.as_str(), "engine:unreachable");
}

/// Ten attempts of Gmail or 290 of IMAP: only the time counts.
#[tokio::test]
async fn a_mailbox_is_given_up_after_a_day_and_not_after_a_number_of_attempts() {
    for attempts in [1, 290] {
        let db = db().await;
        let job = approved(&db, &[PAIR]).await;
        assert_eq!(fails(&db).await, Ended::Ready);
        sql(&db, &format!("update work set attempt = {attempts}")).await;
        after(&db, "23 hours 59 minutes").await;
        assert_eq!(fails(&db).await, Ended::Ready, "{attempts}");
        after(&db, "1 minute").await;
        is_given_up(&db, job, fails(&db).await).await;
    }
}

#[tokio::test]
async fn a_message_that_arrives_begins_the_day_anew() {
    let db = db().await;
    let job = approved(&db, &[PAIR]).await;
    fails(&db).await;
    after(&db, "23 hours").await;
    let lease = claim(&db).await;
    queue::made_progress(&db.pool, &lease).await.unwrap();
    let code = ErrorCode::new("imap:busy");
    let wait = Duration::ZERO;
    let end = End::Retry { code: &code, wait };
    let ended = control::end_mailbox(&db.store, &lease, end).await.unwrap();
    assert_eq!(ended, Ended::Ready);
    after(&db, "23 hours").await;
    assert_eq!(fails(&db).await, Ended::Ready);
    after(&db, "1 hour").await;
    is_given_up(&db, job, fails(&db).await).await;
}

/// The program was off for a weekend, or its worker died, or a person paused the job. The first
/// failure after that is no day without an answer.
#[tokio::test]
async fn a_time_in_which_nobody_tried_does_not_count() {
    let db = db().await;
    let job = approved(&db, &[PAIR]).await;
    fails(&db).await;
    after(&db, "12 hours").await;
    idle(&db, "50 hours").await;
    assert_eq!(fails(&db).await, Ended::Ready, "off");

    claim(&db).await;
    idle(&db, "50 hours").await;
    assert_eq!(fails(&db).await, Ended::Ready, "died");

    // What was counted before is not forgotten.
    after(&db, "12 hours").await;
    is_given_up(&db, job, fails(&db).await).await;

    let job = approved(&db, &[PAIR]).await;
    fails(&db).await;
    db.store.pause(db.me, job).await.unwrap();
    idle(&db, "50 hours").await;
    db.store.resume(db.me, job).await.unwrap();
    assert_eq!(fails(&db).await, Ended::Ready, "paused");
}
