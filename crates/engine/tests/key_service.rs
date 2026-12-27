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
    Db, FAST, Fake, TEST_KEY, account, approved, db, engine_on, finished, imap, keys, msg, ready,
    scope, settings, snapshot,
};
use emaigrator_core::{EngineSettings, ErrorCode, JobStatus, Mode, Side};
use emaigrator_engine::{KeyWrapper, SecretError, Store, StoreError, secrets::credential_for};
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

/// Another process on the same database, with this key service.
async fn store_with(db: &Db, service: &Arc<Service>) -> Store {
    let store = Store::connect(&settings(&db.pool), service.clone()).await;
    store.unwrap()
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
    assert!((2..=8).contains(&peak), "{peak}");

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
        let store = store_with(&db, &Service::failing(fault).await).await;
        let engine = engine_on(&store, &fake, EngineSettings::default(), FAST);
        let probe = engine.test_connection(db.me, job, Side::From).await;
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

#[tokio::test]
async fn a_health_check_does_not_ask_the_key_service() {
    let db = db().await;
    let service = Service::failing(SecretError::Unavailable).await;
    let store = store_with(&db, &service).await;
    store.ready().await.unwrap();
    assert_eq!(service.calls(), 0);
}
