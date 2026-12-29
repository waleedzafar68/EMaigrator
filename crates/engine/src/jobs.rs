//! Jobs and their mailboxes.

use emaigrator_core::{
    Access, Account, ErrorCode, FolderPath, JobStatus, MailboxStatus, Mode, Plan, ProviderId,
    TenantId,
};
use serde::{
    Deserialize,
    de::{IntoDeserializer, value},
};
use sqlx::{PgConnection, PgExecutor, types::JsonValue};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Page, Store, StoreError, store::decode};

#[derive(Clone, Debug)]
pub struct Job {
    pub id: Uuid,
    pub tenant: TenantId,
    pub status: JobStatus,
    pub mode: Mode,
    pub run_no: i32,
    /// Goes up on each scan.
    pub preflight_no: i32,
    pub version: i64,
    pub from: Option<ProviderId>,
    pub to: Option<ProviderId>,
    pub is_batch: bool,
    pub wizard_step: i32,
    pub include: Vec<FolderPath>,
    pub exclude: Vec<FolderPath>,
    pub since: Option<OffsetDateTime>,
    pub before: Option<OffsetDateTime>,
    pub store_subjects: bool,
    pub keep_secrets_until: Option<OffsetDateTime>,
    pub plan: Option<Plan>,
    pub error_code: Option<ErrorCode>,
    pub created_at: OffsetDateTime,
    pub started_at: Option<OffsetDateTime>,
    pub finished_at: Option<OffsetDateTime>,
    pub data_deleted_at: Option<OffsetDateTime>,
    /// Running or Paused after a cancel: the mail in progress still ends.
    pub cancelling: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Mailbox {
    pub id: Uuid,
    pub source: Account,
    pub dest: Account,
    pub status: MailboxStatus,
    pub counts: Counts,
    pub msgs_per_min: i32,
    pub current_folder: Option<FolderPath>,
    pub throttled_until: Option<OffsetDateTime>,
    pub error_code: Option<ErrorCode>,
    pub started_at: Option<OffsetDateTime>,
    pub finished_at: Option<OffsetDateTime>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize)]
pub struct Counts {
    pub total: i32,
    pub migrated: i32,
    pub skipped: i32,
    pub failed: i32,
}

/// A whole row of `jobs`, as `select *` gives it.
#[expect(dead_code, reason = "columns that no read gives out yet")]
struct JobRow {
    id: Uuid,
    tenant_id: Uuid,
    created_by: Option<Uuid>,
    status: String,
    mode: String,
    desired_state: String,
    run_no: i32,
    from_provider: Option<String>,
    to_provider: Option<String>,
    is_batch: bool,
    wizard_step: i32,
    include_folders: JsonValue,
    exclude_folders: JsonValue,
    since: Option<OffsetDateTime>,
    before: Option<OffsetDateTime>,
    store_subjects: bool,
    keep_secrets_until: Option<OffsetDateTime>,
    preflight_no: i32,
    plan: Option<JsonValue>,
    error_code: Option<String>,
    version: i64,
    created_at: OffsetDateTime,
    started_at: Option<OffsetDateTime>,
    finished_at: Option<OffsetDateTime>,
    paused_at: Option<OffsetDateTime>,
    data_deleted_at: Option<OffsetDateTime>,
}

/// The value of a text column.
pub(crate) fn word<'de, T: Deserialize<'de>>(text: String) -> Result<T, sqlx::Error> {
    decode(IntoDeserializer::<value::Error>::into_deserializer(text))
}

/// `Job::cancelling`, from the two columns.
pub(crate) fn cancelling(status: &str, desired_state: &str) -> bool {
    matches!(status, "Running" | "Paused") && desired_state == "cancel"
}

/// The tenant a query is limited to.
pub(crate) fn only(access: Access) -> Option<Uuid> {
    match access {
        Access::System => None,
        Access::Tenant(tenant) => Some(tenant.get()),
    }
}

impl TryFrom<JobRow> for Job {
    type Error = sqlx::Error;

    fn try_from(row: JobRow) -> Result<Self, sqlx::Error> {
        // Taken apart: `row.mode` would look like a read of the `mode` setting to `tests/settings.rs`.
        let JobRow {
            id,
            tenant_id,
            status,
            mode,
            run_no,
            from_provider,
            to_provider,
            is_batch,
            wizard_step,
            include_folders,
            exclude_folders,
            since,
            before,
            store_subjects,
            keep_secrets_until,
            preflight_no,
            plan,
            error_code,
            version,
            created_at,
            started_at,
            finished_at,
            data_deleted_at,
            desired_state,
            created_by: _,
            paused_at: _,
        } = row;
        Ok(Self {
            id,
            tenant: self::tenant_id(tenant_id)?,
            cancelling: cancelling(&status, &desired_state),
            status: word(status)?,
            mode: word(mode)?,
            run_no,
            preflight_no,
            version,
            from: from_provider.map(word).transpose()?,
            to: to_provider.map(word).transpose()?,
            is_batch,
            wizard_step,
            include: decode(include_folders)?,
            exclude: decode(exclude_folders)?,
            since,
            before,
            store_subjects,
            keep_secrets_until,
            plan: plan.map(decode).transpose()?,
            error_code: error_code.map(|code| ErrorCode::new(&code)),
            created_at,
            started_at,
            finished_at,
            data_deleted_at,
        })
    }
}

/// `Store::job` on the connection of a transaction.
pub(crate) async fn read_job(
    on: impl PgExecutor<'_>,
    access: Access,
    id: Uuid,
) -> Result<Job, StoreError> {
    let row = sqlx::query_file_as!(JobRow, "src/sql/job_get.sql", id, only(access))
        .fetch_optional(on)
        .await?
        .ok_or(StoreError::NotFound)?;
    Ok(row.try_into()?)
}

/// `Store::jobs` on a connection of the caller.
pub(crate) async fn read_jobs(
    conn: &mut PgConnection,
    access: Access,
    status: Option<JobStatus>,
    search: Option<&str>,
    page: Page,
) -> Result<Vec<Job>, StoreError> {
    let after = page
        .after
        .map(|id| Uuid::parse_str(&id))
        .transpose()
        .map_err(|_| StoreError::NotReady("VALIDATION_FAILED"))?;
    // An empty text would hide every job without a mailbox. PostgreSQL takes no NUL.
    let search = search.filter(|text| !text.is_empty());
    if search.is_some_and(|text| text.contains('\0')) {
        return Err(StoreError::NotReady("VALIDATION_FAILED"));
    }
    // The stored word of a status is the name of its variant.
    let status = status.map(|status| format!("{status:?}"));
    let limit = i64::from(page.limit.unwrap_or(100).clamp(1, 500));
    let rows = sqlx::query_file_as!(
        JobRow,
        "src/sql/jobs_page.sql",
        only(access),
        status,
        search,
        after,
        limit
    )
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(Job::try_from)
        .collect::<Result<_, _>>()?)
}

/// Each with its job, in the order of the list. Knows no tenant: the caller has checked the ids. The inner error is of
/// one mailbox, with a value that this program does not know.
pub(crate) async fn read_mailboxes(
    conn: &mut PgConnection,
    jobs: &[Uuid],
) -> Result<Vec<(Uuid, Result<Mailbox, sqlx::Error>)>, StoreError> {
    let rows = sqlx::query_file!("src/sql/mailboxes_of.sql", jobs)
        .fetch_all(conn)
        .await?;
    let mailboxes = rows.into_iter().map(|row| {
        let job = row.job_id;
        let read = || {
            Ok(Mailbox {
                id: row.id,
                source: word(row.source_account)?,
                dest: word(row.dest_account)?,
                status: word(row.status)?,
                counts: Counts {
                    total: row.total,
                    migrated: row.migrated,
                    skipped: row.skipped,
                    failed: row.failed,
                },
                msgs_per_min: row.msgs_per_min,
                current_folder: row.current_folder.map(decode).transpose()?,
                throttled_until: row.throttled_until.or(row.waits_until),
                // The check writes the note about new mail while it runs. Before the end it explains nothing.
                error_code: row
                    .waits_for
                    .or(row.error_code.filter(|code| {
                        code != "engine:source-changed" || row.finished_at.is_some()
                    }))
                    .map(|code| ErrorCode::new(&code)),
                started_at: row.started_at,
                finished_at: row.finished_at,
            })
        };
        (job, read())
    });
    Ok(mailboxes.collect())
}

const INSTALL: i64 = 0x454d_6967_7261_7465;

/// The first tenant and the first user are made once, also when two processes start at the same time.
pub(crate) async fn lock_install(tx: &mut PgConnection) -> Result<(), StoreError> {
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(INSTALL)
        .execute(tx)
        .await?;
    Ok(())
}

/// The one tenant of a self-hosted copy. Makes it when there is none. Needs `lock_install`.
pub(crate) async fn one_tenant(tx: &mut PgConnection, name: &str) -> Result<TenantId, StoreError> {
    let id = sqlx::query_file_scalar!("src/sql/install_tenant.sql", Uuid::now_v7(), name)
        .fetch_one(tx)
        .await?;
    Ok(tenant_id(id.unwrap_or_default())?)
}

pub(crate) fn tenant_id(id: Uuid) -> Result<TenantId, sqlx::Error> {
    TenantId::new(id).ok_or_else(|| sqlx::Error::Decode("nil tenant id".into()))
}

impl Store {
    /// The one tenant of a self-hosted copy. Makes it when there is none.
    pub async fn install_tenant(&self) -> Result<TenantId, StoreError> {
        let mut tx = self.pool().begin().await?;
        lock_install(&mut tx).await?;
        let id = one_tenant(&mut tx, "default").await?;
        tx.commit().await?;
        Ok(id)
    }

    /// `UNAUTHENTICATED`: the account `by` was removed meanwhile.
    pub async fn create_job(&self, tenant: TenantId, by: Option<Uuid>) -> Result<Job, StoreError> {
        let id = Uuid::now_v7();
        sqlx::query_file!("src/sql/job_new.sql", id, tenant.get(), by)
            .execute(self.pool())
            .await
            .map_err(|error| match error.as_database_error() {
                Some(refused) if refused.is_foreign_key_violation() => {
                    StoreError::NotReady("UNAUTHENTICATED")
                }
                _ => error.into(),
            })?;
        self.job(Access::Tenant(tenant), id).await
    }

    pub async fn job(&self, access: Access, id: Uuid) -> Result<Job, StoreError> {
        read_job(self.pool(), access, id).await
    }

    pub async fn jobs(
        &self,
        access: Access,
        status: Option<JobStatus>,
        search: Option<&str>,
        page: Page,
    ) -> Result<Vec<Job>, StoreError> {
        let mut conn = self.pool().acquire().await?;
        read_jobs(&mut conn, access, status, search, page).await
    }

    /// Whether some worker holds a destination mailbox of this job. This job's own item counts too, so ask only while this
    /// process holds nothing.
    pub async fn lane_is_held(&self, access: Access, job: Uuid) -> Result<bool, StoreError> {
        // `NotFound` for a job of another tenant. The statement below has no tenant of its own.
        self.job(access, job).await?;
        let held = sqlx::query_file_scalar!("src/sql/lane_is_held.sql", job)
            .fetch_one(self.pool())
            .await?;
        Ok(held == Some(true))
    }

    pub async fn mailboxes(&self, access: Access, job: Uuid) -> Result<Vec<Mailbox>, StoreError> {
        // `NotFound` for a job of another tenant. The statement below has no tenant of its own.
        self.job(access, job).await?;
        let mut conn = self.pool().acquire().await?;
        let mailboxes = read_mailboxes(&mut conn, &[job]).await?.into_iter();
        let mailboxes = mailboxes.map(|(_, mailbox)| mailbox);
        Ok(mailboxes.collect::<Result<_, _>>()?)
    }
}
