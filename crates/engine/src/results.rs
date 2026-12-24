//! What a job has done, row by row.

use emaigrator_core::{Access, ErrorCode, FolderPath};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Page, Store, StoreError, store::decode};

#[derive(Clone, Debug, Default)]
pub struct AuditFilter {
    /// In the subject, the message id or the source folder, in any letter case.
    pub search: Option<String>,
    pub failures_only: bool,
    pub mailbox: Option<Uuid>,
}

#[derive(Clone, Debug)]
pub struct AuditRow {
    pub id: i64,
    pub mailbox: Uuid,
    pub subject: Option<String>,
    pub message_id: Option<String>,
    pub date: Option<OffsetDateTime>,
    pub source: FolderPath,
    pub dest: FolderPath,
    pub status: &'static str,
    pub error_code: Option<ErrorCode>,
    pub size: Option<i64>,
}

impl Store {
    /// The rows of the ledger, oldest first.
    pub async fn audit(
        &self,
        access: Access,
        job: Uuid,
        filter: AuditFilter,
        page: Page,
    ) -> Result<Vec<AuditRow>, StoreError> {
        let invalid = || StoreError::NotReady("VALIDATION_FAILED");
        // `NotFound` for a job of another tenant. The statement below has no tenant of its own.
        self.job(access, job).await?;
        let after = page.after.map_or(Ok(0), |id| id.parse::<i64>());
        let after = after.map_err(|_| invalid())?;
        // PostgreSQL takes no NUL.
        if filter
            .search
            .as_ref()
            .is_some_and(|text| text.contains('\0'))
        {
            return Err(invalid());
        }
        let limit = i64::from(page.limit.unwrap_or(100).clamp(1, 500));
        let rows = sqlx::query_file!(
            "src/sql/audit.sql",
            job,
            after,
            limit,
            filter.search,
            filter.failures_only,
            filter.mailbox
        )
        .fetch_all(self.pool())
        .await?;
        let rows = rows.into_iter().map(|row| {
            Ok(AuditRow {
                id: row.id,
                mailbox: row.mailbox_id,
                subject: row.subject,
                message_id: row.message_id,
                date: row.message_date,
                source: decode(row.source_path)?,
                dest: decode(row.dest_path)?,
                status: status(&row.status)?,
                error_code: row.error_code.map(|code| ErrorCode::new(&code)),
                size: row.size_bytes,
            })
        });
        Ok(rows.collect::<Result<_, sqlx::Error>>()?)
    }
}

/// The words that the check of `ledger.status` allows.
fn status(word: &str) -> Result<&'static str, sqlx::Error> {
    ["Pending", "Writing", "Migrated", "Skipped", "Failed"]
        .into_iter()
        .find(|known| *known == word)
        .ok_or_else(|| sqlx::Error::Decode("unknown status of a row".into()))
}
