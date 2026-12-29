//! What a page shows of a job: the row, the sums over its mailboxes and folders, and its connections.

use emaigrator_connectors::ConnectionSpec;
use emaigrator_core::{Access, Account, AuthMethod, ErrorCode, JobStatus, Side};
use serde::Deserialize;
use sqlx::PgConnection;
use time::{OffsetDateTime, serde::rfc3339};
use uuid::Uuid;

use crate::{
    Counts, Job, Page, Store, StoreError,
    jobs::{cancelling, read_jobs, tenant_id, word},
    secrets::missing,
    store::{SNAPSHOT, decode},
};

type R<T> = Result<T, StoreError>;

#[derive(Clone, Debug)]
pub struct ConnectionInfo {
    pub side: Side,
    pub auth: AuthMethod,
    pub spec: ConnectionSpec,
    pub has_secret: bool,
    pub tested_at: Option<OffsetDateTime>,
    pub test_ok: Option<bool>,
    pub test_code: Option<ErrorCode>,
}

/// Everything `Migration` and `Progress` of api.ts need, in one read.
#[derive(Clone, Debug)]
pub struct JobView {
    /// Always without its plan.
    pub job: Job,
    pub mailbox_count: i64,
    pub counts: Counts,
    pub msgs_per_min: i64,
    pub throttled: bool,
    pub folders_done: i64,
    pub folders_total: i64,
    pub backfilled: i64,
    pub connections: Vec<ConnectionInfo>,
}

/// One entry of the JSON list that `job_view.sql` makes.
#[derive(Deserialize)]
struct Connection {
    side: Side,
    auth: AuthMethod,
    spec: ConnectionSpec,
    has_secret: bool,
    #[serde(deserialize_with = "rfc3339::option::deserialize")]
    tested_at: Option<OffsetDateTime>,
    test_ok: Option<bool>,
    test_code: Option<String>,
}

/// Newest first. Knows no tenant: the caller has checked the ids. One statement, so the state of a job and its counts
/// are of the same moment.
pub(crate) async fn read_views(conn: &mut PgConnection, jobs: &[Uuid]) -> R<Vec<JobView>> {
    let views = read_each_view(conn, jobs).await?.into_iter();
    Ok(views.collect::<Result<_, _>>()?)
}

/// Like `read_views`. The inner error is of one job, with a value that this program does not know.
pub(crate) async fn read_each_view(
    conn: &mut PgConnection,
    jobs: &[Uuid],
) -> R<Vec<Result<JobView, sqlx::Error>>> {
    let rows = sqlx::query_file!("src/sql/job_view.sql", jobs)
        .fetch_all(conn)
        .await?;
    let views = rows.into_iter().map(|row| {
        let job = Job {
            id: row.id,
            tenant: tenant_id(row.tenant_id)?,
            cancelling: cancelling(&row.status, &row.desired_state),
            status: word(row.status)?,
            mode: word(row.job_mode)?,
            run_no: row.run_no,
            preflight_no: row.preflight_no,
            version: row.version,
            from: row.from_provider.map(word).transpose()?,
            to: row.to_provider.map(word).transpose()?,
            is_batch: row.is_batch,
            wizard_step: row.wizard_step,
            include: decode(row.include_folders)?,
            exclude: decode(row.exclude_folders)?,
            since: row.since,
            before: row.before,
            store_subjects: row.store_subjects,
            keep_secrets_until: row.keep_secrets_until,
            plan: None,
            error_code: row.error_code.map(|code| ErrorCode::new(&code)),
            created_at: row.created_at,
            started_at: row.started_at,
            finished_at: row.finished_at,
            data_deleted_at: row.data_deleted_at,
        };
        let connections: Option<Vec<Connection>> = row.connections.map(decode).transpose()?;
        let connections = connections.into_iter().flatten().map(|row| ConnectionInfo {
            side: row.side,
            auth: row.auth,
            spec: row.spec,
            has_secret: row.has_secret,
            tested_at: row.tested_at,
            test_ok: row.test_ok,
            test_code: row.test_code.map(|code| ErrorCode::new(&code)),
        });
        Ok(JobView {
            job,
            mailbox_count: row.mailboxes,
            counts: Counts {
                total: row.total,
                migrated: row.migrated,
                skipped: row.skipped,
                failed: row.failed,
            },
            msgs_per_min: row.msgs_per_min,
            throttled: row.throttled,
            folders_done: row.folders_done,
            folders_total: row.folders,
            backfilled: row.backfilled,
            connections: connections.collect(),
        })
    });
    Ok(views.collect())
}

impl Store {
    pub async fn view(&self, access: Access, job: Uuid) -> R<JobView> {
        // `NotFound` for a job of another tenant. The statement below has no tenant of its own.
        self.job(access, job).await?;
        let mut conn = self.pool().acquire().await?;
        let mut view = read_views(&mut conn, &[job]).await?;
        let mut view = view.pop().ok_or(StoreError::NotFound)?;
        // A password that no key opens has to be typed again, as one that is gone. That of the connection opens its own
        // account only while the list has none for it.
        for gone in missing(&mut conn, &*self.keys, job).await? {
            for side in &mut view.connections {
                let own = side.spec.default_account().map(Account::as_str);
                let is_other = |mailbox: &Account| {
                    own.is_none_or(|own| !own.eq_ignore_ascii_case(mailbox.as_str()))
                };
                side.has_secret &=
                    side.side != gone.side || gone.mailbox.as_ref().is_some_and(is_other);
            }
        }
        Ok(view)
    }

    pub async fn views(
        &self,
        access: Access,
        status: Option<JobStatus>,
        search: Option<&str>,
        page: Page,
    ) -> R<Vec<JobView>> {
        // One snapshot: a job deleted between the two would make a full page look like the last one.
        let mut tx = self.pool().begin_with(SNAPSHOT).await?;
        // Limited to the tenant, as in `view`.
        let jobs = read_jobs(&mut tx, access, status, search, page).await?;
        let jobs: Vec<_> = jobs.iter().map(|job| job.id).collect();
        let views = read_views(&mut tx, &jobs).await?;
        tx.commit().await?;
        Ok(views)
    }
}
