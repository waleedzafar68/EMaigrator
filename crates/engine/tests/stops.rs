//! Pause, cancel and stop end every wait of a mailbox at once, and what happens to a run whose worker
//! died, whose server asks to wait, or whose folder is large.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use common::{
    Db, FAST, Fake, Log, Msg, TEST_KEY, approved, awaiting, db, engine, engine_on, engine_with,
    finished, keys, msg, ready, run_to_end, scope, settings,
};
use emaigrator_core::{EngineSettings, ErrorClass, ErrorCode, JobStatus, MailError, MailboxStatus};
use emaigrator_engine::{KeyWrapper, SecretError, Store, StoreError, Timing, queue};
use sqlx::AssertSqlSafe;
use time::OffsetDateTime;
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const B: (&str, &str) = ("b@old.example.com", "y@new.example.com");
const INBOX: &[&str] = &["Inbox"];
const FOREVER: usize = usize::MAX;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn error(class: ErrorClass, code: &str) -> MailError {
    let code = ErrorCode::new(code);
    MailError { class, code }
}

fn throttled(retry_after: Option<Duration>) -> MailError {
    error(ErrorClass::Throttled { retry_after }, "graph:429")
}

fn transient(retry_after: Option<Duration>) -> MailError {
    error(ErrorClass::Transient { retry_after }, "graph:503")
}

/// `$1` of the query is the job.
async fn number(db: &Db, job: Uuid, query: &str) -> i64 {
    let query = sqlx::query_scalar(AssertSqlSafe(query.to_owned())).bind(job);
    query.fetch_one(&db.pool).await.unwrap()
}

async fn rows(db: &Db, job: Uuid, which: &str) -> i64 {
    let query = format!(
        "select count(*) from ledger l join mailboxes m on m.id = l.mailbox_id
         where m.job_id = $1 and {which}"
    );
    number(db, job, &query).await
}

async fn item(db: &Db, job: Uuid) -> String {
    let state = "select state from work where job_id = $1 and kind = 'mailbox'";
    let state = sqlx::query_scalar(state).bind(job).fetch_one(&db.pool);
    state.await.unwrap()
}

async fn until(what: &str, limit: Duration, check: impl AsyncFn() -> bool) {
    let wait = async {
        while !check().await {
            sleep(ms(10)).await;
        }
    };
    let came = timeout(limit, wait).await;
    assert!(came.is_ok(), "never came: {what}");
}

/// Begins the job, waits for `call`, then pauses, cancels and stops: three jobs. Each claim must end long
/// before the wait or the `shutdown` time that would end it too.
async fn ends_at_once(what: &str, call: &str, prepare: impl Fn(&Fake)) {
    for (action, state) in [("pause", "held"), ("cancel", "done"), ("stop", "ready")] {
        let (db, fake) = (db().await, Fake::new());
        prepare(&fake);
        let job = approved(&db, &[A]).await;
        let slow = Timing {
            shutdown: ms(60_000),
            ..FAST
        };
        let stop = CancellationToken::new();
        let engine = engine_on(&db.store, &fake, EngineSettings::default(), slow);
        let run = tokio::spawn(engine.run(stop.clone()));
        until(call, ms(10_000), async || {
            fake.journal().iter().any(|name| name == call)
        })
        .await;
        sleep(ms(100)).await;
        assert_eq!(item(&db, job).await, "leased", "{what}, before {action}");
        match action {
            "pause" => _ = db.store.pause(db.me, job).await.unwrap(),
            "cancel" => _ = db.store.cancel(db.me, job).await.unwrap(),
            _ => stop.cancel(),
        }
        until(&format!("{what}, {action}"), ms(4_000), async || {
            item(&db, job).await == state
        })
        .await;
        stop.cancel();
        timeout(ms(10_000), run).await.unwrap().unwrap().unwrap();
    }
}

#[tokio::test]
async fn a_listing_ends_at_once() {
    ends_at_once("no answer to a listing", "list_messages Inbox", |fake| {
        fake.put(A.0, INBOX, vec![msg(1)]);
        std::mem::forget(fake.block("list_messages Inbox"));
    })
    .await;
    ends_at_once("20,000 calendar items", "list_messages Inbox", |fake| {
        let kind = emaigrator_core::ItemKind::Calendar;
        let items = (1..=20_000).map(|n| Msg { kind, ..msg(n) });
        fake.put(A.0, INBOX, items.collect());
        fake.pace(ms(1));
    })
    .await;
}

#[tokio::test]
async fn a_read_of_the_destination_ends_at_once() {
    ends_at_once(
        "no answer about the entries",
        "list_entries Inbox",
        |fake| {
            fake.put(A.0, INBOX, vec![msg(1)]);
            fake.put(A.1, INBOX, vec![msg(2)]);
            std::mem::forget(fake.block("list_entries Inbox"));
        },
    )
    .await;
}

#[tokio::test]
async fn a_wait_ends_at_once() {
    let hour = Some(Duration::from_hours(1));
    for (call, why) in [
        ("write 1", throttled(hour)),
        ("open Inbox 1", transient(hour)),
        ("source a@old.example.com", throttled(hour)),
        ("list_messages Inbox", transient(hour)),
    ] {
        ends_at_once(call, call, |fake| {
            fake.put(A.0, INBOX, vec![msg(1)]);
            fake.fail(call, FOREVER, why.clone());
        })
        .await;
    }
}

#[tokio::test]
async fn the_time_that_a_server_names_is_respected_and_shown() {
    for why in [throttled(Some(ms(4_000))), transient(Some(ms(4_000)))] {
        let is_throttled = matches!(why.class, ErrorClass::Throttled { .. });
        let (db, fake) = (db().await, Fake::new());
        fake.put(A.0, INBOX, vec![msg(1)]);
        fake.fail("write 1", 1, why);
        let job = approved(&db, &[A]).await;
        let stop = CancellationToken::new();
        let run = tokio::spawn(engine(&db, &fake).run(stop.clone()));
        let writes = async |count| {
            let wait = async || fake.journal().iter().filter(|c| *c == "write 1").count() == count;
            until("a write", ms(10_000), wait).await;
            Instant::now()
        };
        let first = writes(1).await;
        let asked = OffsetDateTime::now_utc();
        let until_when = async || {
            let query = "select throttled_until from mailboxes where job_id = $1";
            let query = sqlx::query_scalar::<_, Option<OffsetDateTime>>(query).bind(job);
            query.fetch_one(&db.pool).await.unwrap()
        };
        if is_throttled {
            until("the end of the wait", ms(3_500), async || {
                until_when().await.is_some()
            })
            .await;
            let wait = until_when().await.unwrap() - asked;
            assert!(
                (2_000..=6_000).contains(&wait.whole_milliseconds()),
                "{wait}"
            );
        }
        let second = writes(2).await;
        assert!(second - first >= ms(2_000), "{:?}", second - first);
        assert_eq!(finished(&db, job).await, JobStatus::Completed);
        assert_eq!(until_when().await, None);
        stop.cancel();
        run.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn a_throttled_message_leaves_the_memory_to_others() {
    let (db, fake) = (db().await, Fake::new());
    let unknown = Msg {
        size: None,
        ..msg(1)
    };
    fake.put(A.0, INBOX, vec![unknown]);
    fake.put(B.0, INBOX, (2..=4).map(msg).collect());
    fake.fail("open Inbox 1", FOREVER, throttled(Some(ms(2_000))));
    let job = approved(&db, &[A, B]).await;
    let small = EngineSettings {
        memory_budget_mb: 64,
        ..EngineSettings::default()
    };
    // The first message has all the memory before the others ask.
    let block = fake.block("source b@old.example.com");
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine_with(&db, &fake, small).run(stop.clone()));
    block.reached().await;
    until("the throttled message", ms(10_000), async || {
        fake.journal().iter().any(|call| call == "open Inbox 1")
    })
    .await;
    drop(block);
    until("the other mailbox", ms(1_500), async || {
        fake.mail_in(B.1, INBOX).len() == 3
    })
    .await;
    assert_eq!(rows(&db, job, "l.status = 'Pending'").await, 1);
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn subjects_are_stored_only_when_the_job_wants_them() {
    for wanted in [false, true] {
        let (db, fake) = (db().await, Fake::new());
        fake.put(A.0, INBOX, (1..=3).map(msg).collect());
        let job = ready(&db, &[A]).await;
        let mut settings = scope(&[A]);
        settings.store_subjects = wanted;
        db.store.set_scope(db.me, job, settings).await.unwrap();
        awaiting(&db, job, vec![]).await;
        db.store.approve(db.me, job, 1, vec![]).await.unwrap();
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
        let stored = rows(&db, job, "l.subject is not null").await;
        assert_eq!(stored, if wanted { 3 } else { 0 });
    }
}

#[tokio::test]
async fn a_mailbox_whose_worker_died_on_the_last_attempt_ends() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, vec![msg(1)]);
    let job = approved(&db, &[A]).await;
    let last = "update work set attempt = max_attempts - 1 where job_id = $1 and kind = 'mailbox'";
    sqlx::query(last).bind(job).execute(&db.pool).await.unwrap();
    let claimed = queue::claim(&db.pool, "dead", ms(100), Some(job)).await;
    assert!(claimed.unwrap().is_some());
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
    let mailbox = db.store.mailboxes(db.me, job).await.unwrap().remove(0);
    assert_eq!(mailbox.status, MailboxStatus::Failed);
    let code = mailbox.error_code.unwrap();
    assert_eq!(code.as_str(), "engine:worker-gave-up");
}

#[tokio::test]
async fn run_job_waits_for_every_item_and_refuses_an_ended_job() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, vec![msg(1)]);
    let job = approved(&db, &[A]).await;
    // Another worker still has an item of this job when its only mailbox is done.
    let other = "update work set state = 'leased', lease_token = gen_random_uuid(),
                 lease_until = now() + interval '5 s' where job_id = $1 and kind = 'preflight'";
    let taken = sqlx::query(other).bind(job).execute(&db.pool).await;
    assert_eq!(taken.unwrap().rows_affected(), 1);
    let engine = engine(&db, &fake);
    let run = tokio::spawn(engine.clone().run_job(job, CancellationToken::new()));
    assert_eq!(finished(&db, job).await, JobStatus::Completed);
    sleep(ms(200)).await;
    assert!(!run.is_finished());
    let ended = timeout(ms(10_000), run).await.unwrap().unwrap();
    assert_eq!(ended.unwrap(), JobStatus::Completed);
    let leased = "select count(*) from work where job_id = $1 and state = 'leased'";
    assert_eq!(number(&db, job, leased).await, 0);

    let again = engine.run_job(job, CancellationToken::new());
    let again = timeout(ms(10_000), again).await.unwrap();
    let refused = Err::<JobStatus, _>(StoreError::InvalidState(JobStatus::Completed));
    assert_eq!(format!("{again:?}"), format!("{refused:?}"));
}

#[tokio::test]
async fn gone_means_a_vanished_message_only_when_open_says_it() {
    let gone = error(ErrorClass::Gone, "graph:gone");
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, (1..=2).map(msg).collect());
    fake.fail("write 2", 1, gone.clone());
    let job = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    let failed = "l.status = 'Failed' and l.error_code = 'graph:gone'";
    assert_eq!(rows(&db, job, failed).await, 1);
    assert_eq!(rows(&db, job, "l.status = 'Migrated'").await, 1);

    // A folder that vanished: empty before its first item, and with a trace after it.
    for (call, listed) in [
        ("list_messages Inbox", 0),
        ("list_messages Inbox before 3", 2),
    ] {
        let (db, fake) = (common::db().await, Fake::new());
        fake.put(A.0, INBOX, (1..=5).map(msg).collect());
        fake.fail(call, 1, gone.clone());
        let job = approved(&db, &[A]).await;
        let log = Log::default();
        let guard = log.catch();
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
        drop(guard);
        assert_eq!(rows(&db, job, "true").await, listed);
        let text = log.text();
        let lines = text.lines();
        let lines: Vec<_> = lines
            .filter(|line| line.contains("a folder vanished"))
            .collect();
        assert_eq!(lines.len(), usize::from(listed > 0), "{text}");
        for line in lines {
            assert!(
                line.contains(" WARN ") && line.contains("folder="),
                "{line}"
            );
        }
    }
}

#[tokio::test]
async fn no_message_takes_the_row_of_an_unreadable_one() {
    let twin = |n| Msg {
        message_id: msg(1).message_id,
        size: Some(10),
        ..msg(n)
    };
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, vec![twin(1)]);
    let job = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    // Message 1 is still there. With its done row, message 2 would never be copied.
    fake.put(A.0, INBOX, vec![twin(2)]);
    let unreadable = error(ErrorClass::Rejected, "imap:bad-body");
    fake.fail("list_messages Inbox 1", 1, unreadable);
    db.store.rerun(db.me, job).await.unwrap();
    run_to_end(&db, &fake, job).await;
    assert_eq!(fake.mail_in(A.1, INBOX).len(), 2);
}

/// A key service that does not answer the first few times, or refuses.
struct Away {
    key: Arc<dyn KeyWrapper>,
    fault: SecretError,
    times: AtomicUsize,
}

#[async_trait]
impl KeyWrapper for Away {
    fn key_id(&self) -> &str {
        self.key.key_id()
    }
    async fn wrap(&self, data_key: &[u8; 32]) -> Result<Vec<u8>, SecretError> {
        self.key.wrap(data_key).await
    }
    async fn unwrap(&self, id: &str, wrapped: &[u8]) -> Result<Zeroizing<[u8; 32]>, SecretError> {
        let left = |left: usize| left.checked_sub(1);
        let counted = self
            .times
            .try_update(Ordering::SeqCst, Ordering::SeqCst, left);
        if counted.is_ok() {
            return Err(self.fault.clone());
        }
        self.key.unwrap(id, wrapped).await
    }
}

#[tokio::test]
async fn a_key_service_that_is_away_fails_no_mailbox() {
    goes_on_after(SecretError::Unavailable).await;
    // A disabled key version, or a role that was taken away.
    goes_on_after(SecretError::Config("secrets.key_url: refused".into())).await;
}

async fn goes_on_after(fault: SecretError) {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, vec![msg(1)]);
    let job = approved(&db, &[A]).await;
    let away = Arc::new(Away {
        key: keys(TEST_KEY, &[]).await,
        fault,
        times: AtomicUsize::new(2),
    });
    let store = Store::connect(&settings(&db.pool), away.clone()).await;
    let stop = CancellationToken::new();
    let engine = engine_on(&store.unwrap(), &fake, EngineSettings::default(), FAST);
    let run = tokio::spawn(engine.run(stop.clone()));
    assert_eq!(finished(&db, job).await, JobStatus::Completed);
    stop.cancel();
    run.await.unwrap().unwrap();
    assert_eq!(away.times.load(Ordering::SeqCst), 0);
    assert_eq!(fake.sign_ins().len(), 1);
}

/// A scan tries three times, so one failure is not its end.
#[tokio::test]
async fn a_scan_goes_on_after_a_key_service_that_was_away() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, vec![msg(1)]);
    let job = ready(&db, &[A]).await;
    let away = Arc::new(Away {
        key: keys(TEST_KEY, &[]).await,
        fault: SecretError::Unavailable,
        times: AtomicUsize::new(1),
    });
    let store = Store::connect(&settings(&db.pool), away.clone()).await;
    let store = store.unwrap();
    store.start_preflight(db.me, job).await.unwrap();
    let stop = CancellationToken::new();
    let engine = engine_on(&store, &fake, EngineSettings::default(), FAST);
    let run = tokio::spawn(engine.run(stop.clone()));
    let status = async || store.job(db.me, job).await.unwrap().status;
    until("the end of the scan", ms(10_000), async || {
        status().await != JobStatus::PreFlight
    })
    .await;
    stop.cancel();
    run.await.unwrap().unwrap();
    assert_eq!(status().await, JobStatus::AwaitingApproval);
    assert_eq!(away.times.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_large_folder_is_paused_between_two_chunks_and_copied_once() {
    let (db, fake) = (db().await, Fake::new());
    let mut messages: Vec<_> = (1..=2_100).map(msg).collect();
    // One Message-ID on both sides of the border of a chunk, and of a page.
    for index in [999, 1_000, 1_999, 2_000] {
        messages[index].message_id = messages[0].message_id.clone();
    }
    fake.put(A.0, INBOX, messages);
    fake.pace(ms(1));
    let job = approved(&db, &[A]).await;
    let copies = EngineSettings {
        copies_per_mailbox: 4,
        ..EngineSettings::default()
    };
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine_with(&db, &fake, copies).run(stop.clone()));
    until("a first chunk", ms(20_000), async || {
        rows(&db, job, "true").await > 0
    })
    .await;
    db.store.pause(db.me, job).await.unwrap();
    until("a held item", ms(10_000), async || {
        item(&db, job).await == "held"
    })
    .await;
    assert_eq!(rows(&db, job, "true").await, 1_000);
    fake.pace(Duration::ZERO);
    db.store.resume(db.me, job).await.unwrap();
    until("the end", ms(60_000), async || {
        item(&db, job).await == "done"
    })
    .await;
    stop.cancel();
    run.await.unwrap().unwrap();
    assert_eq!(rows(&db, job, "l.status = 'Migrated'").await, 2_100);
    let sorted = |account| {
        let mut ids = fake.mail_in(account, INBOX);
        ids.sort();
        ids
    };
    assert_eq!(sorted(A.1), sorted(A.0));
}
