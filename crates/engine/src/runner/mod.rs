//! Claims work and does it. Every way out of a mailbox ends in a stored state or in an expired lease.

mod email;
mod lease;
mod mailbox;
mod preflight;
mod reconcile;
mod verify;

use std::{
    collections::{HashMap, VecDeque},
    future::pending,
    io::ErrorKind,
    sync::{Arc, Mutex},
    time::Duration,
};

use emaigrator_connectors::{ConnectorFactory, Credential, Endpoint};
use emaigrator_core::{
    Access, Account, Action, EngineSettings, ErrorClass, ErrorCode, JobStatus, MailError, Probe,
    RetentionSettings, Side, allowed_from,
};
use sqlx::postgres::PgListener;
use tokio::{
    sync::Semaphore,
    task::{AbortHandle, JoinError, JoinSet},
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub use lease::{LeaseGuard, Timing, elapsed};

use crate::{
    Mailer, SecretError, Store, StoreError, control,
    draft::stored,
    queue::{self, Kind, Leased},
    retention,
    secrets::{KEY_SERVICE, credential_for},
};

type R<T> = Result<T, StoreError>;

/// Places that only take scans and mail, so they never wait behind long mailboxes.
const SMALL_PLACES: usize = 2;
/// After `Timing::shutdown`: for the last transactions of the mailboxes.
const LAST_WORDS: Duration = Duration::from_secs(4);
/// After `LAST_WORDS`: for the status that `run_job` answers with.
const LAST_LOOK: Duration = Duration::from_secs(1);
/// A server that asks for more waits no longer than this.
const LONGEST_WAIT: Duration = Duration::from_hours(24);
/// And no longer than this where the server names no time.
const LONGEST_GUESS: Duration = Duration::from_hours(1);
/// So many leases without a round that worked end the engine: silent connections can keep every place in
/// the pool, and only a new process gets them back.
const LEASES_WITHOUT_QUEUE: u32 = 10;
const MINUTE: Duration = Duration::from_secs(60);

pub struct Engine {
    store: Store,
    connectors: Arc<dyn ConnectorFactory>,
    mailer: Option<Arc<dyn Mailer>>,
    settings: EngineSettings,
    retention: RetentionSettings,
    public_url: String,
    timing: Timing,
    /// `<host name>:<process id>`, for people only.
    owner: String,
    /// `memory_budget_mb` in KiB, for every mailbox together.
    memory: Semaphore,
    memory_kib: u32,
    /// By job and new account, with the run.
    sign_ins: Mutex<HashMap<(Uuid, String), (i32, SignIn)>>,
}

impl Engine {
    pub fn new(
        store: Store,
        connectors: Arc<dyn ConnectorFactory>,
        mailer: Option<Arc<dyn Mailer>>,
        settings: EngineSettings,
        retention: RetentionSettings,
        public_url: String,
    ) -> Arc<Self> {
        let timing = Timing::default();
        Self::with_timing(
            store, connectors, mailer, settings, retention, public_url, timing,
        )
    }

    #[doc(hidden)]
    pub fn with_timing(
        store: Store,
        connectors: Arc<dyn ConnectorFactory>,
        mailer: Option<Arc<dyn Mailer>>,
        settings: EngineSettings,
        retention: RetentionSettings,
        public_url: String,
        timing: Timing,
    ) -> Arc<Self> {
        let host = whoami::hostname().unwrap_or_default();
        let memory_kib = settings.memory_budget_mb.saturating_mul(1024);
        let memory_kib = u32::try_from(memory_kib).unwrap_or(u32::MAX);
        Arc::new(Self {
            store,
            connectors,
            mailer,
            settings,
            retention,
            public_url,
            timing,
            owner: format!("{host}:{}", std::process::id()),
            memory: Semaphore::new(memory_kib as usize),
            memory_kib,
            sign_ins: Mutex::default(),
        })
    }

    /// Claims work until `stop`. Then finishes the message in progress, releases every lease and returns within 25 s.
    /// `Err`: no round has worked for ten leases. The process must start again.
    pub async fn run(self: Arc<Self>, stop: CancellationToken) -> R<()> {
        if self.mailer.is_none() {
            tracing::info!("without an [smtp] section no mail is sent when a run ends");
        }
        // Both loops in a box, because every caller would else hold a copy of their size.
        let mut work = Box::pin(self.in_time(&stop, self.work(None, &stop)));
        // Only here: a command for one job deletes no old record (OPS-NEW-15).
        let old = Box::pin(retention::keep(
            &self.store,
            self.retention,
            (retention::HOUR, retention::SOON),
            &stop,
        ));
        // The sweeps end with `stop`, and never keep a claim loop that has ended from returning.
        let ended = tokio::select! {
            ended = &mut work => ended,
            () = old => work.await,
        };
        ended.map_or(Ok(()), |ended| ended.map(drop))
    }

    /// The command line: works only on this job. Returns when the job is not in `PreFlight` or `Running` any more and none of its
    /// items is leased, or when `stop` fires. `Err` as in `run`.
    pub async fn run_job(self: Arc<Self>, job: Uuid, stop: CancellationToken) -> R<JobStatus> {
        let work = async {
            // The command line has no loop, and the 30 days of a job left alone are a promise.
            if let Err(error) = self.in_lease(retention::old_secrets(&self.store)).await {
                let code = sql_state(&error);
                tracing::warn!(code, "old secrets stay for now: {error}");
            }
            let status = self.in_lease(self.status(job)).await?;
            if !is_active(status) {
                return Err(StoreError::InvalidState(status));
            }
            match self.work(Some(job), &stop).await? {
                Some(status) => Ok(status),
                None => self.status(job).await,
            }
        };
        match self.in_time(&stop, work).await {
            Some(ended) => ended,
            None => within(LAST_LOOK, self.status(job)).await,
        }
    }

    async fn status(&self, job: Uuid) -> R<JobStatus> {
        Ok(self.store.job(Access::System, job).await?.status)
    }

    /// `None`: the work has not ended in time after `stop`, and is dropped. Its leases run out.
    async fn in_time<T>(
        &self,
        stop: &CancellationToken,
        work: impl Future<Output = T>,
    ) -> Option<T> {
        let late = async {
            stop.cancelled().await;
            sleep(self.timing.shutdown + LAST_WORDS).await;
        };
        tokio::select! {
            biased;
            done = work => Some(done),
            () = late => None,
        }
    }

    /// A query on a connection that went silent never ends by itself. A lease that such a query took or
    /// held runs out, as after a crash.
    fn in_lease<T>(&self, query: impl Future<Output = R<T>>) -> impl Future<Output = R<T>> {
        // In a box, because every caller would else hold a copy of its size.
        within(self.timing.lease, Box::pin(query))
    }

    /// The loop. `Some`: the job `only` has ended. `Err`: work in progress is dropped, as after a crash.
    async fn work(
        self: &Arc<Self>,
        only: Option<Uuid>,
        stop: &CancellationToken,
    ) -> R<Option<JobStatus>> {
        let (mut mailboxes, mut small, mut mail) = (JoinSet::new(), JoinSet::new(), None);
        let mut bell = None;
        // Since when each round fails. Not the time of the last good one: a process that stood still, as after
        // Ctrl+Z, would end although its database is fine.
        let mut failing: Option<Instant> = None;
        crate::metrics::register();
        while !stop.is_cancelled() {
            if bell.is_none() {
                bell = self.in_lease(self.bell()).await.ok();
            }
            let round = self.round(only, &mut mailboxes, &mut small, &mut mail, stop);
            match self.in_lease(round).await {
                Ok(None) => failing = None,
                Err(StoreError::NotFound) if only.is_some() => return Err(StoreError::NotFound),
                Err(error) => {
                    if failing.is_none() {
                        tracing::error!(
                            code = sql_state(&error),
                            "the queue is out of reach: {error}"
                        );
                    }
                    let away = failing.get_or_insert_with(Instant::now).elapsed();
                    if away >= self.timing.lease * LEASES_WITHOUT_QUEUE {
                        let (code, seconds) = (sql_state(&error), away.as_secs());
                        tracing::error!(
                            code,
                            seconds,
                            "the engine ends, the queue was out of reach for too long: {error}"
                        );
                        return Err(error);
                    }
                }
                ended => return ended,
            }
            let rings = async {
                match &mut bell {
                    // Not while the database is away: each error would start a round at once.
                    Some(bell) if failing.is_none() => bell.recv().await.is_ok(),
                    _ => pending().await,
                }
            };
            let heard = tokio::select! {
                () = stop.cancelled() => true,
                Some(ended) = mailboxes.join_next() => { note(ended); true }
                Some(ended) = small.join_next() => { note(ended); true }
                heard = rings => heard,
                () = sleep(self.timing.poll) => true,
            };
            if !heard {
                bell = None;
            }
        }
        while let Some(ended) = mailboxes.join_next().await {
            note(ended);
        }
        while let Some(ended) = small.join_next().await {
            note(ended);
        }
        Ok(None)
    }

    async fn bell(&self) -> R<PgListener> {
        let mut bell = PgListener::connect_with(self.store.pool()).await?;
        // Not `listen`: the check that every setting has a reader would take it for the setting `listen`.
        bell.listen_all(["em_work"]).await?;
        Ok(bell)
    }

    /// Closes what dead workers left, then claims until every place is taken. `stop` does not drop a claim
    /// that was sent: the item could be leased to nobody. It is given back at once. Only `in_lease` drops
    /// one, when no answer comes. If it took an item, that lease runs out and the next round claims it.
    async fn round(
        self: &Arc<Self>,
        only: Option<Uuid>,
        mailboxes: &mut JoinSet<()>,
        small: &mut JoinSet<()>,
        mail: &mut Option<AbortHandle>,
        stop: &CancellationToken,
    ) -> R<Option<JobStatus>> {
        let (pool, lease) = (self.store.pool(), self.timing.lease);
        for places in [&mut *mailboxes, &mut *small] {
            while let Some(ended) = places.try_join_next() {
                note(ended);
            }
        }
        queue::bury(pool).await?;
        control::fail_dead(&self.store).await?;
        while only.is_none() && small.len() < SMALL_PLACES && !stop.is_cancelled() {
            // One mail at a time, or a silent mail server would hold up the scans.
            let free = mail.as_ref().is_none_or(AbortHandle::is_finished);
            let Some(leased) = queue::claim_small(pool, &self.owner, lease, free).await? else {
                break;
            };
            let is_mail = leased.kind == Kind::Email;
            let item = small.spawn(self.clone().item(leased, stop.clone()));
            if is_mail {
                *mail = Some(item);
            }
        }
        while mailboxes.len() < self.settings.max_mailboxes && !stop.is_cancelled() {
            if let Some(job) = only {
                queue::free_lane(pool, job).await?;
            }
            let Some(leased) = queue::claim(pool, &self.owner, lease, only).await? else {
                break;
            };
            mailboxes.spawn(self.clone().item(leased, stop.clone()));
        }
        let Some(job) = only else { return Ok(None) };
        let status = self.status(job).await?;
        let leased = sqlx::query_file_scalar!("src/sql/is_leased.sql", job)
            .fetch_one(pool)
            .await?;
        Ok((!is_active(status) && leased == Some(false)).then_some(status))
    }

    async fn item(self: Arc<Self>, leased: Leased, stop: CancellationToken) {
        let done = match leased.kind {
            Kind::Mailbox => return mailbox::run(self, leased, stop).await,
            _ if stop.is_cancelled() => self.in_lease(self.give_back(&leased)).await,
            Kind::Preflight => self.preflight(&leased, &stop).await,
            Kind::Email => self.in_lease(self.email(&leased, &stop)).await,
        };
        if let Err(error) = done {
            let code = sql_state(&error);
            tracing::error!(job = %leased.job, code, "the lease of an item runs out: {error}");
        }
    }

    async fn give_back(&self, leased: &Leased) -> R<()> {
        let mut conn = self.store.pool().acquire().await?;
        queue::release(&mut conn, leased).await?;
        Ok(())
    }

    /// Opens the stored connection and tests it. Saves the result. `InvalidState` before any sign-in when the job takes no edit.
    pub async fn test_connection(
        &self,
        access: Access,
        job: Uuid,
        side: Side,
    ) -> R<Result<Probe, ErrorCode>> {
        let store = &self.store;
        let found = store.job(access, job).await?;
        if !allowed_from(Action::Edit).contains(&found.status) {
            return Err(StoreError::InvalidState(found.status));
        }
        let read = async || {
            let mut conn = store.pool().acquire().await?;
            let found = stored(&mut conn, job, side).await?;
            found.ok_or(StoreError::NotReady("CONNECTION_NOT_TESTED"))
        };
        let mut connection = read().await?;
        loop {
            let (spec, auth) = &connection;
            let (own, account) = if let Some(account) = spec.default_account() {
                (None, account.clone())
            } else {
                let mut all = store.mailboxes(access, job).await?.into_iter();
                let first = all.next().ok_or(StoreError::NotReady("NO_MAILBOXES"))?;
                let account: Account = match side {
                    Side::From => first.source,
                    Side::To => first.dest,
                };
                (Some(first.id), account)
            };
            let mailbox = own.map(|id| (id, &account));
            let found =
                credential_for(store, found.tenant, job, side, (spec, *auth), mailbox).await;
            let (id, secret) = match found {
                Err(StoreError::Secret(SecretError::Broken)) => {
                    // Saved anew in the meantime? Then this is not about the secret.
                    let now = read().await?;
                    if now == connection {
                        return Ok(Err(ErrorCode::new("engine:secret-unreadable")));
                    }
                    connection = now;
                    continue;
                }
                Err(StoreError::Secret(error)) => {
                    tracing::warn!("a connection is not tested: {error}");
                    return Ok(Err(ErrorCode::new(KEY_SERVICE)));
                }
                found => found?,
            };
            let at = Endpoint {
                spec: spec.clone(),
                credential: Credential {
                    auth: *auth,
                    secret,
                },
                mailbox: account,
            };
            let probe = self.connectors.probe(side, &at).await;
            let probe = probe.map_err(|error| error.code);
            let result = probe.as_ref().map(|_| ()).map_err(Clone::clone);
            // `false`: changed while it was tested. The user sees the answer, and the job counts as untested.
            store
                .save_test(access, job, side, (spec, id), result)
                .await?;
            return Ok(probe);
        }
    }
}

pub(crate) async fn within<T>(limit: Duration, query: impl Future<Output = R<T>>) -> R<T> {
    let late = |_| Err(sqlx::Error::Io(ErrorKind::TimedOut.into()).into());
    timeout(limit, query).await.unwrap_or_else(late)
}

/// What became of one request so far.
#[derive(Default)]
pub(super) struct Failures {
    transient: usize,
    /// How often it was `Throttled` and the server named no time.
    unnamed: u32,
}

/// How long to wait before the same request is sent again. A limit can hold for a whole day, and each try sends the whole message.
/// So the wait doubles as long as the server names no time.
/// `Err`: not worth another try. The fourth `Transient` comes back as it is: a message fails with it.
pub(super) fn retry_wait(
    timing: &Timing,
    error: MailError,
    failures: &mut Failures,
) -> Result<Duration, MailError> {
    match error.class {
        ErrorClass::Throttled { retry_after } => {
            crate::metrics::throttled();
            if let Some(named) = retry_after.filter(|wait| !wait.is_zero()) {
                return Ok(named.min(LONGEST_WAIT));
            }
            let times = 2_u32.saturating_pow(failures.unnamed);
            failures.unnamed += 1;
            let wait = timing.throttle.saturating_mul(times).min(LONGEST_GUESS);
            if wait > Duration::from_secs(60) {
                let (code, seconds) = (&error.code, wait.as_secs());
                tracing::warn!(%code, seconds, "a server slows us down and names no time, so the waits get longer");
            }
            Ok(wait)
        }
        ErrorClass::Transient { retry_after } => {
            let wait = *timing.message_waits.get(failures.transient).ok_or(error)?;
            failures.transient += 1;
            Ok(retry_after.unwrap_or_default().clamp(wait, LONGEST_WAIT))
        }
        _ => Err(error),
    }
}

/// What a new account has said about its password. All pairs of an IMAP destination go into one account, and some servers lock it
/// after a few wrong passwords: what it has refused is not sent again in this scan or run. The first refusal after it has opened can
/// be about something else, such as too many sessions. It ends one pair and is forgotten, the next one is remembered.
type SignIn = Result<(), MailError>;

/// `None`: a fault that passes says nothing.
fn sign_in<T>(opened: &Result<T, MailError>) -> Option<SignIn> {
    match opened {
        Ok(_) => Some(Ok(())),
        Err(error) if matches!(error.class, ErrorClass::Fatal) => Some(Err(error.clone())),
        Err(_) => None,
    }
}

/// For a request that is about no single message: the fourth `Transient` means that the server is away.
pub(super) fn server_away(error: MailError) -> MailError {
    let class = match error.class {
        ErrorClass::Transient { .. } => ErrorClass::Unavailable,
        class => class,
    };
    MailError { class, ..error }
}

fn is_active(status: JobStatus) -> bool {
    matches!(status, JobStatus::PreFlight | JobStatus::Running)
}

/// Never the text of a panic: it may hold mail.
fn note(ended: Result<(), JoinError>) {
    if ended.is_err_and(|error| error.is_panic()) {
        tracing::error!("a worker crashed, its lease runs out");
    }
}

/// The five characters of PostgreSQL. No other part of a database error may reach a log.
pub fn sql_state(error: &StoreError) -> Option<String> {
    match error {
        StoreError::Database(error) => Some(error.as_database_error()?.code()?.into_owned()),
        _ => None,
    }
}

/// Messages of the last 60 s. Before 60 s have passed: scaled up. First 5 s: 0.
pub struct Rate {
    start: Instant,
    done: VecDeque<Instant>,
}

impl Rate {
    pub fn new(start: Instant) -> Self {
        Self {
            start,
            done: VecDeque::new(),
        }
    }

    pub fn done(&mut self, at: Instant) {
        self.done.push_back(at);
        while self.done.front().is_some_and(|&old| at - old >= MINUTE) {
            self.done.pop_front();
        }
    }

    pub fn per_minute(&self, now: Instant) -> i32 {
        let passed = now - self.start;
        if passed < Duration::from_secs(5) {
            return 0;
        }
        let recent = self.done.iter().filter(|&&at| now - at < MINUTE).count();
        let millis = passed.min(MINUTE).as_millis();
        i32::try_from(recent as u128 * MINUTE.as_millis() / millis).unwrap_or(i32::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_throttle_that_names_no_time_waits_twice_as_long_each_time() {
        let timing = Timing::default();
        let mut failures = Failures::default();
        let mut wait = |class| {
            let code = ErrorCode::new("gmail:429");
            let error = MailError { class, code };
            let wait = retry_wait(&timing, error, &mut failures);
            wait.unwrap().as_secs()
        };
        let throttled = |secs: Option<u64>| ErrorClass::Throttled {
            retry_after: secs.map(Duration::from_secs),
        };
        // What the server says counts as it is.
        for (named, expected) in [
            (None, 10),
            (None, 20),
            (None, 40),
            (Some(7), 7),
            (None, 80),
            (Some(7_200), 7_200),
            (Some(0), 160),
            (None, 320),
            (None, 640),
            (None, 1_280),
            (None, 2_560),
            (None, 3_600),
            (None, 3_600),
        ] {
            assert_eq!(wait(throttled(named)), expected);
        }
        assert_eq!(wait(ErrorClass::Transient { retry_after: None }), 5);
    }
}
