//! Old records and old secrets go, on time. "Delete my data" is the same delete, asked for by a user.

use std::time::Duration;

use emaigrator_core::{Access, Action, RetentionSettings};
use time::OffsetDateTime;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    Store, StoreError,
    control::{begin, commit},
    runner::{sql_state, within},
};

type R<T> = Result<T, StoreError>;

/// The time between two sweeps, and the longest that one may take.
const HOUR: Duration = Duration::from_hours(1);
/// The time to the next sweep after one that failed.
const SOON: Duration = Duration::from_mins(10);
/// More days than this are for ever, and PostgreSQL has no date so far back.
const FOR_EVER: u32 = 365_000;

/// The loop of `Engine::run`.
pub(crate) async fn keep_hourly(
    store: &Store,
    settings: RetentionSettings,
    stop: &CancellationToken,
) {
    keep(store, settings, (HOUR, SOON), stop).await;
}

/// The next sweep comes after `every`, or after `soon` when one failed. Returns when `stop` fires, also within a sweep.
#[doc(hidden)]
pub async fn keep(
    store: &Store,
    settings: RetentionSettings,
    (every, soon): (Duration, Duration),
    stop: &CancellationToken,
) {
    let sweeps = async {
        loop {
            // A connection that went silent would end the retention for good.
            let mut next = every;
            if let Err(error) = within(HOUR, sweep(store, settings)).await {
                let code = sql_state(&error);
                tracing::error!(code, "old records or secrets stay for now: {error}");
                next = soon;
            }
            sleep(next).await;
        }
    };
    stop.run_until_cancelled(sweeps).await;
}

/// One round. Any number of processes may do it at the same time.
#[doc(hidden)]
pub async fn sweep(store: &Store, settings: RetentionSettings) -> R<()> {
    // The secrets first, and each part by itself: no password waits for the old records, or stays after
    // an error there.
    let secrets = old_secrets(store).await;
    let subjects = old_subjects(store, settings.log_days).await;
    let ledgers = old_ledgers(store, settings.ledger_days).await;
    let sessions = sqlx::query_file!("src/sql/old_sessions.sql")
        .execute(store.pool())
        .await;
    let attempts = sqlx::query_file!("src/sql/old_attempts.sql")
        .execute(store.pool())
        .await;
    let codes = sqlx::query_file!("src/sql/old_codes.sql")
        .execute(store.pool())
        .await;
    secrets.and(subjects).and(ledgers)?;
    sessions.and(attempts).and(codes)?;
    Ok(())
}

/// The secrets that are due. Waits for no row. `run_job` calls it too.
pub(crate) async fn old_secrets(store: &Store) -> R<()> {
    sqlx::query_file!("src/sql/old_secrets.sql")
        .execute(store.pool())
        .await?;
    Ok(())
}

fn days(days: u32) -> i32 {
    i32::try_from(days.min(FOR_EVER)).unwrap_or(i32::MAX)
}

async fn old_subjects(store: &Store, log_days: u32) -> R<()> {
    sqlx::query_file!("src/sql/old_subjects.sql", days(log_days))
        .execute(store.pool())
        .await?;
    Ok(())
}

/// One transaction for each job.
async fn old_ledgers(store: &Store, ledger_days: u32) -> R<()> {
    let ledger_days = days(ledger_days);
    let old = sqlx::query_file_scalar!("src/sql/old_ledgers.sql", ledger_days)
        .fetch_all(store.pool())
        .await?;
    let before = OffsetDateTime::now_utc() - time::Duration::days(ledger_days.into());
    let mut failed = Ok(());
    for job in old {
        match erase(store, Access::System, job, Some(before)).await {
            // Another sweep was first, or the job runs again.
            Ok(()) | Err(StoreError::NotReady(_) | StoreError::InvalidState(_)) => {}
            // It stays for the next round, and does not keep the other jobs.
            Err(error) => failed = Err(error),
        }
    }
    failed
}

/// One transaction. `ended_before`: the retention. A job that ran again since it was listed as old stays as it is.
async fn erase(
    store: &Store,
    access: Access,
    job: Uuid,
    ended_before: Option<OffsetDateTime>,
) -> R<()> {
    let (mut tx, found) = begin(store, access, job, Action::DeleteData).await?;
    if found.data_deleted_at.is_some() {
        return Err(StoreError::NotReady("DATA_DELETED"));
    }
    if let Some(before) = ended_before
        && found.finished_at.is_none_or(|ended| ended >= before)
    {
        return Ok(());
    }
    sqlx::query_file!("src/sql/delete_data.sql", job)
        .execute(&mut *tx)
        .await?;
    commit(tx, access, job).await?;
    Ok(())
}

impl Store {
    /// Finished jobs only: ledger, subjects, folders, plan and secrets. The job row and its counts stay.
    pub async fn delete_data(&self, access: Access, job: Uuid) -> R<()> {
        erase(self, access, job, None).await
    }
}
