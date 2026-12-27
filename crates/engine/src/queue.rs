//! The work queue: one leased item per lane, and a token that shuts out the holder of a lost lease.

use std::time::{Duration, SystemTime};

use emaigrator_core::ErrorCode;
use serde::Deserialize;
use sqlx::{PgConnection, PgPool, PgTransaction};
use tokio::time::Instant;
use uuid::Uuid;

use crate::jobs::word;

#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Mailbox,
    Preflight,
    Email,
}

/// `jobs.desired_state`.
#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Wish {
    Run,
    Pause,
    Cancel,
}

/// State of the item after it was given back.
#[derive(Clone, Copy, PartialEq, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Given {
    Ready,
    Held,
    Dead,
}

/// `since`: the moment before the claim was sent, on the monotonic clock and on the wall clock.
#[derive(Clone, Debug)]
pub struct Leased {
    pub id: Uuid,
    pub kind: Kind,
    pub job: Uuid,
    pub mailbox: Option<Uuid>,
    pub run_no: i32,
    pub attempt: i32,
    pub token: Uuid,
    pub since: (Instant, SystemTime),
}

pub struct Dead {
    pub job: Uuid,
    pub kind: Kind,
    pub mailbox: Option<Uuid>,
    pub run_no: i32,
}

/// What `claim.sql` and `claim_small.sql` return.
#[expect(dead_code, reason = "columns that nothing reads")]
struct Claimed {
    id: Uuid,
    kind: String,
    lane: String,
    job_id: Uuid,
    mailbox_id: Option<Uuid>,
    run_no: i32,
    attempt: i32,
    lease_token: Option<Uuid>,
}

/// A token and the two clocks, all from before the claim is sent: the lease starts some time after.
fn before_a_claim() -> (Uuid, (Instant, SystemTime)) {
    (Uuid::now_v7(), (Instant::now(), SystemTime::now()))
}

fn leased(
    claimed: sqlx::Result<Option<Claimed>>,
    token: Uuid,
    since: (Instant, SystemTime),
) -> sqlx::Result<Option<Leased>> {
    match claimed {
        // Another worker took the lane between the look and the write.
        Err(sqlx::Error::Database(e)) if e.constraint() == Some("work_one_per_lane") => Ok(None),
        claimed => claimed?
            .map(|row| {
                Ok(Leased {
                    id: row.id,
                    kind: word(row.kind)?,
                    job: row.job_id,
                    mailbox: row.mailbox_id,
                    run_no: row.run_no,
                    attempt: row.attempt,
                    token,
                    since,
                })
            })
            .transpose(),
    }
}

/// `owner` is `<host name>:<process id>`, for people only. `only`: claim for this job alone.
pub async fn claim(
    pool: &PgPool,
    owner: &str,
    lease: Duration,
    only: Option<Uuid>,
) -> sqlx::Result<Option<Leased>> {
    let (token, since) = before_a_claim();
    let lease = lease.as_secs_f64();
    let claimed = sqlx::query_file_as!(Claimed, "src/sql/claim.sql", token, owner, lease, only)
        .fetch_optional(pool)
        .await;
    leased(claimed, token, since)
}

/// Scans, and mail with `also_mail`. So they never wait behind long mailboxes.
pub async fn claim_small(
    pool: &PgPool,
    owner: &str,
    lease: Duration,
    also_mail: bool,
) -> sqlx::Result<Option<Leased>> {
    let (token, since) = before_a_claim();
    let lease = lease.as_secs_f64();
    let file = sqlx::query_file_as!(
        Claimed,
        "src/sql/claim_small.sql",
        token,
        owner,
        lease,
        also_mail
    );
    let claimed = file.fetch_optional(pool).await;
    leased(claimed, token, since)
}

/// `None` from the next seven: the lease is lost, stop and write nothing.
pub async fn heartbeat(pool: &PgPool, l: &Leased, lease: Duration) -> sqlx::Result<Option<Wish>> {
    let lease = lease.as_secs_f64();
    sqlx::query_file_scalar!("src/sql/heartbeat.sql", l.id, l.token, lease)
        .fetch_optional(pool)
        .await?
        .map(word)
        .transpose()
}

pub async fn wish(pool: &PgPool, l: &Leased) -> sqlx::Result<Option<Wish>> {
    sqlx::query_file_scalar!("src/sql/wish.sql", l.id, l.token)
        .fetch_optional(pool)
        .await?
        .map(word)
        .transpose()
}

pub async fn fence(conn: &mut PgConnection, l: &Leased) -> sqlx::Result<Option<()>> {
    let held = sqlx::query_file!("src/sql/fence.sql", l.id, l.token)
        .fetch_optional(conn)
        .await?;
    Ok(held.map(|_| ()))
}

/// Begins a transaction whose first statement is the fence. The only way to write `ledger`, `folders` or `mailboxes`.
pub async fn fenced<'p>(pool: &'p PgPool, l: &Leased) -> sqlx::Result<Option<PgTransaction<'p>>> {
    let mut tx = pool.begin().await?;
    Ok(fence(&mut tx, l).await?.map(|()| tx))
}

/// Inside a transaction, `lock_job` comes first: this locks the job row.
pub async fn release(conn: &mut PgConnection, l: &Leased) -> sqlx::Result<Option<Given>> {
    sqlx::query_file_scalar!("src/sql/release.sql", l.id, l.token)
        .fetch_optional(conn)
        .await?
        .map(word)
        .transpose()
}

pub async fn retry_later(
    conn: &mut PgConnection,
    l: &Leased,
    code: &ErrorCode,
    wait: Duration,
) -> sqlx::Result<Option<Given>> {
    let (code, wait) = (code.as_str(), wait.as_secs_f64());
    sqlx::query_file_scalar!("src/sql/retry_later.sql", l.id, l.token, code, wait)
        .fetch_optional(conn)
        .await?
        .map(word)
        .transpose()
}

pub async fn complete(conn: &mut PgConnection, l: &Leased) -> sqlx::Result<Option<()>> {
    let done = sqlx::query_file!("src/sql/complete.sql", l.id, l.token)
        .execute(conn)
        .await?;
    Ok((done.rows_affected() > 0).then_some(()))
}

/// Not inside a fenced transaction: two of them deadlock.
pub async fn made_progress(pool: &PgPool, l: &Leased) -> sqlx::Result<()> {
    sqlx::query_file!("src/sql/made_progress.sql", l.id, l.token)
        .execute(pool)
        .await?;
    Ok(())
}

/// Not inside a fenced transaction either.
pub async fn went_on(pool: &PgPool, l: &Leased) -> sqlx::Result<()> {
    sqlx::query_file!("src/sql/went_on.sql", l.id, l.token)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn bury(pool: &PgPool) -> sqlx::Result<u64> {
    let buried = sqlx::query_file!("src/sql/bury.sql")
        .fetch_all(pool)
        .await?;
    Ok(buried.len() as u64)
}

/// Before each claim for one job: gives back the expired items of other jobs that block one of its lanes. Returns how many.
pub async fn free_lane(pool: &PgPool, job: Uuid) -> sqlx::Result<u64> {
    let freed = sqlx::query_file!("src/sql/free_lane.sql", job)
        .execute(pool)
        .await?;
    Ok(freed.rows_affected())
}

pub async fn dead_open(pool: &PgPool) -> sqlx::Result<Vec<Dead>> {
    sqlx::query_file!("src/sql/dead_open.sql")
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|row| {
            Ok(Dead {
                job: row.job_id,
                kind: word(row.kind)?,
                mailbox: row.mailbox_id,
                run_no: row.run_no,
            })
        })
        .collect()
}
