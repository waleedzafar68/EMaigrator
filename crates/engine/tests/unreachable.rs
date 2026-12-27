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
    queue::{self, Given, Leased},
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

/// Seventy attempts of Gmail or 290 of IMAP, or many more after a program that was stopped and
/// started all day: only the time counts.
#[tokio::test]
async fn a_mailbox_is_given_up_after_a_day_and_not_after_a_number_of_attempts() {
    for attempts in [1, 290, 990] {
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

/// How many hours of the day are over.
async fn counted(db: &Db, job: Uuid) -> i32 {
    let hours = "select round(extract(epoch from now() - failing_since) / 3600)::int from work
                 where job_id = $1 and kind = 'mailbox'";
    let hours = sqlx::query_scalar(hours).bind(job).fetch_one(&db.pool);
    hours.await.unwrap()
}

/// The hours in which somebody was at work count, also when the worker stopped in order or gave
/// the lane to another job.
#[tokio::test]
async fn the_hours_of_work_before_a_stop_count() {
    let db = db().await;
    let job = approved(&db, &[PAIR]).await;
    fails(&db).await;
    let lease = claim(&db).await;
    let works = "update work set run_at = run_at - interval '10 hours', failing_since = failing_since - interval '10 hours'";
    sql(&db, works).await;
    let ended = control::end_mailbox(&db.store, &lease, End::GiveBack).await;
    assert_eq!(ended.unwrap(), Ended::Ready);
    claim(&db).await;
    assert_eq!(counted(&db, job).await, 10, "stopped");

    // Ten more, and then the worker dies. An hour later another job wants the lane.
    sql(&db, works).await;
    sql(&db, "update work set lease_until = now()").await;
    idle(&db, "1 hour").await;
    let other = approved(&db, &[PAIR]).await;
    let pool = db.store.pool();
    assert_eq!(queue::free_lane(pool, other).await.unwrap(), 1);
    let again = queue::claim(pool, "w", LEASE, Some(job)).await.unwrap();
    assert!(again.is_some());
    assert_eq!(counted(&db, job).await, 20, "died");
}

/// What `made_progress` is for a message that arrives, for work that brings none.
#[tokio::test]
async fn good_work_begins_the_day_anew_and_gives_no_attempt_back() {
    let db = db().await;
    let job = approved(&db, &[PAIR]).await;
    fails(&db).await;
    after(&db, "23 hours").await;
    let lease = claim(&db).await;
    queue::went_on(&db.pool, &lease).await.unwrap();
    let code = ErrorCode::new("imap:busy");
    let wait = Duration::ZERO;
    let end = End::Retry { code: &code, wait };
    let ended = control::end_mailbox(&db.store, &lease, end).await.unwrap();
    assert_eq!(ended, Ended::Ready);
    after(&db, "23 hours").await;
    assert_eq!(fails(&db).await, Ended::Ready);
    after(&db, "1 hour").await;
    let last = claim(&db).await;
    assert_eq!(last.attempt, 4);
    let end = End::Retry { code: &code, wait };
    let ended = control::end_mailbox(&db.store, &last, end).await.unwrap();
    is_given_up(&db, job, ended).await;
}

/// A person who resumes a job wants to see that it tries.
#[tokio::test]
async fn a_resume_begins_with_the_first_attempt() {
    let db = db().await;
    let job = approved(&db, &[PAIR]).await;
    fails(&db).await;
    sql(&db, "update work set attempt = 290").await;
    db.store.pause(db.me, job).await.unwrap();
    db.store.resume(db.me, job).await.unwrap();
    assert_eq!(claim(&db).await.attempt, 1);
}

/// They have few attempts, and nobody waits a day for them.
#[tokio::test]
async fn a_scan_and_a_mail_are_not_given_up_for_the_time() {
    let db = db().await;
    approved(&db, &[PAIR]).await;
    sql(&db, "delete from work").await;
    let both = "insert into work (id, kind, lane, job_id, run_no, max_attempts)
                select gen_random_uuid(), k, k, id, 1, 3 from jobs, unnest(array['preflight', 'email']) k";
    sql(&db, both).await;
    let code = ErrorCode::new("smtp:unreachable");
    for expected in [Given::Ready, Given::Ready, Given::Dead] {
        let claimed = [
            queue::claim_small(&db.pool, "w", LEASE, true).await,
            queue::claim_small(&db.pool, "w", LEASE, true).await,
        ];
        for lease in claimed {
            let lease = lease.unwrap().unwrap();
            let mut connection = db.pool.acquire().await.unwrap();
            let given = queue::retry_later(&mut connection, &lease, &code, Duration::ZERO).await;
            assert_eq!(given.unwrap(), Some(expected), "{:?}", lease.kind);
        }
        after(&db, "25 hours").await;
    }
}
