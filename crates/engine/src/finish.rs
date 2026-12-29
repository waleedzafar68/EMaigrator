//! The end of a job.

use emaigrator_core::JobStatus;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{StoreError, control::lock, jobs::word, queue::Wish};

type R<T> = Result<T, StoreError>;

/// Called after `lock_job`. `finish_job`, then `drop_secrets` and `finish_email` when the job ended.
/// Does nothing while the wish is pause.
pub(crate) async fn close_job(conn: &mut PgConnection, job: Uuid) -> R<Option<(JobStatus, i32)>> {
    // Read again: `resume` and `cancel` changed the wish since the lock.
    let wish = lock(conn, job).await?.map(|(wish, _)| wish);
    if wish.is_none_or(|wish| wish == Wish::Pause) {
        return Ok(None);
    }
    let row = sqlx::query_file!("src/sql/finish_job.sql", job)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(row) = row else { return Ok(None) };
    sqlx::query_file!("src/sql/drop_secrets.sql", job)
        .execute(&mut *conn)
        .await?;
    sqlx::query_file!("src/sql/finish_email.sql", job, row.run_no, row.status)
        .execute(conn)
        .await?;
    Ok(Some((word(row.status)?, row.run_no)))
}
