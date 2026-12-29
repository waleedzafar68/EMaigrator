//! One mailbox from claim to finish, in the order of CONTRACTS section 5.
//!
//! A `MailError` that leaves a step ends the whole claim, and its class alone says how: see `run`.

use std::{
    collections::{HashMap, HashSet, hash_map::Entry},
    panic::AssertUnwindSafe,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use emaigrator_connectors::{Credential, Endpoint};
use emaigrator_core::{
    Account, Attachments, Attempt, DestId, ErrorClass, ErrorCode, Folder, FolderFix, FolderPath,
    FolderRole, IdentityKey, IssueType, ItemKind, ListItem, ListQuery, MailDestination, MailError,
    MailSource, MessageMeta, MigrationKey, Mode, Opened, ProviderId, Side, SourceRef, TenantId,
    Window, WriteJournal, WriteRequest, Written, destination_limits, in_scope,
    resolve_destinations,
};
use futures_util::{FutureExt, StreamExt, future::join, stream};
use sqlx::{PgPool, PgTransaction, types::JsonValue};
use time::OffsetDateTime;
use tokio::{
    sync::{OnceCell, SemaphorePermit},
    time::{Instant, sleep},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    Engine, Failures, LeaseGuard, Rate, Timing,
    reconcile::{Merged, copy_by_message_id, merged, note_copies, reconcile_folder},
    retry_wait, server_away, sign_in, sql_state,
    verify::verify_mailbox,
};
use crate::{
    Counts, SecretError, Store, StoreError,
    control::{self, End, Ended, lowercase, ring},
    draft::stored,
    jobs::word,
    ledger::{self, FolderRow, NewRow, Numbers, OpenRow, Outcome},
    queue::{self, Leased, Wish},
    secrets::{KEY_SERVICE, credential_for},
    store::decode,
};

type R<T> = Result<T, MailError>;

/// Listed messages that one transaction stores.
pub(super) const CHUNK: usize = 1000;
/// So many of the longest waits between two claims: an hour. A claim that lasts longer did good work. One that
/// always fails at the same folder ends within minutes, after the tries of `call`.
const GOOD_WORK: u32 = 12;
/// That hour counts for so many claims in a row without a new copy. A mailbox that is read for an hour each time, and then
/// always fails at the same place, went on for weeks otherwise. So it ends after three days or more: 48 claims of an hour
/// and the waits of 5 minutes between them take 52 hours, and then comes the day. With claims of 6 hours it is 13 days.
///
/// Known limit: claims are counted and not days. With claims of 24 hours it is 49 days.
const HOURS: i32 = 48;
/// Counted for a message whose size nobody knows.
const UNKNOWN_SIZE: u64 = 35 * 1024 * 1024;

pub(super) fn failure(class: ErrorClass, code: &str) -> MailError {
    MailError {
        class,
        code: ErrorCode::new(code),
    }
}

/// A pause, a cancel, a stop or a lost lease. `end_mailbox` finds out which.
fn interrupted() -> MailError {
    failure(ErrorClass::Interrupted, "engine:interrupted")
}

/// Any database error: the mailbox is tried again, and no message is to blame.
fn database(error: impl Into<StoreError>) -> MailError {
    let error = error.into();
    tracing::warn!(
        code = sql_state(&error),
        "the work on a mailbox stops: {error}"
    );
    failure(ErrorClass::Unavailable, "engine:unreachable")
}

/// Works on one claimed mailbox until it ends, the lease is lost or `stop` fires. Its span holds
/// ids and numbers only, because a collector gets it: no address, folder name or subject.
#[tracing::instrument(
    name = "mailbox",
    skip_all,
    fields(job = %lease.job, mailbox = lease.mailbox.map(tracing::field::display), run = lease.run_no)
)]
pub(super) async fn run(engine: Arc<Engine>, lease: Leased, stop: CancellationToken) {
    let Some(mailbox) = lease.mailbox else { return };
    tracing::debug!("mailbox claimed");
    let timing = engine.timing;
    let (pool, renewed) = (engine.store.pool().clone(), lease.clone());
    let guard = LeaseGuard::start(lease.since, timing, move || {
        let (pool, lease) = (pool.clone(), renewed.clone());
        async move { queue::heartbeat(&pool, &lease, timing.lease).await }
    });
    let hold = Hold::new(engine, lease, mailbox, stop);
    let work = async {
        let late = async {
            hold.stop.cancelled().await;
            sleep(timing.shutdown).await;
        };
        let done = tokio::select! {
            biased;
            // What is dropped here stays `Writing`. The next claim looks before it writes.
            () = late => Err(interrupted()),
            done = work(&hold) => done,
        };
        hold.ended.cancel();
        done
    };
    let done = tokio::select! {
        // After a freeze both are ready at once, and only this order stops the old worker in time.
        biased;
        () = guard.lost() => {
            tracing::warn!(%mailbox, "the lease is lost, nothing more is written");
            return;
        }
        // The last save is over before the end: both lock the same rows.
        (done, ()) = join(work, hold.save_progress()) => done,
    };
    let refused = lock(&hold.progress).refused.take();
    let end = match &done {
        Ok(()) => End::Done,
        Err(error) => match error.class {
            ErrorClass::Interrupted => End::GiveBack,
            ErrorClass::Unavailable
            | ErrorClass::Throttled { .. }
            | ErrorClass::Transient { .. } => End::Retry {
                code: &error.code,
                wait: hold.wait_for_next_claim(),
            },
            ErrorClass::Rejected | ErrorClass::Gone | ErrorClass::Fatal => match &refused {
                Some(folder) => End::Refused {
                    code: &error.code,
                    folder,
                },
                None => End::Failed(&error.code),
            },
        },
    };
    let stored = control::end_mailbox(&hold.engine.store, &hold.lease, end);
    match hold.engine.in_lease(stored).await {
        Ok(Ended::Lost) => tracing::warn!(%mailbox, "the lease was lost at the end"),
        Ok(ended @ Ended::Closed { .. }) => {
            tracing::info!(%mailbox, ?end, ?ended, "mailbox finished");
        }
        Ok(ended) => tracing::info!(%mailbox, ?end, ?ended, "work on a mailbox ended"),
        Err(error) => {
            let code = sql_state(&error);
            tracing::error!(%mailbox, code, "the end is not stored, the lease runs out: {error}");
        }
    }
}

/// What the user sees of a mailbox at work.
#[derive(PartialEq)]
struct Shown {
    counts: Counts,
    per_minute: i32,
    folder: Option<FolderPath>,
    throttled_until: Option<OffsetDateTime>,
}

pub(super) struct Progress {
    pub(super) counts: Counts,
    rate: Rate,
    pub(super) folder: Option<FolderPath>,
    /// The folder that the destination refused to make, with its name there.
    refused: Option<FolderPath>,
    throttled_until: Option<OffsetDateTime>,
}

/// One claimed mailbox before its ends are open: the lease, the reasons to stop, and the progress.
pub(super) struct Hold {
    pub(super) engine: Arc<Engine>,
    lease: Leased,
    pub(super) mailbox: Uuid,
    stop: CancellationToken,
    /// The first error that ends this claim. Messages in progress end first, no new one begins.
    halted: OnceLock<MailError>,
    /// When the wish of the user was last read.
    asked: Mutex<Instant>,
    pub(super) progress: Mutex<Progress>,
    /// This claim made a row Migrated.
    copied: AtomicBool,
    /// Since when both mailboxes answer in this claim.
    answered: OnceLock<Instant>,
    /// This claim began the day of `retry_later` anew.
    went_on: AtomicBool,
    ended: CancellationToken,
}

pub(super) fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Hold {
    fn new(engine: Arc<Engine>, lease: Leased, mailbox: Uuid, stop: CancellationToken) -> Self {
        let now = Instant::now();
        Self {
            engine,
            lease,
            mailbox,
            stop,
            halted: OnceLock::new(),
            asked: Mutex::new(now),
            progress: Mutex::new(Progress {
                counts: Counts::default(),
                rate: Rate::new(now),
                folder: None,
                refused: None,
                throttled_until: None,
            }),
            copied: AtomicBool::new(false),
            answered: OnceLock::new(),
            went_on: AtomicBool::new(false),
            ended: CancellationToken::new(),
        }
    }

    fn timing(&self) -> &Timing {
        &self.engine.timing
    }

    pub(super) fn pool(&self) -> &PgPool {
        self.engine.store.pool()
    }

    pub(super) fn run_no(&self) -> i32 {
        self.lease.run_no
    }

    /// Every query of a claim goes through here. The heartbeat has a connection of its own, so the
    /// lease alone does not end a query whose connection went silent.
    pub(super) fn db<T, E: Into<StoreError>>(
        &self,
        query: impl Future<Output = Result<T, E>>,
    ) -> impl Future<Output = R<T>> {
        let query = async { query.await.map_err(Into::into) };
        let query = self.engine.in_lease(query);
        async { query.await.map_err(database) }
    }

    /// The only way to write `ledger`, `folders` or `mailboxes`.
    pub(super) async fn fenced(&self) -> R<PgTransaction<'_>> {
        let tx = self.db(queue::fenced(self.pool(), &self.lease)).await?;
        tx.ok_or_else(interrupted)
    }

    /// Reads the wish of the user.
    async fn ask(&self) -> R<()> {
        *lock(&self.asked) = Instant::now();
        match self.db(queue::wish(self.pool(), &self.lease)).await? {
            Some(Wish::Run) => Ok(()),
            _ => Err(interrupted()),
        }
    }

    /// `Err`: nothing new may begin. Reads the wish at most every `poll`.
    pub(super) async fn check(&self) -> R<()> {
        if let Some(error) = self.halted.get() {
            return Err(error.clone());
        }
        if self.stop.is_cancelled() {
            return Err(interrupted());
        }
        let is_fresh = lock(&self.asked).elapsed() < self.timing().poll;
        if is_fresh { Ok(()) } else { self.ask().await }
    }

    /// Waits, but not longer than the work may go on.
    async fn unless_stopped<T>(&self, wait: impl Future<Output = T>) -> R<T> {
        let stopped = async {
            loop {
                tokio::select! {
                    () = self.stop.cancelled() => {}
                    () = sleep(self.timing().poll) => {}
                }
                if let Err(error) = self.check().await {
                    return error;
                }
            }
        };
        tokio::select! {
            done = wait => Ok(done),
            error = stopped => Err(error),
        }
    }

    /// Waits when the same request is worth another try. `Err`: it is not, or the work must stop.
    pub(super) async fn again(&self, error: MailError, failures: &mut Failures) -> R<()> {
        let throttled = matches!(error.class, ErrorClass::Throttled { .. });
        let wait = retry_wait(self.timing(), error, failures)?;
        if throttled {
            let until = &mut lock(&self.progress).throttled_until;
            *until = (*until).max(Some(OffsetDateTime::now_utc() + wait));
        }
        self.unless_stopped(sleep(wait)).await
    }

    /// A request that is about no single message: a read, or a folder that is made. It may be dropped
    /// at any moment, so a pause ends it within `poll`. When it fails for the fourth time, the mailbox waits.
    pub(super) async fn call<T, F>(&self, request: impl Fn() -> F) -> R<T>
    where
        F: Future<Output = R<T>>,
    {
        let mut failures = Failures::default();
        loop {
            self.check().await?;
            let error = match self.unless_stopped(Box::pin(request())).await? {
                Ok(done) => return Ok(done),
                Err(error) => error,
            };
            let again = self.again(error, &mut failures).await;
            again.map_err(server_away)?;
        }
    }

    /// Opens the new mailbox, unless the one account of all pairs has refused its password (`SignIn`).
    pub(super) async fn destination(&self, at: &Endpoint) -> R<Box<dyn MailDestination>> {
        let engine = &self.engine;
        if at.spec.provider() != ProviderId::Imap {
            return self.call(|| engine.connectors.destination(at)).await;
        }
        let key = (self.lease.job, at.mailbox.as_str().to_ascii_lowercase());
        let known = lock(&engine.sign_ins).get(&key).cloned();
        let known = known.filter(|(run_no, _)| *run_no == self.run_no());
        if let Some((_, Err(refused))) = known {
            return Err(refused);
        }
        let opened = self.call(|| engine.connectors.destination(at)).await;
        if let Some(said) = sign_in(&opened) {
            let mut sign_ins = lock(&engine.sign_ins);
            // As it is now: another pair can have asked in the meantime.
            let known = sign_ins.get(&key);
            let is_good =
                known.is_some_and(|(run_no, said)| *run_no == self.run_no() && said.is_ok());
            if is_good && said.is_err() {
                sign_ins.remove(&key);
            } else {
                sign_ins.insert(key, (self.run_no(), said));
            }
        }
        opened
    }

    /// Three times the size of the message: what the work on it can take.
    pub(super) async fn memory(&self, size: Option<u64>) -> R<SemaphorePermit<'_>> {
        let kib = size
            .unwrap_or(UNKNOWN_SIZE)
            .saturating_mul(3)
            .div_ceil(1024);
        let kib = u32::try_from(kib).unwrap_or(u32::MAX);
        let kib = kib.clamp(1, self.engine.memory_kib);
        let permit = self.unless_stopped(self.engine.memory.acquire_many(kib));
        permit.await?.map_err(|_| interrupted())
    }

    pub(super) async fn count(&self, tx: &mut PgTransaction<'_>) -> R<()> {
        let counts = self.db(ledger::counts(tx, self.mailbox, self.run_no()));
        let counts = counts.await?;
        lock(&self.progress).counts = counts;
        Ok(())
    }

    fn shown(&self) -> Shown {
        let progress = lock(&self.progress);
        let now = OffsetDateTime::now_utc();
        Shown {
            counts: progress.counts,
            per_minute: progress.rate.per_minute(Instant::now()),
            folder: progress.folder.clone(),
            throttled_until: progress.throttled_until.filter(|&until| until > now),
        }
    }

    /// Stores the progress when it changed, until the work has ended. Never in the middle of a save.
    async fn save_progress(&self) {
        // Before the counts are read there is nothing to show, and an earlier claim may have stored some.
        let mut stored = self.shown();
        loop {
            tokio::select! {
                biased;
                () = self.ended.cancelled() => return,
                () = sleep(self.timing().progress) => {}
            }
            let answered = self.answered.get().map(Instant::elapsed);
            let hour = self.timing().unit_waits[3] * GOOD_WORK;
            if self.lease.attempt <= HOURS && answered.is_some_and(|time| time > hour) {
                // An error is in the log, and the next round tries again.
                _ = self.went_on().await;
            }
            let shown = self.shown();
            if shown == stored {
                continue;
            }
            match self.engine.in_lease(self.save(&shown)).await {
                Ok(()) => stored = shown,
                // The next round tries again.
                Err(error) => {
                    let (mailbox, code) = (self.mailbox, sql_state(&error));
                    tracing::warn!(%mailbox, code, "the progress is not saved, the work goes on: {error}");
                }
            }
        }
    }

    async fn save(&self, shown: &Shown) -> Result<(), StoreError> {
        let Some(mut tx) = queue::fenced(self.pool(), &self.lease).await? else {
            // The guard knows it too.
            return Ok(());
        };
        let folder = shown.folder.as_ref();
        sqlx::query_file!(
            "src/sql/save_progress.sql",
            self.mailbox,
            shown.counts.total,
            shown.counts.migrated,
            shown.counts.skipped,
            shown.counts.failed,
            shown.per_minute,
            folder.map(|path| JsonValue::from(path.segments())),
            shown.throttled_until
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let job = self.lease.job.to_string();
        ring(&mut *self.pool().acquire().await?, "em_events", &job).await?;
        Ok(())
    }

    /// `made_progress` gave every attempt back, so the waits begin again.
    fn wait_for_next_claim(&self) -> Duration {
        let copied = self.copied.load(Ordering::Relaxed);
        let before = if copied { 0 } else { self.lease.attempt - 1 };
        let waits = &self.timing().unit_waits;
        let index = usize::try_from(before).unwrap_or(0).min(waits.len() - 1);
        waits[index]
    }

    /// After a commit that made a row Migrated, or noted in open rows the copies that another tool had made.
    pub(super) async fn made_progress(&self) -> R<()> {
        if !self.copied.load(Ordering::Relaxed) {
            self.db(queue::made_progress(self.pool(), &self.lease))
                .await?;
            self.copied.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    /// After good work that brings no new message: a folder is listed, or this claim lasts for long and both
    /// mailboxes answered at its beginning. While one of them is away, no claim comes so far, so a mailbox that
    /// answers is never given up for two short failures that are a day apart, and one that is away always is.
    /// One rest: a claim after a failure in which only the two lists of folders are throttled, for a whole day. When it then
    /// fails before the first folder is listed, the mailbox is given up although it answered.
    async fn went_on(&self) -> R<()> {
        if !self.went_on.load(Ordering::Relaxed) {
            self.db(queue::went_on(self.pool(), &self.lease)).await?;
            self.went_on.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Stores what happened to one message.
    async fn finish_row(&self, row: i64, outcome: Outcome<'_>) -> R<()> {
        let mut added = Counts::default();
        match outcome {
            Outcome::Migrated(..) => added.migrated = 1,
            // It vanished before its copy, so it is in no count.
            Outcome::Skipped(_) => added.total = -1,
            Outcome::Failed(_) => added.failed = 1,
        }
        let mut tx = self.fenced().await?;
        let changed = ledger::finish_row(&mut tx, row, self.run_no(), outcome);
        let changed = self.db(changed).await?;
        self.db(tx.commit()).await?;
        if changed {
            if added.migrated > 0 {
                crate::metrics::migrated();
            }
            if added.failed > 0 {
                crate::metrics::parked();
            }
            let mut progress = lock(&self.progress);
            progress.counts.migrated += added.migrated;
            progress.counts.total += added.total;
            progress.counts.failed += added.failed;
            if added.migrated > 0 {
                progress.rate.done(Instant::now());
            }
        }
        if added.migrated > 0 {
            self.made_progress().await?;
        }
        Ok(())
    }
}

/// What one claim holds: the lease, both open ends, the settings of the job.
pub(super) struct Unit<'h> {
    pub(super) hold: &'h Hold,
    pub(super) from: Box<dyn MailSource>,
    pub(super) to: Box<dyn MailDestination>,
    /// Opens `to` once more.
    pub(super) dest: Endpoint,
    pub(super) settings: JobSettings,
    /// Filled by the first call of `find_moved`.
    moved: OnceCell<Moved>,
    /// Mode `Reconcile`: the attachments of each source message, by row of `folders`. Only in memory. A folder
    /// that this claim did not list, or that cannot hold mail, is not there.
    pub(super) names: Mutex<HashMap<i64, Names>>,
    /// As they were at the beginning of this claim.
    pub(super) source_folders: OnceCell<Vec<Folder>>,
    dest_folders: OnceCell<Vec<Folder>>,
}

/// A message that the listing did not show is not there: nobody knows its attachments.
pub(super) type Names = HashMap<SourceRef, Attachments>;

pub(super) struct JobSettings {
    tenant: TenantId,
    mode: Mode,
    to: ProviderId,
    /// Both sides have this provider.
    is_one_kind: bool,
    pub(super) include: Vec<FolderPath>,
    pub(super) exclude: Vec<FolderPath>,
    pub(super) window: Window,
    store_subjects: bool,
    source: Account,
    dest: Account,
    enumerated_run: Option<i32>,
}

/// A source folder, and where its mail goes.
pub(super) struct Route {
    pub(super) source: Folder,
    pub(super) dest: Folder,
    pub(super) seen: Seen,
}

/// Only at a destination that stores no key: what was there, with the Message-ID of a message that is written now, before the first
/// write of this claim. None of it is the copy of that message.
#[derive(Default)]
pub(super) struct Seen {
    pub(super) entries: HashMap<IdentityKey, Vec<DestId>>,
    /// The ids that the ledger had for them before the server numbered the folder anew. They are other ones now, and count once all the same.
    pub(super) held: HashSet<DestId>,
}

/// What a destination folder holds, by migration key. `others`: the ids of the entries without a key.
#[derive(Default)]
pub(super) struct Entries {
    pub(super) keys: HashMap<MigrationKey, DestId>,
    pub(super) others: HashSet<DestId>,
}

/// `Entries` of all folders together, each with its place in `folders`. The later look wins.
#[derive(Default)]
struct Moved {
    folders: Vec<Folder>,
    keys: HashMap<MigrationKey, (usize, DestId)>,
    others: HashMap<DestId, usize>,
}

async fn work(hold: &Hold) -> R<()> {
    // First of all: an expired item of a paused job can be claimed.
    if hold.stop.is_cancelled() {
        return Err(interrupted());
    }
    hold.ask().await?;
    let settings = settings(hold).await?;
    let mut tx = hold.fenced().await?;
    let started = sqlx::query_file!("src/sql/start_mailbox.sql", hold.mailbox);
    hold.db(started.execute(&mut *tx)).await?;
    if settings.enumerated_run != Some(hold.run_no()) {
        // Before the sign-in: a run that fails there does not show the refusal of an earlier run.
        hold.db(ledger::clear_folder_errors(&mut tx, hold.mailbox))
            .await?;
    }
    hold.count(&mut tx).await?;
    hold.db(tx.commit()).await?;

    // Both secrets come before the first sign-in.
    let open = async |side, own| {
        let (store, job) = (&hold.engine.store, hold.lease.job);
        let found = endpoint(store, settings.tenant, job, side, (hold.mailbox, own));
        // Within the time of a query, and a pause ends it: it may ask a key service.
        hold.unless_stopped(hold.engine.in_lease(async { Ok(found.await) }))
            .await?
            .map_err(database)?
    };
    let source = open(Side::From, &settings.source).await?;
    let dest = open(Side::To, &settings.dest).await?;
    let is_one_kind = settings.is_one_kind;
    let (of_old, of_new) = (of(Side::From, is_one_kind), of(Side::To, is_one_kind));
    let from = hold.call(|| hold.engine.connectors.source(&source)).await;
    let unit = Unit {
        from: from.map_err(of_old)?,
        to: hold.destination(&dest).await.map_err(of_new)?,
        dest,
        hold,
        settings,
        moved: OnceCell::new(),
        names: Mutex::default(),
        source_folders: OnceCell::new(),
        dest_folders: OnceCell::new(),
    };
    // To open a mailbox may ask nobody. Before any work: while one side is away the other one still answers, and
    // what it brings must not look like progress.
    let (folders, hidden) = unit.source_list().await.map_err(of_old)?;
    let (include, exclude) = (&unit.settings.include, &unit.settings.exclude);
    let is_inside = |folder: &Folder| in_scope(&folder.path, include, exclude);
    // Without a folder in scope there is nothing to make in the new mailbox, so an answer of it ends nothing.
    if folders.iter().any(is_inside) {
        // Also before the first folder is made, or a refusal of this reading would pass for a refusal of that folder.
        let there = hold.call(|| unit.to.list_folders()).await;
        _ = unit.dest_folders.set(there.map_err(of_new)?);
    }
    _ = unit.source_folders.set(folders.clone());
    _ = hold.answered.set(Instant::now());
    let mut dests = HashMap::new();
    if unit.settings.enumerated_run != Some(hold.run_no()) {
        unit.list(folders, hidden, &mut dests).await?;
    }
    unit.copy(&mut dests).await?;
    verify_mailbox(&unit, &dests).await
}

async fn settings(hold: &Hold) -> R<JobSettings> {
    let row = sqlx::query_file!("src/sql/unit.sql", hold.mailbox).fetch_optional(hold.pool());
    let row = hold.db(row).await?.ok_or_else(interrupted)?;
    let read = || {
        let missing = |what: &str| sqlx::Error::Decode(format!("no {what}").into());
        Ok(JobSettings {
            tenant: TenantId::new(row.tenant_id).ok_or_else(|| missing("tenant"))?,
            mode: word(row.mode)?,
            is_one_kind: row.from_provider == row.to_provider,
            to: word(row.to_provider.ok_or_else(|| missing("provider"))?)?,
            include: decode(row.include_folders)?,
            exclude: decode(row.exclude_folders)?,
            window: Window {
                since: row.since,
                before: row.before,
            },
            store_subjects: row.store_subjects,
            source: word(row.source_account)?,
            dest: word(row.dest_account)?,
            enumerated_run: row.enumerated_run,
        })
    };
    read().map_err(|error: sqlx::Error| database(error))
}

/// Two servers of one kind refuse with the same codes, so the code names the mailbox. Our own words are of no mailbox.
pub(super) fn of(side: Side, is_one_kind: bool) -> impl Fn(MailError) -> MailError + Copy {
    move |mut error| {
        if is_one_kind && !error.code.as_str().starts_with("engine:") {
            error.code = error.code.of(side);
        }
        error
    }
}

/// The stored connection of one side with the own address of a pair, `(mailboxes.id, address)`.
/// The scan calls it too.
pub(super) async fn endpoint(
    store: &Store,
    tenant: TenantId,
    job: Uuid,
    side: Side,
    pair: (Uuid, &Account),
) -> R<Endpoint> {
    let read = async {
        let stored = stored(&mut *store.pool().acquire().await?, job, side).await?;
        let (spec, auth) = stored.ok_or(SecretError::Broken)?;
        let found = credential_for(store, tenant, job, side, (&spec, auth), Some(pair));
        let secret = found.await?.1;
        Ok(Endpoint {
            spec,
            credential: Credential { auth, secret },
            mailbox: pair.1.clone(),
        })
    };
    read.await.map_err(|error| match error {
        StoreError::Secret(SecretError::Broken) => {
            failure(ErrorClass::Fatal, "engine:secret-unreadable")
        }
        // Also a refusal is no end: a failed job loses its passwords, and an admin can enable the
        // key again.
        StoreError::Secret(error) => {
            tracing::warn!("the work on a mailbox waits for the key: {error}");
            failure(ErrorClass::Unavailable, KEY_SERVICE)
        }
        other => database(other),
    })
}

/// The filter of every listing of the source: received inside the window, and `ItemKind::Mail`. 06.1 calls it too.
/// A message whose date nobody knows is inside: it must not vanish.
pub(super) fn wanted(meta: &MessageMeta, window: Window) -> bool {
    let is_inside = meta.received_at.is_none_or(|date| {
        window.since.is_none_or(|since| date >= since)
            && window.before.is_none_or(|before| date < before)
    });
    is_inside && meta.kind == ItemKind::Mail
}

/// Step 2: folders and messages.
impl Unit<'_> {
    /// The folders of the source, and the only way to them: first those that it shows. Nothing is copied out of a hidden one: the
    /// plan names those.
    async fn source_list(&self) -> R<(Vec<Folder>, Vec<Folder>)> {
        let folders = self.hold.call(|| self.from.list_folders()).await?;
        Ok(folders.into_iter().partition(|folder| !folder.hidden))
    }

    pub(super) async fn shown_folders(&self) -> R<Vec<Folder>> {
        self.source_list().await.map(|(shown, _)| shown)
    }

    /// `folders` and `hidden`: all of the source. Fills `dests`: the destination folder of each row of `folders`.
    async fn list(
        &self,
        mut folders: Vec<Folder>,
        mut hidden: Vec<Folder>,
        dests: &mut HashMap<i64, Folder>,
    ) -> R<()> {
        let (hold, run) = (self.hold, self.hold.run_no());
        let JobSettings {
            include, exclude, ..
        } = &self.settings;
        folders.retain(|folder| in_scope(&folder.path, include, exclude));
        hidden.retain(|folder| {
            let may_have_mail = folder.selectable && folder.count != Some(0);
            may_have_mail && in_scope(&folder.path, include, exclude)
        });
        let planned = self.plan(&folders).await?;

        let mut tx = hold.fenced().await?;
        let mut rows = Vec::with_capacity(folders.len());
        for (folder, (_, dest)) in folders.iter().zip(&planned) {
            // A stored `dest_path` wins, so a second run never moves a folder.
            let row = ledger::save_folder(&mut tx, hold.mailbox, folder, dest);
            rows.push(hold.db(row).await?);
        }
        let listed: HashSet<_> = rows.iter().map(|row| row.id).collect();
        let mut of_others = Vec::new();
        for row in hold.db(ledger::folders(&mut tx, hold.mailbox)).await? {
            if listed.contains(&row.id) {
                continue;
            }
            // An earlier run saw it. Now the source hides it, or has it no more.
            if hidden.iter().any(|folder| folder.path == row.source) {
                of_others.push(row.id);
            } else {
                hold.db(ledger::close_gone(&mut tx, row.id, run)).await?;
            }
        }
        hold.db(tx.commit()).await?;
        for id in of_others {
            let code = ErrorCode::new("engine:folder-of-others");
            self.leave_out(id, &code).await?;
        }

        for row in &rows {
            let dest = self.make_folder(row).await?;
            dests.insert(row.id, dest);
        }
        for (row, folder) in rows.iter().zip(&folders) {
            if row.enumerated_run == Some(run) {
                continue;
            }
            lock(&hold.progress).folder = Some(row.source.clone());
            match hold.call(|| self.list_folder(row.id, folder)).await {
                // Only `list_messages` answers so in there.
                Err(error) if error.class == ErrorClass::Rejected => {
                    self.leave_out(row.id, &error.code).await?;
                }
                listed => {
                    listed?;
                    hold.went_on().await?;
                }
            }
        }
        let mut tx = hold.fenced().await?;
        hold.db(ledger::mailbox_listed(&mut tx, hold.mailbox, run))
            .await?;
        hold.db(tx.commit()).await
    }

    /// Finds or makes the destination folder. When it is refused, the mailbox ends and names the folder.
    async fn make_folder(&self, row: &FolderRow) -> R<Folder> {
        let hold = self.hold;
        // Without our key the copies are found only where they lie. A folder that somebody else has made since can fit the path better.
        let mut there = self.dest_folders.get().into_iter().flatten();
        let is_own =
            |folder: &&Folder| folder.selectable && row.dest_ref.as_ref() == Some(&folder.native);
        if !self.to.stores_key()
            && let Some(own) = there.find(is_own)
        {
            // The number is that of the beginning of this claim.
            let count = None;
            return Ok(Folder {
                count,
                ..own.clone()
            });
        }
        let make = || async {
            let made = self.to.ensure_folder(&row.dest).await;
            if matches!(&made, Err(error) if error.class == ErrorClass::Rejected) {
                lock(&hold.progress).refused = Some(row.dest.clone());
            }
            made
        };
        let dest = hold.call(make).await?;
        if row.dest_ref.as_ref() != Some(&dest.native) {
            let mut tx = hold.fenced().await?;
            hold.db(ledger::folder_dest(&mut tx, row.id, &dest.native))
                .await?;
            hold.db(tx.commit()).await?;
        }
        Ok(dest)
    }

    /// The source refuses to list this folder, or hides it now. The others go on.
    pub(super) async fn leave_out(&self, folder: i64, code: &ErrorCode) -> R<()> {
        let hold = self.hold;
        tracing::warn!(folder, %code, "a folder is left out");
        let mut tx = hold.fenced().await?;
        let refused = ledger::folder_refused(&mut tx, folder, hold.run_no(), code);
        hold.db(refused).await?;
        hold.count(&mut tx).await?;
        hold.db(tx.commit()).await
    }

    /// The destination path of each folder, in the order of `folders`. `Err`: nothing may be written.
    async fn plan(&self, folders: &[Folder]) -> R<Vec<(FolderPath, FolderPath)>> {
        let refused = || failure(ErrorClass::Fatal, "engine:folder-plan-failed");
        // `folders` has one row for each path: the mail of the second one would vanish without a sign.
        let paths: HashSet<_> = folders.iter().map(|folder| &folder.path).collect();
        if paths.len() < folders.len() {
            return Err(refused());
        }
        let rows = sqlx::query_file!("src/sql/fixes_of.sql", self.hold.mailbox);
        let rows = self.hold.db(rows.fetch_all(self.hold.pool())).await?;
        let fixes = rows.into_iter().map(|row| {
            Ok(FolderFix {
                source: decode(row.source_path)?,
                action: word(row.action)?,
                new_name: row.new_name,
            })
        });
        let fixes: Vec<_> = fixes.collect::<sqlx::Result<_>>().map_err(database)?;
        resolve_destinations(self.settings.to, folders, &fixes).map_err(|_| refused())
    }

    /// Lists one folder from its beginning and gives each message its row.
    async fn list_folder(&self, id: i64, folder: &Folder) -> R<()> {
        let (hold, run) = (self.hold, self.hold.run_no());
        let mut numbers = Numbers::default();
        // A folder that cannot hold mail counts as empty.
        if folder.selectable {
            lock(&self.names).insert(id, Names::new());
            self.list_messages(id, folder, &mut numbers).await?;
        }
        loop {
            let mut tx = hold.fenced().await?;
            let more = ledger::seed_rest(&mut tx, hold.mailbox, id, run, &mut numbers);
            if hold.db(more).await? {
                hold.db(tx.commit()).await?;
                continue;
            }
            hold.db(ledger::close_gone(&mut tx, id, run)).await?;
            hold.db(ledger::folder_listed(&mut tx, id, run)).await?;
            hold.count(&mut tx).await?;
            return hold.db(tx.commit()).await;
        }
    }

    async fn list_messages(&self, id: i64, folder: &Folder, numbers: &mut Numbers) -> R<()> {
        let window = self.settings.window;
        let query = ListQuery {
            window,
            attachments: self.settings.mode == Mode::Reconcile,
        };
        let mut items = self.from.list_messages(folder, query);
        let (mut chunk, mut unreadable, mut left_out) = (Vec::new(), Vec::new(), 0_u64);
        let mut is_empty = true;
        while let Some(item) = items.next().await {
            match item {
                Ok(ListItem::Message(meta)) if wanted(&meta, window) => {
                    self.keep_names(id, &meta);
                    chunk.push(NewRow {
                        identity: meta.identity,
                        at: meta.at,
                        message_id: meta.message_id,
                        size: meta.size,
                        date: meta.received_at,
                        subject: meta.subject.filter(|_| self.settings.store_subjects),
                    });
                }
                Ok(ListItem::Message(_)) => left_out += 1,
                Ok(ListItem::Unreadable { at, error }) => unreadable.push((at, error.code)),
                // The folder vanished: whatever it held is gone.
                Err(error) if error.class == ErrorClass::Gone => {
                    if !is_empty {
                        // A connector that says so about one message would lose the rest without a sign.
                        tracing::warn!(folder = id, code = %error.code, "a folder vanished while it was listed");
                    }
                    break;
                }
                Err(error) => return Err(error),
            }
            is_empty = false;
            if chunk.len() + unreadable.len() >= CHUNK {
                let (chunk, unreadable) =
                    (std::mem::take(&mut chunk), std::mem::take(&mut unreadable));
                self.seed(id, numbers, chunk, unreadable).await?;
            }
        }
        drop(items);
        self.seed(id, numbers, chunk, unreadable).await?;
        if left_out > 0 {
            tracing::info!(
                folder = id,
                items = left_out,
                "left out: no mail, or outside the dates"
            );
        }
        Ok(())
    }

    /// Keeps the attachments of a listed message. Without their sizes: a listing gives those of the encoded files.
    pub(super) fn keep_names(&self, folder: i64, meta: &MessageMeta) {
        if self.settings.mode != Mode::Reconcile {
            return;
        }
        let mut files = meta.attachments.clone();
        if let Attachments::Known(files) = &mut files {
            for file in files {
                file.size = None;
            }
        }
        let mut names = lock(&self.names);
        let names = names.entry(folder).or_default();
        names.insert(meta.at.clone(), files);
    }

    async fn seed(
        &self,
        id: i64,
        numbers: &mut Numbers,
        mut chunk: Vec<NewRow>,
        mut unreadable: Vec<(SourceRef, ErrorCode)>,
    ) -> R<()> {
        let (hold, run) = (self.hold, self.hold.run_no());
        let mut tx = hold.fenced().await?;
        if self.from.caps().ids_survive_moves {
            let moved =
                ledger::moved_here(&mut tx, hold.mailbox, id, run, &mut chunk, &mut unreadable);
            hold.db(moved).await?;
        }
        let seeded = ledger::seed_chunk(&mut tx, hold.mailbox, id, run, numbers, chunk);
        hold.db(seeded).await?;
        for (at, code) in &unreadable {
            numbers.unreadable(at);
            hold.db(ledger::seed_failed(
                &mut tx,
                hold.mailbox,
                id,
                run,
                at,
                code,
            ))
            .await?;
        }
        hold.db(tx.commit()).await
    }
}

/// Steps 3 and 4: mail that is already there, and the copy.
impl Unit<'_> {
    pub(super) async fn folders(&self) -> R<Vec<FolderRow>> {
        let hold = self.hold;
        let folders =
            async { ledger::folders(&mut *hold.pool().acquire().await?, hold.mailbox).await };
        hold.db(folders).await
    }

    async fn copy(&self, dests: &mut HashMap<i64, Folder>) -> R<()> {
        let hold = self.hold;
        lock(&hold.progress).rate = Rate::new(Instant::now());
        let folders = self.folders().await?;
        let merged = merged(&folders, self.to.stores_key());
        if self.settings.mode == Mode::Reconcile {
            note_copies(self, &folders, &merged, dests).await?;
            for row in &folders {
                reconcile_folder(self, row, &merged[&row.id], dests).await?;
            }
            return Ok(());
        }
        for row in folders {
            self.copy_folder(row, &merged, dests).await?;
        }
        Ok(())
    }

    async fn open_rows(&self, folder: i64, after: i64) -> R<Vec<OpenRow>> {
        let hold = self.hold;
        let rows = async {
            let mut conn = hold.pool().acquire().await?;
            ledger::open_rows(&mut conn, hold.mailbox, folder, after).await
        };
        hold.db(rows).await
    }

    /// Makes the destination folder when it is not there.
    pub(super) async fn route(
        &self,
        folder: &FolderRow,
        dests: &mut HashMap<i64, Folder>,
    ) -> R<Route> {
        let hold = self.hold;
        lock(&hold.progress).folder = Some(folder.source.clone());
        let dest = match dests.entry(folder.id) {
            Entry::Occupied(known) => known.get().clone(),
            // An earlier claim listed the folder.
            Entry::Vacant(place) => {
                let dest = self.make_folder(folder).await?;
                place.insert(dest).clone()
            }
        };
        Ok(Route {
            source: Folder {
                path: folder.source.clone(),
                native: folder.native.clone(),
                role: folder.role,
                selectable: true,
                hidden: false,
                count: None,
            },
            dest,
            seen: Seen::default(),
        })
    }

    async fn copy_folder(
        &self,
        folder: FolderRow,
        merged: &HashMap<i64, Merged>,
        dests: &mut HashMap<i64, Folder>,
    ) -> R<()> {
        let (hold, id) = (self.hold, folder.id);
        let mut rows = self.open_rows(id, 0).await?;
        if rows.is_empty() {
            return Ok(());
        }
        if !self.to.stores_key() {
            return copy_by_message_id(self, &folder, &merged[&id], dests).await;
        }
        let route = self.route(&folder, dests).await?;
        // Another job may have copied into it since the last claim.
        let here = if route.dest.count == Some(0) {
            Entries::default()
        } else {
            or_gone(hold.call(|| entries(&*self.to, &route.dest, false)).await)?
        };
        while let Some(last) = rows.last().map(|row| row.id) {
            self.copy_page(id, &route, &here, rows).await?;
            rows = self.open_rows(id, last).await?;
        }
        Ok(())
    }

    async fn copy_page(&self, id: i64, route: &Route, here: &Entries, rows: Vec<OpenRow>) -> R<()> {
        let hold = self.hold;
        let (mut found, mut missing) = (Vec::new(), Vec::new());
        for row in rows {
            let there = match here.keys.get(&row.key) {
                Some(there) => Some(there.clone()),
                None => find_moved(self, row.key, None).await?.map(|(_, id)| id),
            };
            if let Some(there) = there {
                found.push((row.id, there));
            } else {
                missing.push((row.identity.clone(), row));
            }
        }
        if !found.is_empty() {
            let mut tx = hold.fenced().await?;
            hold.db(ledger::adopt(&mut tx, id, hold.run_no(), &found))
                .await?;
            hold.count(&mut tx).await?;
            hold.db(tx.commit()).await?;
            hold.made_progress().await?;
        }
        let copy = |row| async move { copy_row(self, route, &row).await };
        self.in_groups(missing, copy).await
    }

    /// Several messages at once. Rows with one identity key are never written at the same time: after a lost
    /// answer the destination looks for a draft by Message-ID, and could take the one of the other row.
    pub(super) async fn in_groups<T, F>(
        &self,
        rows: Vec<(IdentityKey, T)>,
        act: impl Fn(T) -> F,
    ) -> R<()>
    where
        F: Future<Output = R<()>>,
    {
        let hold = self.hold;
        let mut groups: Vec<Vec<T>> = Vec::new();
        let mut group_of = HashMap::new();
        for (identity, row) in rows {
            let group = *group_of.entry(identity).or_insert(groups.len());
            match groups.get_mut(group) {
                Some(group) => group.push(row),
                None => groups.push(vec![row]),
            }
        }
        let act = &act;
        let copies = hold.engine.settings.copies_per_mailbox;
        stream::iter(groups)
            .for_each_concurrent(copies, |group| async move {
                for row in group {
                    let done = match hold.check().await {
                        Ok(()) => act(row).await,
                        stopped => stopped,
                    };
                    if let Err(error) = done {
                        // Only the first one counts. The other messages in progress end by themselves:
                        // to drop them would leave half a message at the destination.
                        _ = hold.halted.set(error);
                        return;
                    }
                }
            })
            .await;
        hold.halted.get().map_or(Ok(()), |error| Err(error.clone()))
    }

    /// `entries` of every destination folder that may hold a message of ours.
    async fn all_entries(&self) -> R<Moved> {
        let mut all = Moved::default();
        if self.settings.mode != Mode::Reconcile {
            self.add_entries(&*self.to, false, &mut all).await?;
            return Ok(all);
        }
        // A message that the user moves during the first look, into a folder that is read already or is new,
        // is in none of them. Opened again, because a connector keeps the folders that it has read.
        let hold = self.hold;
        for _ in 0..2 {
            let to = hold.destination(&self.dest).await?;
            self.add_entries(&*to, true, &mut all).await?;
        }
        Ok(all)
    }

    async fn add_entries(&self, to: &dyn MailDestination, others: bool, all: &mut Moved) -> R<()> {
        let hold = self.hold;
        for folder in hold.call(|| to.list_folders()).await? {
            if may_hold_moved(&folder) {
                let found = hold.call(|| entries(to, &folder, others));
                let found = or_gone(found.await)?;
                let at = all.folders.len();
                all.folders.push(folder);
                let keys = found.keys.into_iter();
                all.keys.extend(keys.map(|(key, id)| (key, (at, id))));
                all.others
                    .extend(found.others.into_iter().map(|id| (id, at)));
            }
        }
        Ok(())
    }
}

/// The folder vanished, and with it what was listed so far.
pub(super) fn or_gone<T: Default>(found: R<T>) -> R<T> {
    match found {
        Err(error) if error.class == ErrorClass::Gone => Ok(T::default()),
        found => found,
    }
}

/// Reads a whole destination folder. `others`: also the ids of the entries without a key.
pub(super) async fn entries(to: &dyn MailDestination, folder: &Folder, others: bool) -> R<Entries> {
    let mut found = Entries::default();
    let mut entries = to.list_ids(folder);
    while let Some(entry) = entries.next().await {
        let entry = entry?;
        match entry.key {
            Some(key) => _ = found.keys.insert(key, entry.id),
            None if others => _ = found.others.insert(entry.id),
            None => {}
        }
    }
    Ok(found)
}

/// Whether to look here for a message that the user moved. A draft may be half a message.
pub(super) fn may_hold_moved(folder: &Folder) -> bool {
    folder.selectable && folder.count != Some(0) && folder.role != FolderRole::Drafts
}

/// Where the destination has this migration key or this id, when the own folder of the row does not have it: the user moved the message.
/// The first call reads `list_ids` of every destination folder that holds mail, `Drafts` left out, in mode `Reconcile` twice. Later calls of the same claim use what it found.
/// `held`: the copy of another tool that the row had. The copy step passes `None`, because the id of an open row may be a draft.
pub(super) async fn find_moved(
    unit: &Unit<'_>,
    key: MigrationKey,
    held: Option<&DestId>,
) -> Result<Option<(Folder, DestId)>, MailError> {
    let all = unit.moved.get_or_try_init(|| unit.all_entries()).await?;
    let by_key = all.keys.get(&key).map(|(at, id)| (*at, id));
    let by_id = || held.and_then(|id| Some((*all.others.get(id)?, id)));
    let found = by_key.or_else(by_id);
    Ok(found.map(|(at, id)| (all.folders[at].clone(), id.clone())))
}

/// Copies one message and stores what happened to it. `Err`: the whole claim ends, and the row stays open.
///
/// At a destination that stores no key, a row is Failed although its copy is there when all answers after its write were lost. Another
/// message with the same Message-ID does not take that copy: it takes only what came after its own first try, and when that was in an
/// earlier claim, nothing as long as the first one is not done.
pub(super) async fn copy_row(unit: &Unit<'_>, route: &Route, row: &OpenRow) -> R<()> {
    let (hold, to) = (unit.hold, unit.settings.to);
    let limits = destination_limits(to);
    let too_large = Some(IssueType::MessageTooLarge);
    if row.size.and_then(|size| limits.size_issue(size)) == too_large {
        let code = ErrorCode::new(&format!("{}:too-large", lowercase(to)));
        return hold.finish_row(row.id, Outcome::Failed(&code)).await;
    }
    let (mut memory, mut opened) = (None, None);
    let (mut failures, mut is_new) = (Failures::default(), None);
    loop {
        if memory.is_none() {
            memory = Some(hold.memory(row.size).await?);
        }
        let error = match try_row(unit, route, row, &mut opened, &mut is_new).await {
            Ok(Some((id, note))) => {
                let outcome = Outcome::Migrated(&id, note.as_ref());
                return hold.finish_row(row.id, outcome).await;
            }
            Ok(None) => return Ok(()),
            Err(error) => error,
        };
        if opened.is_none() {
            // Nothing is in memory, so the other messages may have it during the wait.
            memory = None;
        }
        let Err(error) = hold.again(error, &mut failures).await else {
            continue;
        };
        return match error.class {
            // Only `open` knows that a message vanished.
            ErrorClass::Gone if opened.is_none() => {
                let gone = ErrorCode::new("engine:source-gone");
                hold.finish_row(row.id, Outcome::Skipped(&gone)).await
            }
            ErrorClass::Gone | ErrorClass::Rejected | ErrorClass::Transient { .. } => {
                hold.finish_row(row.id, Outcome::Failed(&error.code)).await
            }
            _ => Err(error),
        };
    }
}

/// One try. `None`: the row was done before. `opened` keeps the message for the next try, and `is_new` that no earlier claim sent it.
async fn try_row(
    unit: &Unit<'_>,
    route: &Route,
    row: &OpenRow,
    opened: &mut Option<Opened>,
    is_new: &mut Option<bool>,
) -> R<Option<(DestId, Option<ErrorCode>)>> {
    let hold = unit.hold;
    let message = if let Some(message) = opened {
        message
    } else {
        let open = async { unit.from.open(&route.source, &row.at).await };
        opened.insert(caught(row.id, open).await?)
    };
    // Its own transaction, before every write: from here on a crash means "look first".
    let mut tx = hold.fenced().await?;
    let attempt = hold.db(ledger::begin_write(&mut tx, row.id)).await?;
    let mut taken = HashSet::new();
    if attempt.is_some() && !unit.to.stores_key() {
        // The copies that were there before, and those that this claim has written since.
        let Seen { entries, held } = &route.seen;
        taken.extend(entries.get(&row.identity).into_iter().flatten().cloned());
        let ids = hold.db(ledger::taken_ids(&mut tx, row.id)).await?;
        taken.extend(ids.into_iter().filter(|id| !held.contains(id)));
    }
    let taken: Vec<_> = taken.into_iter().collect();
    hold.db(tx.commit()).await?;
    let Some(attempt) = attempt else {
        return Ok(None);
    };
    let is_new = *is_new.get_or_insert(matches!(attempt, Attempt::First));
    if matches!(attempt, Attempt::Repeat { draft: None }) && row.message_id.is_none() {
        crate::metrics::possible_duplicate();
    }
    let journal = Journal {
        hold,
        row: row.id,
        note: Mutex::default(),
    };
    let write = async {
        let meta = MessageMeta {
            at: row.at.clone(),
            identity: row.identity.clone(),
            message_id: row.message_id.clone(),
            received_at: row.date,
            subject: row.subject.clone(),
            flags: message.flags,
            labels: message.labels.clone(),
            size: row.size,
            attachments: Attachments::Unknown,
            kind: ItemKind::Mail,
        };
        let request = WriteRequest {
            meta: &meta,
            raw: message.raw.clone(),
            key: row.key,
            attempt,
            taken: &taken,
        };
        let done = unit.to.write(&route.dest, request, &journal).await;
        let is_refused = |error: &MailError| error.class == ErrorClass::Rejected;
        if done.as_ref().is_err_and(is_refused) && !unit.to.stores_key() {
            // Then no other message with this Message-ID has to leave a copy to this one.
            let mut tx = hold.fenced().await?;
            hold.db(ledger::write_refused(&mut tx, row.id)).await?;
            hold.db(tx.commit()).await?;
        }
        done
    };
    let written = caught(row.id, write).await?;
    if matches!(written, Written::AlreadyThere(_)) && !is_new && !unit.to.stores_key() {
        // The first try was in an earlier claim. Since then the copy of the other message can have come too.
        let mut conn = hold.db(hold.pool().acquire()).await?;
        if hold.db(ledger::has_open_twin(&mut conn, row.id)).await? {
            return Err(failure(ErrorClass::Rejected, "engine:same-message-id"));
        }
    }
    match written {
        Written::Created(id) | Written::AlreadyThere(id) => Ok(Some((id, journal.noted()))),
    }
}

/// One hostile message must not stop its mailbox in every claim. The text of the panic may hold mail,
/// so nobody logs it.
pub(super) async fn caught<T>(row: i64, work: impl Future<Output = R<T>>) -> R<T> {
    AssertUnwindSafe(work)
        .catch_unwind()
        .await
        .unwrap_or_else(|_| {
            let error = failure(ErrorClass::Rejected, "engine:message-crashed");
            tracing::error!(row, code = %error.code, "a message crashed");
            Err(error)
        })
}

struct Journal<'a> {
    hold: &'a Hold,
    row: i64,
    note: Mutex<Option<ErrorCode>>,
}

impl Journal<'_> {
    fn noted(&self) -> Option<ErrorCode> {
        lock(&self.note).clone()
    }
}

#[async_trait]
impl WriteJournal for Journal<'_> {
    async fn draft_created(&self, id: &DestId) -> Result<(), MailError> {
        let mut tx = self.hold.fenced().await?;
        self.hold
            .db(ledger::note_draft(
                &mut tx,
                self.row,
                id,
                self.noted().as_ref(),
            ))
            .await?;
        self.hold.db(tx.commit()).await
    }

    fn note(&self, code: ErrorCode) {
        *lock(&self.note) = Some(code);
    }
}
