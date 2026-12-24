//! The scan before a run: the folders and the size of every message of every mailbox of a job. It
//! only reads, and keeps nothing but sums.

use std::{collections::BTreeSet, slice::from_ref};

use emaigrator_connectors::{Credential, Endpoint};
use emaigrator_core::{
    Access, ErrorClass, Folder, Limits, ListItem, ListQuery, MailError, MailSource, Plan,
    ScannedFolder, ScannedMailbox, Side, SourceCaps, Window, analyze, destination_limits, in_scope,
};
use futures_util::StreamExt;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    Engine, LeaseGuard, R,
    mailbox::{failure, wanted},
    sql_state,
};
use crate::{
    Job, Mailbox, SecretError, StoreError,
    control::{self, ring},
    draft::stored,
    queue::{self, Given, Leased},
    secrets::credential_for,
};

/// What the estimate counts for a message without a size. It is a usual message, not the largest one:
/// that one is the guess of the memory budget of a run.
const ESTIMATED_SIZE: u64 = 75_000;

/// Any database error: the scan is tried again.
fn database(error: impl Into<StoreError>) -> MailError {
    let error = error.into();
    tracing::warn!(code = sql_state(&error), "a scan stops: {error}");
    failure(ErrorClass::Unavailable, "engine:unreachable")
}

impl Engine {
    /// One claimed scan: under its lease until it ends, the lease is lost, `stop` fires or the scan
    /// is out of date.
    pub(super) async fn preflight(&self, lease: &Leased, stop: &CancellationToken) -> R<()> {
        let timing = self.timing;
        let (pool, renewed) = (self.store.pool().clone(), lease.clone());
        let guard = LeaseGuard::start(lease.since, timing, move || {
            let (pool, lease) = (pool.clone(), renewed.clone());
            async move { queue::heartbeat(&pool, &lease, timing.lease).await }
        });
        // An order that was taken back before this claim opens no server.
        if self.is_out_of_date(lease).await {
            return self.finish_item(lease).await;
        }
        let scanned = tokio::select! {
            biased;
            () = guard.lost() => {
                tracing::warn!(job = %lease.job, "the lease of a scan is lost, nothing is written");
                return Ok(());
            }
            // A scan only reads, so the next one can begin again.
            () = stop.cancelled() => return self.give_back(lease).await,
            // The scan and its source are dropped: nobody reads for an order that was taken back.
            () = self.out_of_date(lease) => return self.finish_item(lease).await,
            scanned = scan(self, lease) => scanned,
        };
        self.end_scan(lease, scanned).await
    }

    /// The job is not in `PreFlight` with the number of this scan any more. `false` after a database
    /// error: the next look asks again.
    async fn is_out_of_date(&self, lease: &Leased) -> bool {
        let job = sqlx::query_file!("src/sql/job_get.sql", lease.job, None::<Uuid>)
            .fetch_optional(self.store.pool())
            .await;
        job.is_ok_and(|job| {
            job.is_none_or(|job| job.status != "PreFlight" || job.preflight_no != lease.run_no)
        })
    }

    /// Looks every `poll`, ends when the scan is out of date.
    async fn out_of_date(&self, lease: &Leased) {
        loop {
            sleep(self.timing.poll).await;
            if self.is_out_of_date(lease).await {
                return;
            }
        }
    }

    async fn finish_item(&self, lease: &Leased) -> R<()> {
        queue::complete(&mut *self.store.pool().acquire().await?, lease).await?;
        Ok(())
    }

    /// One transaction: the end of the scan in the job, and the end of its work item. Without the
    /// lease nothing of it stays.
    async fn end_scan(&self, lease: &Leased, scanned: Result<Plan, MailError>) -> R<()> {
        use ErrorClass as C;
        let job = lease.job;
        let mut tx = self.store.pool().begin().await?;
        // `lock_job`, before the work item (CONTRACTS section 5).
        sqlx::query_file!("src/sql/lock_job.sql", job)
            .fetch_optional(&mut *tx)
            .await?;
        // `result`: what the job gets, `None` when the scan is tried again. `held`: the lease.
        let (result, held) = match &scanned {
            Err(error) if !matches!(error.class, C::Fatal | C::Rejected | C::Gone) => {
                let waits = &self.timing.unit_waits;
                let before = usize::try_from(lease.attempt - 1).unwrap_or(0);
                let wait = waits[before.min(waits.len() - 1)];
                let given = queue::retry_later(&mut tx, lease, &error.code, wait).await?;
                if given == Some(Given::Ready) {
                    tracing::warn!(%job, code = %error.code, "a scan is tried again later");
                }
                let is_dead = given == Some(Given::Dead);
                (is_dead.then_some(Err(&error.code)), given.is_some())
            }
            ended => {
                let done = queue::complete(&mut tx, lease).await?;
                (Some(ended.as_ref().map_err(|e| &e.code)), done.is_some())
            }
        };
        if !held {
            return Ok(());
        }
        // `false` also when the scan is out of date: cancelled, or started anew.
        let stored = match result {
            Some(result) => control::finish_preflight(&mut tx, job, lease.run_no, result).await?,
            None => false,
        };
        ring(&mut tx, "em_events", &job.to_string()).await?;
        tx.commit().await?;
        if let Some(Err(code)) = result
            && stored
        {
            tracing::error!(%job, %code, "the scan failed");
        }
        Ok(())
    }
}

/// Reads every mailbox of the job and says what a run would do. Writes nothing.
pub(crate) async fn scan(engine: &Engine, lease: &Leased) -> Result<Plan, MailError> {
    let store = &engine.store;
    let job = store.job(Access::System, lease.job).await;
    let job = job.map_err(database)?;
    let to = job
        .to
        .ok_or_else(|| database(sqlx::Error::Decode("no provider".into())))?;
    let mailboxes = store.mailboxes(Access::System, lease.job).await;
    let limits = destination_limits(to);
    let mut scanned = Vec::new();
    for mailbox in mailboxes.map_err(database)? {
        let id = mailbox.id;
        let found = scan_mailbox(engine, &job, &limits, mailbox).await;
        // The job gets the code only: this line says which pair it was.
        let found = found.inspect_err(|error| {
            let (job, code) = (lease.job, &error.code);
            tracing::warn!(%job, mailbox = %id, %code, "a mailbox ends the scan");
        });
        scanned.push(found?);
    }
    Ok(analyze(to, &scanned))
}

/// The source of one pair. Its session is closed on return: a test of the connection waits for it.
async fn scan_mailbox(
    engine: &Engine,
    job: &Job,
    limits: &Limits,
    mailbox: Mailbox,
) -> Result<ScannedMailbox, MailError> {
    let at = source_of(engine, job, &mailbox).await?;
    let source = engine.connectors.source(&at).await?;
    let listed = source.list_folders().await?;

    let scope_missing = job
        .include
        .iter()
        .chain(&job.exclude)
        .filter(|&entry| {
            !listed
                .iter()
                .any(|folder| in_scope(&folder.path, from_ref(entry), &[]))
        })
        .cloned()
        .collect();
    let window = Window {
        since: job.since,
        before: job.before,
    };
    let mut folders = Vec::new();
    for folder in listed {
        if !in_scope(&folder.path, &job.include, &job.exclude) {
            continue;
        }
        let mut found = empty(folder);
        if found.folder.selectable
            && let Err(error) = count(&*source, &mut found, window, limits).await
        {
            match error.class {
                // It vanished: an empty folder (CONTRACTS section 6).
                ErrorClass::Gone => found = empty(found.folder),
                ErrorClass::Rejected => {
                    let (job, mailbox, code) = (job.id, mailbox.id, &error.code);
                    tracing::warn!(%job, %mailbox, %code, "a folder is left out of the scan");
                    found = empty(Folder {
                        selectable: false,
                        ..found.folder
                    });
                    found.refused = true;
                }
                _ => return Err(error),
            }
        }
        folders.push(found);
    }
    Ok(ScannedMailbox {
        mailbox_id: mailbox.id,
        caps_missing: missing(source.caps()),
        scope_missing,
        folders,
    })
}

/// The stored connection of the source with the pair's own address and secret.
async fn source_of(engine: &Engine, job: &Job, mailbox: &Mailbox) -> Result<Endpoint, MailError> {
    let store = &engine.store;
    let read = async {
        let found = stored(&mut *store.pool().acquire().await?, job.id, Side::From).await?;
        let (spec, auth) = found.ok_or(SecretError::Broken)?;
        let pair = Some((mailbox.id, &mailbox.source));
        let found = credential_for(store, job.tenant, job.id, Side::From, (&spec, auth), pair);
        let secret = found.await?.1;
        Ok(Endpoint {
            spec,
            credential: Credential { auth, secret },
            mailbox: mailbox.source.clone(),
        })
    };
    read.await.map_err(|error| match error {
        StoreError::Secret(SecretError::Broken | SecretError::Config(_)) => {
            failure(ErrorClass::Fatal, "engine:secret-unreadable")
        }
        other => database(other),
    })
}

fn empty(folder: Folder) -> ScannedFolder {
    ScannedFolder {
        folder,
        messages: 0,
        bytes: 0,
        too_large: 0,
        large: 0,
        refused: false,
    }
}

/// Adds what a run would copy from this folder. The stream is dropped on return.
async fn count(
    source: &dyn MailSource,
    found: &mut ScannedFolder,
    window: Window,
    limits: &Limits,
) -> Result<(), MailError> {
    use emaigrator_core::IssueType as I;
    let query = ListQuery {
        window,
        attachments: false,
    };
    let mut items = source.list_messages(&found.folder, query);
    while let Some(item) = items.next().await {
        let size = match item? {
            ListItem::Message(meta) if wanted(&meta, window) => meta.size,
            ListItem::Message(_) => continue,
            ListItem::Unreadable { .. } => None,
        };
        let size = size.unwrap_or(ESTIMATED_SIZE);
        found.messages += 1;
        found.bytes += size;
        match limits.size_issue(size) {
            Some(I::MessageTooLarge) => found.too_large += 1,
            Some(I::MessageLarge) => found.large += 1,
            _ => {}
        }
    }
    Ok(())
}

/// The names of what the source cannot supply.
fn missing(caps: SourceCaps) -> BTreeSet<&'static str> {
    // Taken apart, so that a new capability does not compile until it is here.
    let SourceCaps {
        flags,
        received_date,
        date_filter,
        counts,
        attachments,
    } = caps;
    [
        (flags, "flags"),
        (received_date, "received_date"),
        (date_filter, "date_filter"),
        (counts, "counts"),
        (attachments, "attachments"),
    ]
    .into_iter()
    .filter_map(|(has, name)| (!has).then_some(name))
    .collect()
}
