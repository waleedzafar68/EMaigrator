//! A key service that is slow, away or refuses, as Azure Key Vault can be. No lock waits for it, and
//! no mailbox and no password is given up for it.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use common::{
    Db, FAST, Fake, Log, PlainKey, TEST_KEY, account, approved, awaiting, db, engine_on, finished,
    graph, imap, keys, msg, ready, run_to_end, scope, settings, snapshot,
};
use emaigrator_connectors::ConnectionSpec;
use emaigrator_core::{EngineSettings, ErrorCode, JobStatus, Mode, Side};
use emaigrator_engine::{
    KeyWrapper, SecretError, Store, StoreError,
    secrets::{credential_for, seal_new},
};
use secrecy::ExposeSecret;
use sqlx::AssertSqlSafe;
use tokio::{
    sync::Semaphore,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const B: (&str, &str) = ("b@old.example.com", "y@new.example.com");
const INBOX: &[&str] = &["Inbox"];
/// The base64 of 32 bytes `42`.
const OTHER_KEY: &str = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=";

/// The local key behind a network.
struct Service {
    key: Arc<dyn KeyWrapper>,
    /// One permit for each wrap that may go on.
    gate: Semaphore,
    /// For a wrap. Every fifth takes twice as long, so that the answers change their order.
    takes: Duration,
    fault: Mutex<Option<SecretError>>,
    calls: AtomicUsize,
    now: AtomicUsize,
    peak: AtomicUsize,
}

impl Service {
    async fn new(permits: usize, takes: Duration) -> Arc<Self> {
        Arc::new(Self {
            key: keys(TEST_KEY, &[]).await,
            gate: Semaphore::new(permits),
            takes,
            fault: Mutex::new(None),
            calls: AtomicUsize::new(0),
            now: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        })
    }
    async fn failing(fault: SecretError) -> Arc<Self> {
        let service = Self::new(0, Duration::ZERO).await;
        *service.fault.lock().unwrap() = Some(fault);
        service
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    fn call(&self) -> Result<(), SecretError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.fault.lock().unwrap().clone().map_or(Ok(()), Err)
    }
}

#[async_trait]
impl KeyWrapper for Service {
    fn key_id(&self) -> &str {
        self.key.key_id()
    }
    fn is_remote(&self) -> bool {
        true
    }
    async fn wrap(&self, data_key: &[u8; 32]) -> Result<Vec<u8>, SecretError> {
        self.call()?;
        let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        self.gate.acquire().await.unwrap().forget();
        let turns = if self.calls().is_multiple_of(5) { 2 } else { 1 };
        sleep(self.takes * turns).await;
        self.now.fetch_sub(1, Ordering::SeqCst);
        self.key.wrap(data_key).await
    }
    async fn unwrap(&self, id: &str, wrapped: &[u8]) -> Result<Zeroizing<[u8; 32]>, SecretError> {
        self.call()?;
        self.key.unwrap(id, wrapped).await
    }
}

/// The key ids of Azure Key Vault have 32 characters.
struct Vault;

#[async_trait]
impl KeyWrapper for Vault {
    fn key_id(&self) -> &'static str {
        "0123456789abcdef0123456789abcdef"
    }
    async fn wrap(&self, data_key: &[u8; 32]) -> Result<Vec<u8>, SecretError> {
        PlainKey.wrap(data_key).await
    }
    async fn unwrap(&self, id: &str, wrapped: &[u8]) -> Result<Zeroizing<[u8; 32]>, SecretError> {
        PlainKey.unwrap(id, wrapped).await
    }
}

/// A vault that gives back other bytes than those that were wrapped.
struct OtherBytes;

#[async_trait]
impl KeyWrapper for OtherBytes {
    fn key_id(&self) -> &'static str {
        "fedcba9876543210fedcba9876543210"
    }
    fn is_remote(&self) -> bool {
        true
    }
    async fn wrap(&self, data_key: &[u8; 32]) -> Result<Vec<u8>, SecretError> {
        PlainKey.wrap(data_key).await
    }
    async fn unwrap(&self, _: &str, _: &[u8]) -> Result<Zeroizing<[u8; 32]>, SecretError> {
        Ok(Zeroizing::new([7; 32]))
    }
}

/// Another process on the same database, with this key service.
async fn store_with(db: &Db, service: &Arc<Service>) -> Store {
    store_on(db, service.clone()).await
}

async fn store_on(db: &Db, keys: Arc<dyn KeyWrapper>) -> Store {
    Store::connect(&settings(&db.pool), keys).await.unwrap()
}

async fn set(db: &Db, job: Uuid, columns: &str) {
    let sql = format!("update jobs set {columns} where id = $1");
    let sql = sqlx::query(AssertSqlSafe(sql)).bind(job);
    sql.execute(&db.pool).await.unwrap();
}

async fn until_called(service: &Service, calls: usize) {
    let called = async {
        while service.calls() < calls {
            sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(Duration::from_secs(10), called).await.unwrap();
}

const SOON: Duration = Duration::from_secs(5);

#[tokio::test]
async fn a_second_request_on_a_job_never_waits_for_the_key_service() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let service = Service::new(0, Duration::ZERO).await;
    let slow = store_with(&db, &service).await;
    let me = db.me;

    let store = slow.clone();
    let first = tokio::spawn(async move { store.set_connection(me, job, imap(A.0)).await });
    until_called(&service, 1).await;
    let second = timeout(SOON, db.store.set_mode(me, job, Mode::Migrate)).await;
    second.unwrap().unwrap();
    service.gate.add_permits(1);
    first.await.unwrap().unwrap();

    let store = slow.clone();
    let first = tokio::spawn(async move { store.set_scope(me, job, scope(&[A, B])).await });
    until_called(&service, 2).await;
    let second = timeout(SOON, db.store.set_mode(me, job, Mode::Migrate)).await;
    second.unwrap().unwrap();
    service.gate.add_permits(1);
    first.await.unwrap().unwrap();

    set(&db, job, "status = 'Completed', run_no = 1").await;
    let renew = |store: Store| async move {
        let secret = "new".into();
        store.renew_secret(me, job, Side::From, None, secret).await
    };
    let first = tokio::spawn(renew(slow));
    until_called(&service, 3).await;
    let second = timeout(SOON, renew(db.store.clone())).await;
    second.unwrap().unwrap();
    service.gate.add_permits(1);
    first.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_job_that_started_during_the_wait_takes_no_password() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let service = Service::new(0, Duration::ZERO).await;
    let (slow, me) = (store_with(&db, &service).await, db.me);
    let store = slow.clone();
    let connection =
        tokio::spawn(async move { store.set_connection(me, job, imap(A.0)).await.map(drop) });
    let pairs =
        tokio::spawn(async move { slow.set_scope(me, job, scope(&[A, B])).await.map(drop) });
    until_called(&service, 2).await;
    let started = timeout(SOON, db.store.start_preflight(me, job)).await;
    started.unwrap().unwrap();
    let before = snapshot(&db).await;
    service.gate.add_permits(2);
    for late in [connection, pairs] {
        let late = late.await.unwrap();
        assert!(
            matches!(late, Err(StoreError::InvalidState(JobStatus::PreFlight))),
            "{late:?}"
        );
    }
    assert_eq!(snapshot(&db).await, before);

    // A finished job that runs again while its new password is sealed.
    set(&db, job, "status = 'Completed', run_no = 1").await;
    let store = store_with(&db, &service).await;
    let secret = "new".into();
    let renewal = async move { store.renew_secret(me, job, Side::From, None, secret).await };
    let renewal = tokio::spawn(renewal);
    until_called(&service, 3).await;
    set(&db, job, "status = 'Running'").await;
    let before = snapshot(&db).await;
    service.gate.add_permits(1);
    let late = renewal.await.unwrap();
    assert!(
        matches!(late, Err(StoreError::InvalidState(JobStatus::Running))),
        "{late:?}"
    );
    assert_eq!(snapshot(&db).await, before);
}

#[tokio::test]
async fn a_server_that_changed_during_the_wait_gets_no_password_of_the_one_before() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let service = Service::new(0, Duration::ZERO).await;
    let (slow, me) = (store_with(&db, &service).await, db.me);
    let store = slow.clone();
    let late =
        tokio::spawn(async move { store.set_scope(me, job, scope(&[A, B])).await.map(drop) });
    until_called(&service, 1).await;
    let mut other = imap(A.0);
    if let ConnectionSpec::Imap { host, .. } = &mut other.spec {
        *host = "imap.other.example.com".into();
    }
    db.store.set_connection(me, job, other).await.unwrap();
    let before = snapshot(&db).await;
    service.gate.add_permits(2);
    let late = late.await.unwrap();
    assert!(
        matches!(late, Err(StoreError::NotReady("VALIDATION_FAILED"))),
        "{late:?}"
    );
    // The same form once more: nobody asks for a key first.
    let again = slow.set_scope(me, job, scope(&[A, B])).await.map(drop);
    assert!(
        matches!(again, Err(StoreError::NotReady("VALIDATION_FAILED"))),
        "{again:?}"
    );
    assert_eq!(service.calls(), 1);
    assert_eq!(snapshot(&db).await, before);
}

#[tokio::test]
async fn a_refused_request_does_not_ask_the_key_service() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let service = Service::failing(SecretError::Unavailable).await;
    let (away, me) = (store_with(&db, &service).await, db.me);
    set(&db, job, "status = 'Running', run_no = 1").await;
    let connection = away.set_connection(me, job, imap(A.0)).await.map(drop);
    let pairs = away.set_scope(me, job, scope(&[A, B])).await.map(drop);
    let renewal = away.renew_secret(me, job, Side::From, None, "new".into());
    for refused in [connection, pairs, renewal.await] {
        assert!(
            matches!(refused, Err(StoreError::InvalidState(JobStatus::Running))),
            "{refused:?}"
        );
    }
    assert_eq!(service.calls(), 0);

    // The service is asked for a request that would be taken. Then nothing is stored.
    set(&db, job, "status = 'Draft', run_no = 0").await;
    let before = snapshot(&db).await;
    let connection = away.set_connection(me, job, imap(A.0)).await.map(drop);
    let pairs = away.set_scope(me, job, scope(&[A, B])).await.map(drop);
    for failed in [connection, pairs] {
        let Err(StoreError::Secret(SecretError::Unavailable)) = failed else {
            unreachable!("{failed:?}");
        };
    }
    assert_eq!(snapshot(&db).await, before);
}

#[tokio::test]
async fn a_thousand_passwords_are_sealed_a_few_at_once_and_stay_with_their_mailbox() {
    const PAIRS: usize = 1_000;
    let db = db().await;
    let job = ready(&db, &[A]).await;
    let service = Service::new(PAIRS, Duration::from_millis(20)).await;
    let slow = store_with(&db, &service).await;
    let names: Vec<_> = (0..PAIRS)
        .map(|n| {
            (
                format!("u{n}@old.example.com"),
                format!("v{n}@new.example.com"),
            )
        })
        .collect();
    let mut names: Vec<_> = names.iter().map(|(a, b)| (&**a, &**b)).collect();
    // The passwords were typed for the connection of A.
    names[0] = A;
    let since = Instant::now();
    slow.set_scope(db.me, job, scope(&names)).await.unwrap();
    println!("{PAIRS} pairs, 20 ms for a call: {:?}", since.elapsed());
    assert_eq!(service.calls(), PAIRS - 1);
    let peak = service.peak.load(Ordering::SeqCst);
    assert_eq!(peak, 8);

    let source = imap(A.0);
    let connection = (&source.spec, source.auth);
    for mailbox in &db.store.mailboxes(db.me, job).await.unwrap()[1..] {
        let own = Some((mailbox.id, &mailbox.source));
        let secret = credential_for(&db.store, db.tenant, job, Side::From, connection, own).await;
        let expected = format!("pw-{}", mailbox.source.as_str());
        assert_eq!(secret.unwrap().1.expose_secret(), expected);
    }
}

fn faults() -> [SecretError; 2] {
    // The second: a version of the key that was disabled, or a role that was taken away.
    [
        SecretError::Unavailable,
        SecretError::Config("secrets.key_url: refused".into()),
    ]
}

#[tokio::test]
async fn a_test_of_a_connection_says_that_the_key_service_failed() {
    for fault in faults() {
        let (db, fake) = (db().await, Fake::new());
        let job = ready(&db, &[A]).await;
        let before = snapshot(&db).await;
        let store = store_with(&db, &Service::failing(fault.clone()).await).await;
        let engine = engine_on(&store, &fake, EngineSettings::default(), FAST);
        let log = Log::default();
        let guard = log.catch();
        let probe = engine.test_connection(db.me, job, Side::From).await;
        drop(guard);
        let line = format!("WARN emaigrator_engine::runner: a connection is not tested: {fault}");
        assert!(log.text().contains(&line), "{}", log.text());
        let code = ErrorCode::new("engine:key-service");
        assert_eq!(probe.unwrap().unwrap_err(), code);
        // The last test of this connection still counts.
        assert_eq!(snapshot(&db).await, before);
    }
}

#[tokio::test]
async fn a_day_without_the_key_service_ends_with_its_own_code() {
    for fault in faults() {
        let (db, fake) = (db().await, Fake::new());
        fake.put(A.0, INBOX, vec![msg(1)]);
        let job = approved(&db, &[A]).await;
        let attempts = "update work set max_attempts = 2 where job_id = $1";
        let attempts = sqlx::query(attempts).bind(job).execute(&db.pool);
        attempts.await.unwrap();
        let service = Service::failing(fault).await;
        let store = store_with(&db, &service).await;
        let stop = CancellationToken::new();
        let engine = engine_on(&store, &fake, EngineSettings::default(), FAST);
        let run = tokio::spawn(engine.run(stop.clone()));
        assert_eq!(finished(&db, job).await, JobStatus::Failed);
        stop.cancel();
        run.await.unwrap().unwrap();
        assert_eq!(service.calls(), 2);
        let mailbox = db.store.mailboxes(db.me, job).await.unwrap().remove(0);
        assert_eq!(mailbox.source, account(A.0));
        assert_eq!(
            mailbox.error_code,
            Some(ErrorCode::new("engine:key-service"))
        );
    }
}

async fn count(db: &Db, query: &str) -> i64 {
    let count = sqlx::query_scalar(AssertSqlSafe(query.to_owned()));
    count.fetch_one(&db.pool).await.unwrap()
}

/// Works on the job with these keys until the mailbox has waited twice. Returns the log.
async fn waits_twice(db: &Db, fake: &Arc<Fake>, job: Uuid, keys: Arc<dyn KeyWrapper>) -> String {
    let (log, stop) = (Log::default(), CancellationToken::new());
    let guard = log.catch();
    let store = store_on(db, keys).await;
    let engine = engine_on(&store, fake, EngineSettings::default(), FAST);
    let run = tokio::spawn(engine.run(stop.clone()));
    let waited = async {
        while count(
            db,
            "select max(attempt)::bigint from work where kind = 'mailbox'",
        )
        .await
            < 3
        {
            sleep(Duration::from_millis(5)).await;
        }
    };
    let waited = timeout(Duration::from_secs(10), waited).await;
    stop.cancel();
    run.await.unwrap().unwrap();
    drop(guard);
    let status = db.store.job(db.me, job).await.unwrap().status;
    assert!(waited.is_ok(), "the job is {status:?}");
    assert_eq!(status, JobStatus::Running);
    assert_eq!(count(db, "select count(*) from credentials").await, 2);
    log.text()
}

/// The master key or the mode was changed, or its line got lost. Both can be put back, and a password
/// that was deleted cannot. The last case: whatever a vault answers is no proof of damage.
#[tokio::test]
async fn a_start_with_another_key_ends_no_job() {
    let local = || keys(TEST_KEY, &[]);
    // What the mode AzureKeyVault says about the envelope of a local key.
    let vault = Service::failing(SecretError::Config("secrets.mode: locked".into()));
    let vault_before: Arc<dyn KeyWrapper> = Arc::new(Vault);
    let vault_now: Arc<dyn KeyWrapper> = vault.await;
    let cases = [
        (
            local().await,
            keys(OTHER_KEY, &[]).await,
            "secrets.master_key: ",
        ),
        (vault_before, local().await, "secrets.mode: "),
        (local().await, vault_now, "secrets.mode: "),
        (
            local().await,
            Arc::new(OtherBytes),
            "the key service answered, but what it gave does not open the stored password",
        ),
    ];
    for (old, new, setting) in cases {
        let (mut db, fake) = (db().await, Fake::new());
        db.store = store_on(&db, old).await;
        fake.put(A.0, INBOX, vec![msg(1)]);
        let job = approved(&db, &[A]).await;
        // As usual: the passwords go when the job ends.
        set(&db, job, "keep_secrets_until = null").await;
        let log = waits_twice(&db, &fake, job, new).await;
        let waits = log.lines().filter(|line| line.contains(" WARN "));
        let named = waits.filter(|line| line.contains(setting)).count();
        assert!(named >= 2, "{setting}: {log}");
        assert_eq!(fake.sign_ins(), []);

        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    }
}

#[tokio::test]
async fn stored_passwords_that_no_key_fits_are_named_at_once() {
    let log_of = async |db: &Db, keys, job| {
        let store = store_on(db, keys).await;
        let log = Log::default();
        let guard = log.catch();
        store.look_for_other_keys(job).await.unwrap();
        drop(guard);
        let text = log.text();
        let warnings = text.lines().filter(|line| line.contains(" WARN "));
        warnings.map(str::to_owned).collect::<Vec<_>>()
    };
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let nothing: [&str; 0] = [];
    let same = keys(TEST_KEY, &[]).await;
    assert_eq!(log_of(&db, same, None).await, nothing);
    let rotated = keys(OTHER_KEY, &[TEST_KEY]).await;
    assert_eq!(log_of(&db, rotated, None).await, nothing);
    let one_line = async |job, passwords| {
        let lines = log_of(&db, keys(OTHER_KEY, &[]).await, job).await;
        let text = format!(" {passwords} stored passwords do not open: secrets.master_key: ");
        assert!(lines.len() == 1 && lines[0].contains(&text), "{lines:?}");
    };
    one_line(None, 3).await;
    let second = ready(&db, &[A]).await;
    one_line(None, 5).await;
    one_line(Some(job), 3).await;

    // An id without the form of one is damage. No setting brings that password back, so it has to be
    // typed again.
    assert_eq!(db.store.missing_secrets(db.me, job).await.unwrap(), []);
    let damaged = "update credentials set sealed = set_byte(sealed, 2, ascii('g')) where mailbox_id is not null";
    sqlx::query(damaged).execute(&db.pool).await.unwrap();
    one_line(Some(job), 2).await;
    let missing = db.store.missing_secrets(db.me, job).await.unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].mailbox, Some(account(B.0)));
    // A row that ends inside its key id begins as the good one of the other side does.
    let cut = "update credentials set sealed = substring(sealed for 10) where job_id = $1 and side = 'from'";
    sqlx::query(cut)
        .bind(second)
        .execute(&db.pool)
        .await
        .unwrap();
    let missing = db.store.missing_secrets(db.me, second).await.unwrap();
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert_eq!((missing[0].side, &missing[0].mailbox), (Side::From, &None));
    // A damaged row stops no start, and no question about the other rows.
    let damaged = "update credentials set sealed = case side when 'from' then '\\x' else '\\x01ff67'::bytea end";
    sqlx::query(damaged).execute(&db.pool).await.unwrap();
    log_of(&db, keys(TEST_KEY, &[]).await, None).await;
    let missing = db.store.missing_secrets(db.me, second).await.unwrap();
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert_eq!(missing[0].side, Side::To);
}

#[tokio::test]
async fn who_has_lost_the_key_cancels_and_types_the_passwords_again() {
    let (mut db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, vec![msg(1)]);
    let job = approved(&db, &[A]).await;
    set(&db, job, "keep_secrets_until = null").await;
    let new = keys(OTHER_KEY, &[]).await;
    waits_twice(&db, &fake, job, new.clone()).await;
    db.store = store_on(&db, new).await;
    db.store.cancel(db.me, job).await.unwrap();
    assert_eq!(finished(&db, job).await, JobStatus::Cancelled);
    let missing = db.store.missing_secrets(db.me, job).await.unwrap();
    assert_eq!(missing.len(), 2);
    for missing in missing {
        let renewed = db
            .store
            .renew_secret(db.me, job, missing.side, None, "new".into());
        renewed.await.unwrap();
    }
    db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
}

/// With a keep date the passwords outlive the run, but not the key.
#[tokio::test]
async fn a_finished_job_whose_key_is_gone_asks_for_its_passwords() {
    for end in [
        JobStatus::Completed,
        JobStatus::Cancelled,
        JobStatus::Failed,
    ] {
        let (mut db, fake) = (db().await, Fake::new());
        for (own, uid) in [(A.0, 1), (B.0, 2)] {
            fake.put(own, INBOX, vec![msg(uid)]);
        }
        let job = approved(&db, &[A, B]).await;
        let (old, me) = (db.store.clone(), db.me);
        let new = store_on(&db, keys(OTHER_KEY, &[]).await).await;
        if end != JobStatus::Completed {
            db.store = new.clone();
        }
        if end == JobStatus::Cancelled {
            old.cancel(me, job).await.unwrap();
        }
        let attempts = "update work set max_attempts = 2 where job_id = $1";
        let attempts = sqlx::query(attempts).bind(job).execute(&db.pool);
        attempts.await.unwrap();
        assert_eq!(run_to_end(&db, &fake, job).await, end);
        assert_eq!(count(&db, "select count(*) from credentials").await, 3);

        // As with passwords that are gone, on the command line and on the page.
        let missing = new.missing_secrets(me, job).await.unwrap();
        let all = [
            (Side::From, None),
            (Side::From, Some(account(B.0))),
            (Side::To, None),
        ];
        let needed = missing.iter().map(|m| (m.side, m.mailbox.clone()));
        assert_eq!(needed.collect::<Vec<_>>(), all, "{end:?}");
        let on_page = async |store: &Store| {
            let sides = store.view(me, job).await.unwrap().connections;
            sides.iter().map(|side| side.has_secret).collect::<Vec<_>>()
        };
        assert_eq!(on_page(&new).await, [false, false]);
        let refused = new.rerun(me, job).await.map(drop);
        assert!(
            matches!(refused, Err(StoreError::NotReady("CONNECTION_NOT_TESTED"))),
            "{refused:?}"
        );

        // The old key is back: nothing was deleted, and nobody is asked.
        assert_eq!(old.missing_secrets(me, job).await.unwrap(), []);
        assert_eq!(on_page(&old).await, [true, true]);
        old.rerun(me, job).await.unwrap();
        db.store = old;
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);

        // It never comes back: the passwords are typed again.
        for (side, mailbox) in &all {
            let renewed = new.renew_secret(me, job, *side, mailbox.as_ref(), "new".into());
            renewed.await.unwrap();
        }
        assert_eq!(on_page(&new).await, [true, true]);
        new.rerun(me, job).await.unwrap();
        db.store = new;
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    }
}

#[tokio::test]
async fn a_password_of_its_own_that_no_key_opens_is_not_replaced_by_the_one_of_the_connection() {
    let db = db().await;
    let job = ready(&db, &[A]).await;
    let mut own = scope(&[A]);
    own.pairs[0].source_secret = Some("own".into());
    db.store.set_scope(db.me, job, own.clone()).await.unwrap();
    assert_eq!(db.store.missing_secrets(db.me, job).await.unwrap(), []);
    let other = store_on(&db, keys(OTHER_KEY, &[]).await).await;
    for side in [Side::From, Side::To] {
        let connection = if side == Side::From {
            imap(A.0)
        } else {
            graph()
        };
        other.set_connection(db.me, job, connection).await.unwrap();
    }
    // The connection was typed last, and it opens the same mailbox.
    assert_eq!(other.missing_secrets(db.me, job).await.unwrap(), []);
    // Now its own one is the last, and the key is another one.
    db.store.set_scope(db.me, job, own).await.unwrap();
    let missing = other.missing_secrets(db.me, job).await.unwrap();
    let missing: Vec<_> = missing.into_iter().map(|m| (m.side, m.mailbox)).collect();
    assert_eq!(missing, [(Side::From, Some(account(A.0)))]);
    // That of the connection still opens, but not this mailbox: so it is asked for again. The destination has its own.
    let sides = other.view(db.me, job).await.unwrap().connections;
    let shown: Vec<_> = sides.iter().map(|one| (one.side, one.has_secret)).collect();
    assert_eq!(shown, [(Side::From, false), (Side::To, true)]);
}

/// What the page of the mailboxes shows, and what a new list of pairs may keep.
#[tokio::test]
async fn the_password_of_a_mailbox_that_no_key_opens_is_asked_for_and_stays() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    // The own account of the connection has one in the list too.
    let mut all = scope(&[A, B]);
    all.pairs[0].source_secret = Some("own".into());
    db.store.set_scope(db.me, job, all).await.unwrap();
    let other = store_on(&db, keys(OTHER_KEY, &[]).await).await;
    let seen = async |store: &Store| {
        let own = store.own_secrets(db.me, job).await.unwrap().len();
        let known = store.accounts_with_secret(db.me, job).await.unwrap();
        let known = known.unwrap();
        let mut known: Vec<_> = known.iter().map(|one| one.as_str().to_owned()).collect();
        known.sort();
        known.dedup();
        (own, known)
    };
    let both = (2, vec![A.0.to_owned(), B.0.to_owned()]);
    assert_eq!(seen(&db.store).await, both);
    assert_eq!(seen(&other).await, (0, vec![]));

    // A new list takes the old bytes along, whoever saves it.
    let stored = "select string_agg(id::text || created_at || encode(sealed, 'hex'), ',' order by id) from credentials";
    let stored = async || {
        let read = sqlx::query_scalar::<_, String>(stored);
        read.fetch_one(&db.pool).await.unwrap()
    };
    let before = stored().await;
    let mut kept = scope(&[A, B]);
    kept.pairs[1].source_secret = None;
    other.set_scope(db.me, job, kept).await.unwrap();
    assert_eq!(stored().await, before);
    assert_eq!(seen(&other).await, (0, vec![]));
    assert_eq!(seen(&db.store).await, both);

    // The same for an account in capitals.
    let capitals = "update connections set settings = jsonb_set(settings, '{account}', '\"A@OLD.example.com\"') where side = 'from'";
    let done = sqlx::query(capitals).execute(&db.pool).await.unwrap();
    assert_eq!(done.rows_affected(), 1);
    assert_eq!(seen(&other).await, (0, vec![]));

    // The secret of the connection opens again, but the list has another one for its account.
    let secret = "update credentials set sealed = $1 where mailbox_id is null and side = 'from'";
    let of_other = keys(OTHER_KEY, &[]).await;
    let (_, sealed) = seal_new(&*of_other, db.tenant, &"pw".into()).await.unwrap();
    sqlx::query(secret)
        .bind(sealed)
        .execute(&db.pool)
        .await
        .unwrap();
    let has_secret = async |store: &Store| {
        let view = store.view(db.me, job).await.unwrap();
        view.connections
            .iter()
            .find(|one| one.side == Side::From)
            .unwrap()
            .has_secret
    };
    assert!(!has_secret(&other).await);
    let own =
        "delete from credentials where mailbox_id = (select id from mailboxes where position = 1)";
    sqlx::query(own).execute(&db.pool).await.unwrap();
    // Only the password of `b` is lost now.
    assert!(has_secret(&other).await);

    // A damaged row stops no question.
    let damaged = "update credentials set sealed = '\\x' where mailbox_id is not null";
    sqlx::query(damaged).execute(&db.pool).await.unwrap();
    db.store.own_secrets(db.me, job).await.unwrap();
}

/// Before the first run too: a password that no key opens is not there, and nothing is deleted.
#[tokio::test]
async fn no_step_before_the_run_goes_on_with_a_password_that_no_key_opens() {
    let db = db().await;
    let job = ready(&db, &[A]).await;
    let other = store_on(&db, keys(OTHER_KEY, &[]).await).await;
    let mut kept = imap(A.0);
    kept.secret = None;
    let before = snapshot(&db).await;
    let refused = other
        .set_connection(db.me, job, kept.clone())
        .await
        .map(drop);
    assert!(
        matches!(refused, Err(StoreError::NotReady("VALIDATION_FAILED"))),
        "{refused:?}"
    );
    let refused = other.start_preflight(db.me, job).await.map(drop);
    assert!(
        matches!(refused, Err(StoreError::NotReady("CONNECTION_NOT_TESTED"))),
        "{refused:?}"
    );
    assert_eq!(snapshot(&db).await, before);
    awaiting(&db, job, vec![]).await;
    let before = snapshot(&db).await;
    let refused = other.approve(db.me, job, 1, vec![]).await.map(drop);
    assert!(
        matches!(refused, Err(StoreError::NotReady("CONNECTION_NOT_TESTED"))),
        "{refused:?}"
    );
    assert_eq!(snapshot(&db).await, before);
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
}

#[tokio::test]
async fn a_health_check_does_not_ask_the_key_service() {
    let db = db().await;
    let service = Service::failing(SecretError::Unavailable).await;
    let store = store_with(&db, &service).await;
    store.ready().await.unwrap();
    assert_eq!(service.calls(), 0);
    // The rest of the check stays.
    let failed = "update _sqlx_migrations set success = false";
    sqlx::query(failed).execute(&db.pool).await.unwrap();
    let ready = store.ready().await;
    assert!(
        matches!(ready, Err(StoreError::NotReady("SCHEMA_OUT_OF_DATE"))),
        "{ready:?}"
    );
}
