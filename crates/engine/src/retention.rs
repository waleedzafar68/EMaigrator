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
/// More days than this are for ever, and PostgreSQL has no date so far back.
const FOR_EVER: u32 = 365_000;

/// The loop of `Engine::run`. Returns when `stop` fires, also within a sweep.
pub(crate) async fn keep(store: &Store, settings: RetentionSettings, stop: &CancellationToken) {
    let sweeps = async {
        loop {
            // A connection that went silent would end the retention for good.
            if let Err(error) = within(HOUR, sweep(store, settings)).await {
                let code = sql_state(&error);
                tracing::error!(code, "old records and secrets stay for now: {error}");
            }
            sleep(HOUR).await;
        }
    };
    stop.run_until_cancelled(sweeps).await;
}

/// One round. Any number of processes may do it at the same time.
#[doc(hidden)]
pub async fn sweep(store: &Store, settings: RetentionSettings) -> R<()> {
    let days = |days: u32| i32::try_from(days.min(FOR_EVER)).unwrap_or(i32::MAX);
    let (log_days, ledger_days) = (days(settings.log_days), days(settings.ledger_days));
    sqlx::query_file!("src/sql/old_subjects.sql", log_days)
        .execute(store.pool())
        .await?;
    let old = sqlx::query_file_scalar!("src/sql/old_ledgers.sql", ledger_days)
        .fetch_all(store.pool())
        .await?;
    let before = OffsetDateTime::now_utc() - time::Duration::days(ledger_days.into());
    let mut failed = Ok(());
    for job in old {
        match erase(store, Access::System, job, Some(before)).await {
            // Another sweep was first, or the job runs again.
            Ok(()) | Err(StoreError::NotReady(_) | StoreError::InvalidState(_)) => {}
            // It stays for the next round, and keeps neither the other jobs nor the secrets.
            Err(error) => failed = Err(error),
        }
    }
    sqlx::query_file!("src/sql/old_secrets.sql")
        .execute(store.pool())
        .await?;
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
