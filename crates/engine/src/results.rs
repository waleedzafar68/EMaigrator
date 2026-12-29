//! What a job has done: its results, and every row of the ledger.

use emaigrator_core::{Access, ErrorCode, FolderPath};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    Counts, Job, Mailbox, Page, Store, StoreError,
    jobs::{read_job, read_mailboxes},
    store::{SNAPSHOT, decode},
};

#[derive(Clone, Debug)]
pub struct FolderResult {
    pub mailbox: Uuid,
    pub source: FolderPath,
    pub dest: FolderPath,
    pub counts: Counts,
    /// Of `counts.failed`: the copy is there or may be there, and a person has to compare.
    pub to_compare: i32,
    /// The three are `None` until this run has checked the folder.
    pub source_count: Option<i32>,
    pub dest_found: Option<i32>,
    pub dest_missing: Option<i32>,
    /// The source refused to list this folder.
    pub error: Option<ErrorCode>,
}

#[derive(Clone, Debug)]
pub struct Results {
    pub counts: Counts,
    pub folders: Vec<FolderResult>,
    /// `None` until every folder is verified (G-55), and for a job that covered no folder.
    pub matched: Option<bool>,
    /// The oldest `folders.verified_at` of this run.
    pub checked_at: Option<OffsetDateTime>,
    pub failures: Vec<(ErrorCode, i64)>,
    /// Arrived, with a change worth knowing.
    pub notes: Vec<(ErrorCode, i64)>,
}

#[derive(Clone, Debug, Default)]
pub struct AuditFilter {
    /// In the subject, the message id or the path of either folder (`A/B`), in any letter case.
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
    /// All of one moment: the tick of one run beside the numbers of another would be a lie. The counts are those of the
    /// mailboxes, because they stay when the records are deleted.
    pub async fn results(
        &self,
        access: Access,
        job: Uuid,
    ) -> Result<(Job, Vec<Mailbox>, Results), StoreError> {
        let mut tx = self.pool().begin_with(SNAPSHOT).await?;
        // `NotFound` for a job of another tenant. The statements below have no tenant of their own.
        let found = read_job(&mut *tx, access, job).await?;
        let mailboxes = read_mailboxes(&mut tx, &[job]).await?.into_iter();
        let mailboxes: Vec<_> = mailboxes
            .map(|(_, mailbox)| mailbox)
            .collect::<Result<_, _>>()?;
        let folders = sqlx::query_file!("src/sql/results_folders.sql", job)
            .fetch_all(&mut *tx)
            .await?;
        let check = sqlx::query_file!("src/sql/results_matched.sql", job)
            .fetch_optional(&mut *tx)
            .await?;
        let failures = sqlx::query_file!("src/sql/results_failures.sql", job)
            .fetch_all(&mut *tx)
            .await?;
        let notes = sqlx::query_file!("src/sql/notes.sql", job)
            .fetch_all(&mut *tx)
            .await?;
        tx.commit().await?;

        let counts = mailboxes
            .iter()
            .fold(Counts::default(), |sum, mailbox| Counts {
                total: sum.total.saturating_add(mailbox.counts.total),
                migrated: sum.migrated.saturating_add(mailbox.counts.migrated),
                skipped: sum.skipped.saturating_add(mailbox.counts.skipped),
                failed: sum.failed.saturating_add(mailbox.counts.failed),
            });
        let folders = folders.into_iter().map(|row| {
            Ok(FolderResult {
                mailbox: row.mailbox_id,
                source: decode(row.source_path)?,
                dest: decode(row.dest_path)?,
                counts: Counts {
                    total: row.total,
                    migrated: row.migrated,
                    skipped: row.skipped,
                    failed: row.failed,
                },
                to_compare: row.to_compare,
                source_count: row.source_count,
                dest_found: row.dest_found,
                dest_missing: row.dest_missing,
                error: row.error_code.map(|code| ErrorCode::new(&code)),
            })
        });
        let failures = failures
            .into_iter()
            .map(|row| (ErrorCode::new(&row.error_code), row.n));
        let notes = notes
            .into_iter()
            .map(|row| (ErrorCode::new(&row.error_code), row.n));
        let results = Results {
            counts,
            folders: folders.collect::<Result<_, sqlx::Error>>()?,
            matched: check.as_ref().and_then(|row| row.matched),
            checked_at: check.and_then(|row| row.checked_at),
            failures: failures.collect(),
            notes: notes.collect(),
        };
        Ok((found, mailboxes, results))
    }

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
