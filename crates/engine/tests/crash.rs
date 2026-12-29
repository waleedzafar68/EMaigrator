//! Real worker processes are killed, frozen and paused. The destination is a table that outlives them,
//! and every count of its messages is a raw `count(*)` next to the distinct count.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;
#[path = "common/durable.rs"]
mod durable;

use std::{
    env,
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, BufRead, BufReader},
    panic::AssertUnwindSafe,
    process::{Child, Command, Stdio, exit},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use async_trait::async_trait;
use common::{Db, FAST, SHORT_LEASE, approved, db, finished, settings, store};
use durable::{Durable, create, go, totals};
use emaigrator_connectors::{ConnectorFactory, Endpoint};
use emaigrator_core::{
    EngineSettings, FolderPath, IdentityKey, JobStatus, MailDestination, MailError, MailSource,
    MigrationKey, Probe, RetentionSettings, Side,
};
use emaigrator_engine::{Engine, Store, StoreError, Timing, queue};
use futures_util::FutureExt;
use secrecy::ExposeSecret;
use sqlx::{PgPool, postgres::PgPoolOptions};
use tokio::{
    sync::mpsc::{UnboundedReceiver, unbounded_channel},
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
/// What a worker process gets from the test that starts it.
const DATABASE: &str = "CRASH_DATABASE";
const STOP_AT: &str = "CRASH_STOP_AT";
const DELAY: &str = "CRASH_DELAY_MS";
const MESSAGES: &str = "CRASH_MESSAGES";
/// `copies_per_mailbox`.
const COPIES: &str = "CRASH_COPIES";
/// `Timing::lease`, else that of `SHORT_LEASE`.
const LEASE: &str = "CRASH_LEASE_MS";
/// `Timing::heartbeat` and `Timing::give_up`, else those of `SHORT_LEASE`.
const GUARD: &str = "CRASH_GUARD_MS";

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

// ---------- a worker in its own process ----------

/// Not a test of its own: `Worker::start` runs it in a new process.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child_worker() {
    let Ok(url) = env::var(DATABASE) else { return };
    // The pipe closes when the test ends, however it ends: no process is left behind.
    thread::spawn(|| {
        _ = io::copy(&mut io::stdin(), &mut io::sink());
        exit(1)
    });
    let number = |name| Some(env::var(name).ok()?.parse::<usize>().unwrap());
    let time = |name| number(name).map(|n| ms(n as u64));
    let pool = PgPoolOptions::new().max_connections(2);
    let pool = pool.connect(&url).await.unwrap();
    let ends = Durable {
        writer: "child".into(),
        stop_at: env::var(STOP_AT).ok(),
        delay: time(DELAY).unwrap(),
        ..durable(&pool, number(MESSAGES).unwrap())
    };
    // The lease of a dead process ends after 1 s.
    let timing = Timing {
        lease: time(LEASE).unwrap_or(SHORT_LEASE.lease),
        heartbeat: time(GUARD).unwrap_or(SHORT_LEASE.heartbeat),
        give_up: time(GUARD).unwrap_or(SHORT_LEASE.give_up),
        ..SHORT_LEASE
    };
    let mut settings = EngineSettings::default();
    if let Some(copies) = number(COPIES) {
        settings.copies_per_mailbox = copies;
    }
    let job = "select id from jobs";
    let job = sqlx::query_scalar(job).fetch_one(&pool).await.unwrap();
    let engine = engine_with(store(&pool).await, ends.clone(), settings, timing);
    println!("up");
    let ended = engine.run_job(job, CancellationToken::new()).await;
    // The job may be over before this process begins. Every other answer is a fault.
    let is_over = matches!(
        ended,
        Ok(JobStatus::Completed) | Err(StoreError::InvalidState(JobStatus::Completed))
    );
    assert!(is_over, "{ended:?}");
    // The last crash point: the job is committed.
    ends.stop("end").await;
}

struct Worker {
    process: Child,
    lines: UnboundedReceiver<String>,
}

impl Worker {
    /// `more`: further variables, such as `STOP_AT`.
    fn start(db: &Db, delay: u64, messages: usize, more: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", "child_worker", "--nocapture"])
            .env(DATABASE, settings(&db.pool).url.expose_secret())
            .env(DELAY, delay.to_string())
            .env(MESSAGES, messages.to_string())
            .envs(more.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let mut process = command.spawn().unwrap();
        let output = BufReader::new(process.stdout.take().unwrap());
        let (send, lines) = unbounded_channel();
        thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                _ = send.send(line);
            }
        });
        Self { process, lines }
    }

    /// Waits for this line. The test runner may have begun it with a text of its own.
    async fn says(&mut self, what: &str) {
        let wait = async {
            while let Some(line) = self.lines.recv().await {
                if line.ends_with(what) {
                    return true;
                }
            }
            false
        };
        let said = timeout(ms(30_000), wait).await;
        assert_eq!(said, Ok(true), "the worker never said: {what}");
    }

    fn is_alive(&mut self) -> bool {
        self.process.try_wait().unwrap().is_none()
    }

    /// SIGKILL on Unix. Returns when the process is gone.
    fn kill(&mut self) {
        self.process.kill().unwrap();
        self.process.wait().unwrap();
    }

    #[cfg(unix)]
    fn signal(&self, name: &str) {
        let pid = self.process.id().to_string();
        let sent = Command::new("kill").args([name, &pid]).status().unwrap();
        assert!(sent.success());
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        _ = self.process.kill();
        _ = self.process.wait();
    }
}

// ---------- a worker in this process ----------

fn durable(pool: &PgPool, messages: usize) -> Durable {
    Durable {
        pool: pool.clone(),
        writer: "parent".into(),
        stop_at: None,
        delay: Duration::ZERO,
        blind: false,
        messages,
    }
}

/// With the long lease of `FAST`: after a lost one the next claim may leave a draft behind (CONTRACTS
/// section 6).
fn engine(db: &Db, ends: impl ConnectorFactory + 'static) -> Arc<Engine> {
    engine_with(db.store.clone(), ends, EngineSettings::default(), FAST)
}

fn engine_with(
    store: Store,
    ends: impl ConnectorFactory + 'static,
    settings: EngineSettings,
    timing: Timing,
) -> Arc<Engine> {
    Engine::with_timing(
        store,
        Arc::new(ends),
        None,
        settings,
        RetentionSettings::default(),
        "http://localhost:8080".into(),
        timing,
    )
}

struct Running {
    stop: CancellationToken,
    run: JoinHandle<Result<(), StoreError>>,
}

fn start(engine: Arc<Engine>) -> Running {
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine.run(stop.clone()));
    Running { stop, run }
}

impl Running {
    /// Waits until the job has ended and nothing is left in the queue. Then stops.
    async fn end(self, db: &Db, job: Uuid) -> JobStatus {
        let status = finished(db, job).await;
        let open = "select count(*) = 0 from work where state not in ('done', 'dead')";
        until("an empty queue", async || ask(db, open).await).await;
        self.stop().await;
        status
    }

    async fn stop(self) {
        self.stop.cancel();
        self.run.await.unwrap().unwrap();
    }
}

/// The next worker: an engine in this process, to the end of the job.
async fn finish(db: &Db, job: Uuid, ends: Durable) -> JobStatus {
    start(engine(db, ends)).end(db, job).await
}

// ---------- what the tests ask ----------

/// Asks every 10 ms. Fails after 40 s.
async fn until(what: &str, check: impl AsyncFn() -> bool) {
    until_in(ms(40_000), what, check).await;
}

async fn until_in(limit: Duration, what: &str, check: impl AsyncFn() -> bool) {
    let wait = async {
        while !check().await {
            sleep(ms(10)).await;
        }
    };
    let came = timeout(limit, wait).await;
    assert!(came.is_ok(), "never came: {what}");
}

/// One value of the test database.
async fn ask<T>(db: &Db, query: &'static str) -> T
where
    T: Send + Unpin + for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    let answer = sqlx::query_scalar(query).fetch_one(&db.pool).await;
    answer.unwrap()
}

/// As their time would.
async fn end_leases(db: &Db) {
    let end = "update work set lease_until = now() where state = 'leased'";
    sqlx::query(end).execute(&db.pool).await.unwrap();
}

/// An approved job with one mailbox, and the empty destination.
async fn one_job() -> (Db, Uuid) {
    let db = db().await;
    create(&db.pool).await;
    let job = approved(&db, &[A]).await;
    (db, job)
}

const MIGRATED: &str = "select count(*) from ledger where status = 'Migrated'";

/// What the child wrote: everything, and only what is filed.
async fn by_child(db: &Db) -> (i64, i64) {
    let rows = "select count(*), count(folder) from outside.mail where writer = 'child'";
    sqlx::query_as(rows).fetch_one(&db.pool).await.unwrap()
}

/// Ledger rows whose stored id is that of their own message in the right folder, for folder 1 and 2.
async fn at_home(db: &Db) -> [usize; 2] {
    let rows = "select identity_key, occurrence, source_path ->> 0, key
                from ledger join folders on folders.id = folder_id
                join outside.mail on mail.id = dest_id and mail.folder = source_path ->> 0";
    let rows: Vec<(String, i32, String, String)> =
        sqlx::query_as(rows).fetch_all(&db.pool).await.unwrap();
    ["1", "2"].map(|name| {
        let is_own = |(identity, occurrence, folder, key): &&(String, i32, String, String)| {
            let (identity, path) = (
                IdentityKey::stored(identity.clone()),
                FolderPath(vec![name.into()]),
            );
            let own = MigrationKey::new(&identity, &path, occurrence.unsigned_abs());
            folder == name && *key == own.to_hex()
        };
        rows.iter().filter(is_own).count()
    })
}

/// What the ledger, the queue and the job hold.
const STATE: &str = "select concat_ws('; ',
    (select coalesce(string_agg(n || ' ' || status, ', ' order by status), 'no rows')
     from (select status, count(*) n from ledger group by status) rows),
    (select string_agg('row ' || source_ref || case
         when dest_id is null then ' without id'
         when exists (select 1 from outside.mail where id = dest_id and folder is null)
             then ' with the id of a draft'
         when exists (select 1 from outside.mail where id = dest_id)
             then ' with the id of a filed message'
         else ' with an unknown id' end, ', ')
     from ledger where status = 'Writing'),
    (select 'listed: ' || count(*) from folders where enumerated_run = 1),
    (select 'checked: ' || nullif(count(*), 0) from folders where verified_run = 1),
    (select 'mailbox ' || status || case when enumerated_run = 1 then ' and listed' else '' end
     from mailboxes),
    (select 'item ' || state || ', attempt ' || attempt from work where kind = 'mailbox'),
    (select 'job ' || status from jobs))";

const WAITS_FOR_PARENT: &str = "
    create function wait_for_parent() returns trigger language plpgsql as
        $$ begin perform pg_advisory_xact_lock(42); return new; end $$;
    create trigger wait_for_parent before update of status on jobs
        for each row when (new.status = 'Completed') execute function wait_for_parent()";

// ---------- the tests ----------

/// One row of the table of crash points.
struct Crash {
    /// A stop point, or a name for a lock in the database.
    at: &'static str,
    /// What the test locks, so that the worker waits there.
    lock: Option<&'static str>,
    /// `STATE` right after the kill.
    state: String,
    /// `totals` right after the kill.
    left: (i64, i64, i64),
    /// `totals` at the end.
    end: (i64, i64, i64),
    /// What the dead worker wrote and the end still has.
    by_child: i64,
    /// Writes ever started for message 5.
    writes: i32,
}

const LISTED: &str = "listed: 2; mailbox Running and listed; item leased, attempt 0; job Running";

fn crashes() -> [Crash; 12] {
    let copied = format!("20 Migrated; {LISTED}");
    let checked = |folders| copied.replace("listed: 2", &format!("listed: 2; checked: {folders}"));
    let writing = |id: &str| format!("4 Migrated, 15 Pending, 1 Writing; row 5 {id}; {LISTED}");
    let crash = |at, state: String, left, by_child, writes| Crash {
        at,
        lock: None,
        state,
        left,
        end: (20, 20, 0),
        by_child,
        writes,
    };
    [
        crash(
            "source",
            "no rows; listed: 0; mailbox Running; item leased, attempt 1; job Running".into(),
            (0, 0, 0),
            0,
            1,
        ),
        crash(
            "list:2",
            "12 Pending; listed: 1; mailbox Running; item leased, attempt 1; job Running".into(),
            (0, 0, 0),
            0,
            1,
        ),
        crash("entry:5", writing("without id"), (4, 4, 0), 4, 2),
        Crash {
            end: (20, 20, 1),
            ..crash("drafted:5", writing("without id"), (4, 4, 1), 5, 2)
        },
        crash("noted:5", writing("with the id of a draft"), (4, 4, 1), 4, 2),
        crash(
            "filed:5",
            writing("with the id of a filed message"),
            (5, 5, 0),
            5,
            1,
        ),
        crash(
            "open:6",
            format!("5 Migrated, 15 Pending; {LISTED}"),
            (5, 5, 0),
            5,
            1,
        ),
        crash("check:1", copied.clone(), (20, 20, 0), 20, 1),
        crash("check:2", checked(1), (20, 20, 0), 20, 1),
        Crash {
            lock: Some("begin; select 1 from jobs for update"),
            ..crash("lock_job", checked(2), (20, 20, 0), 20, 1)
        },
        Crash {
            lock: Some("select pg_advisory_lock(42)"),
            ..crash("commit", checked(2), (20, 20, 0), 20, 1)
        },
        crash(
            "end",
            "20 Migrated; listed: 2; checked: 2; mailbox Completed and listed; item done, attempt 0; job Completed"
                .into(),
            (20, 20, 0),
            20,
            1,
        ),
    ]
}

#[tokio::test]
async fn g17_every_crash_point_ends_with_each_message_once() {
    let mut wrong = Vec::new();
    for (index, crash) in crashes().into_iter().enumerate() {
        let point = format!("point {}, {}", index + 1, crash.at);
        // Every point runs, also after a wrong one. The panic has printed what was wrong.
        let done = AssertUnwindSafe(crash_and_finish(&point, crash));
        if done.catch_unwind().await.is_err() {
            wrong.push(point);
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}

async fn crash_and_finish(point: &str, crash: Crash) {
    let (db, job) = one_job().await;
    if crash.at == "commit" {
        let trigger = sqlx::raw_sql(WAITS_FOR_PARENT).execute(&db.pool);
        trigger.await.unwrap();
    }
    // The next claim uses an attempt, and `STATE` shows it: a busy computer must not end this lease.
    let mut more = vec![(LEASE, "60000"), (GUARD, "15000")];
    let mut worker;
    let mut held = None;
    if let Some(lock) = crash.lock {
        let mut session = db.pool.acquire().await.unwrap();
        sqlx::raw_sql(lock).execute(&mut *session).await.unwrap();
        let pid = sqlx::query_scalar::<_, i32>("select pg_backend_pid()");
        let pid = pid.fetch_one(&mut *session).await.unwrap();
        held = Some(session);
        worker = Worker::start(&db, 0, 20, &more);
        // For this lock, not for any: its own queries can wait for each other too, for a moment.
        let waits =
            "select exists (select 1 from pg_stat_activity where $1 = any(pg_blocking_pids(pid)))";
        until(point, async || {
            let waits = sqlx::query_scalar::<_, bool>(waits).bind(pid);
            waits.fetch_one(&db.pool).await.unwrap()
        })
        .await;
        if crash.at == "lock_job" {
            // The job comes before the item (CONTRACTS section 5, lock order). Each save holds the item for
            // a moment, so this asks again.
            let free = "select exists (select 1 from work where kind = 'mailbox'
                                       for update skip locked)";
            until("a free item", async || ask(&db, free).await).await;
        }
    } else {
        more.push((STOP_AT, crash.at));
        worker = Worker::start(&db, 0, 20, &more);
        worker.says(&format!("at {}", crash.at)).await;
    }
    assert!(worker.is_alive(), "{point}");
    worker.kill();
    let state: String = ask(&db, STATE).await;
    let left = totals(&db.pool).await;
    println!("{point}: {state}; at the destination {left:?}");
    assert_eq!((state, left), (crash.state, crash.left), "{point}");
    if let Some(session) = held {
        // Closed, not given back: the lock ends with its session.
        session.close().await.unwrap();
    }
    end_leases(&db).await;

    if crash.at == "end" {
        // Ten looks at the queue: the next worker finds nothing to do.
        let rows = "select to_jsonb(j)::text || to_jsonb(m)::text from jobs j, mailboxes m";
        let before: String = ask(&db, rows).await;
        let idle = start(engine(&db, durable(&db.pool, 20)));
        sleep(10 * FAST.poll).await;
        idle.stop().await;
        assert_eq!(ask::<String>(&db, rows).await, before);
    }
    // The dead worker was done with folder 1: a worker that reads it again in this step stops there for ever.
    let trap = crash.at.strip_suffix(":2").map(|step| format!("{step}:1"));
    let next = Durable {
        stop_at: trap,
        ..durable(&db.pool, 20)
    };
    let status = finish(&db, job, next).await;
    let end = totals(&db.pool).await;
    let (by_child, _) = by_child(&db).await;
    println!("{point}: {status:?} with {end:?}, {by_child} by the dead worker");
    assert_eq!((status, end), (JobStatus::Completed, crash.end), "{point}");
    assert_eq!(by_child, crash.by_child, "{point}");
    let rows: i64 = ask(&db, "select count(*) from ledger").await;
    assert_eq!((rows, ask::<i64>(&db, MIGRATED).await), (20, 20), "{point}");
    assert_eq!(at_home(&db).await, [12, 8], "{point}");
    let numbers = "select string_agg(concat_ws(' ', source_count, dest_found, dest_missing), ', ' order by id)
                   from folders where verified_run = 1";
    assert_eq!(
        ask::<String>(&db, numbers).await,
        "12 12 0, 8 8 0",
        "{point}"
    );
    let writes = "select attempts from ledger where source_ref = '5'";
    assert_eq!(ask::<i32>(&db, writes).await, crash.writes, "{point}");
}

#[tokio::test]
async fn killed_at_random_moments_every_message_arrives_once() {
    let seed = env::var("CRASH_SEED").map_or_else(
        |_| Uuid::now_v7().as_u64_pair().1,
        |seed| seed.parse().unwrap(),
    );
    println!("CRASH_SEED={seed}");
    let (db, job) = one_job().await;
    // The first child waits for an old lease too, as all the others do.
    let old = queue::claim(db.store.pool(), "old", SHORT_LEASE.lease, Some(job)).await;
    assert!(old.unwrap().is_some());
    // Five kills are certain, unless a kill itself comes late. A child copies four messages at once and
    // each takes 96 ms, so it files 76 at most in the 1.8 s after `up`, and five of them 380 of the 400.
    // That holds also when a child starts so slowly that the old lease has ended before `up`. Else it
    // waits up to 1 s for that lease.
    let mut kills = 0;
    for turn in 0..10 {
        let mut random = DefaultHasher::new();
        (seed, turn).hash(&mut random);
        let mut worker = Worker::start(&db, 96, 400, &[(COPIES, "4")]);
        worker.says("up").await;
        sleep(ms(1100 + random.finish() % 701)).await;
        if !worker.is_alive() {
            // The job is over: nobody is left to kill.
            assert!(worker.process.wait().unwrap().success());
            break;
        }
        worker.kill();
        kills += 1;
        let copied = totals(&db.pool).await;
        println!("kill {kills}: {copied:?} at the destination");
    }
    assert!(kills >= 5, "only {kills} real kills");

    let status = finish(&db, job, durable(&db.pool, 400)).await;
    let (filed, distinct, drafts) = totals(&db.pool).await;
    println!("{kills} real kills, {filed} messages, {distinct} distinct, {drafts} drafts");
    assert_eq!((filed, distinct), (400, 400));
    assert_eq!(status, JobStatus::Completed);
}

/// Stops a worker that has message 6 in its hands and wakes it when the next worker has claimed the
/// mailbox. What the sleeper had written then, what it has written at the end, and `totals`.
/// `end_lease`: the test ends the lease of the sleeper, else its time does.
#[cfg(unix)]
async fn freeze(
    more: &[(&str, &str)],
    end_lease: bool,
) -> ((i64, i64), (i64, i64), (i64, i64, i64)) {
    let (db, job) = one_job().await;
    let more = [&[(STOP_AT, "entry:6")], more].concat();
    let mut worker = Worker::start(&db, 0, 20, &more);
    worker.says("at entry:6").await;
    // A worker that sleeps inside a transaction keeps its row locked until the database ends the
    // transaction after 30 s. That is a test of its own in `queue.rs`, so here it sleeps outside of one.
    let open = "select query from pg_stat_activity where datname = current_database()
                and backend_type = 'client backend' and xact_start is not null and pid <> pg_backend_pid()";
    let since = Instant::now();
    loop {
        worker.signal("-STOP");
        sleep(ms(20)).await;
        let open = sqlx::query_scalar::<_, String>(open).fetch_optional(&db.pool);
        let Some(query) = open.await.unwrap() else {
            break;
        };
        println!("stopped inside a transaction, once more: {query}");
        assert!(
            since.elapsed() < ms(30_000),
            "for 30 s the worker was inside a transaction at every stop: {query}"
        );
        worker.signal("-CONT");
        sleep(ms(10)).await;
    }
    if end_lease {
        end_leases(&db).await;
    }
    go(&db.pool).await;

    let ends = Durable {
        delay: ms(50),
        ..durable(&db.pool, 20)
    };
    let next = start(engine(&db, ends));
    let mine = format!(":{}", std::process::id());
    let owner = "select coalesce(lease_owner, '') from work where kind = 'mailbox'";
    let is_mine = async || ask::<String>(&db, owner).await.ends_with(&mine);
    until("a claim by the next worker", is_mine).await;
    let before = by_child(&db).await;
    worker.signal("-CONT");

    assert_eq!(next.end(&db, job).await, JobStatus::Completed);
    // It is awake: it sees the end of the job and leaves by itself.
    let wait = async {
        while worker.is_alive() {
            sleep(ms(10)).await;
        }
    };
    timeout(ms(30_000), wait).await.unwrap();
    assert!(worker.process.wait().unwrap().success());
    (before, by_child(&db).await, totals(&db.pool).await)
}

#[cfg(unix)]
#[tokio::test]
async fn a_frozen_worker_writes_nothing_after_waking() {
    let (before, after, totals) = freeze(&[], false).await;
    assert_eq!((before, after), ((5, 5), (5, 5)));
    assert_eq!(totals, (20, 20, 0));
}

/// The guard of this worker never fires, so only the fence of its transactions can stop it.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_that_missed_the_end_of_its_lease_files_nothing() {
    // The lease is long, so that it cannot end before the worker is frozen.
    let (before, after, totals) = freeze(&[(LEASE, "60000"), (GUARD, "3600000")], true).await;
    // It was awake and made a draft. The ledger did not take its id, so nothing was filed.
    assert_eq!((before, after), ((5, 5), (6, 5)));
    assert_eq!(totals, (20, 20, 1));
}

#[tokio::test]
async fn g96_two_engines_finish_one_batch_with_only_the_connectors_replaced() {
    let db = db().await;
    create(&db.pool).await;
    let pairs: Vec<_> = (0..10)
        .map(|n| {
            (
                format!("a{n}@old.example.com"),
                format!("x{n}@new.example.com"),
            )
        })
        .collect();
    let pairs: Vec<_> = pairs
        .iter()
        .map(|(a, x)| (a.as_str(), x.as_str()))
        .collect();
    let job = approved(&db, &pairs).await;
    let mut engines = Vec::new();
    for writer in ["one", "two"] {
        let ends = Durable {
            writer: writer.into(),
            // A mailbox takes 5 s: the pause, seen after 2 s at most, comes in the middle of it.
            delay: ms(250),
            ..durable(&db.pool, 20)
        };
        let settings = EngineSettings {
            max_mailboxes: 2,
            ..EngineSettings::default()
        };
        // `store` makes its own `key_wrapper` and calls `Store::connect`.
        engines.push(start(Engine::new(
            store(&db.pool).await,
            Arc::new(ends),
            None,
            settings,
            RetentionSettings::default(),
            "http://localhost:8080".into(),
        )));
    }
    // 5 of each mailbox at work, so two looks at the wish are left before one of them ends.
    until("20 messages", async || totals(&db.pool).await.0 >= 20).await;
    db.store.pause(db.me, job).await.unwrap();
    let leased = "select count(*) = 0 from work where state = 'leased'";
    until("no leased item", async || ask(&db, leased).await).await;
    let (paused, ..) = totals(&db.pool).await;
    let halves = "select count(*) from
                  (select from outside.mail group by mailbox having count(*) < 20) half";
    let halves: i64 = ask(&db, halves).await;
    assert!(
        halves > 0,
        "{paused} messages, and no mailbox stopped half way"
    );
    db.store.resume(db.me, job).await.unwrap();

    // What is left takes about 12 s, and more on a busy machine.
    let ended = "select finished_at is not null from jobs";
    until_in(ms(60_000), "the end", async || ask(&db, ended).await).await;
    for engine in engines {
        assert_eq!(engine.end(&db, job).await, JobStatus::Completed);
    }
    let (filed, distinct, drafts) = totals(&db.pool).await;
    println!("{paused} at the pause with {halves} mailboxes half done, {filed} at the end");
    assert_eq!((filed, distinct, drafts), (200, 200, 0));
    let each = "select array_agg(n) from
                (select count(*) n from outside.mail group by mailbox) each";
    assert_eq!(ask::<Vec<i64>>(&db, each).await, [20; 10]);
    let writers = "select array_agg(distinct writer order by writer) from outside.mail";
    assert_eq!(ask::<Vec<String>>(&db, writers).await, ["one", "two"]);
}

#[tokio::test]
async fn a_paused_run_stops_and_goes_on_with_each_message_once() {
    let (db, job) = one_job().await;
    let ends = Durable {
        delay: ms(5),
        ..durable(&db.pool, 200)
    };
    let run = start(engine(&db, ends));
    until("50 messages", async || totals(&db.pool).await.0 >= 50).await;
    db.store.pause(db.me, job).await.unwrap();
    let held = "select state = 'held' from work where kind = 'mailbox'";
    until("a held item", async || ask(&db, held).await).await;
    let paused = totals(&db.pool).await;
    assert!(paused.0 < 200, "{paused:?}");
    sleep(ms(500)).await;
    assert_eq!(totals(&db.pool).await, paused);
    db.store.resume(db.me, job).await.unwrap();

    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    assert_eq!(totals(&db.pool).await, (200, 200, 0));
}

/// Breaks the table `ledger` in the first call of `source`, repairs it in the fourth.
struct Shaky {
    ends: Durable,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ConnectorFactory for Shaky {
    async fn source(&self, at: &Endpoint) -> Result<Box<dyn MailSource>, MailError> {
        // One column, not the table: a claim counts the rows before it opens the source, so without the
        // table there would be no fourth call.
        let sql = match self.calls.fetch_add(1, Ordering::Relaxed) + 1 {
            1 => "alter table ledger rename column source_ref to away",
            4 => "alter table ledger rename column away to source_ref",
            _ => "select 1",
        };
        sqlx::query(sql).execute(&self.ends.pool).await.unwrap();
        self.ends.source(at).await
    }

    async fn destination(&self, at: &Endpoint) -> Result<Box<dyn MailDestination>, MailError> {
        self.ends.destination(at).await
    }

    async fn probe(&self, side: Side, at: &Endpoint) -> Result<Probe, MailError> {
        self.ends.probe(side, at).await
    }
}

#[tokio::test]
async fn g136_database_errors_right_after_the_claim_do_not_strand_the_mailbox() {
    let (db, job) = one_job().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let ends = Shaky {
        ends: durable(&db.pool, 20),
        calls: calls.clone(),
    };
    let run = start(engine(&db, ends));
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    assert_eq!(totals(&db.pool).await, (20, 20, 0));
    assert_eq!(calls.load(Ordering::Relaxed), 4);
    // A Failed row stays Failed until the next run.
    assert_eq!(ask::<i64>(&db, MIGRATED).await, 20);
}

/// Here the very first look at the ledger fails, and so does the last one that would give the item back:
/// only the end of the lease brings the next claim.
#[tokio::test]
async fn g136_a_mailbox_claimed_without_the_ledger_is_copied_when_it_is_back() {
    let (db, job) = one_job().await;
    let rename = async |sql| sqlx::query(sql).execute(&db.pool).await.unwrap();
    rename("alter table ledger rename to away").await;
    let (store, ends) = (db.store.clone(), durable(&db.pool, 20));
    let run = start(engine_with(
        store,
        ends,
        EngineSettings::default(),
        SHORT_LEASE,
    ));
    let third = "select attempt >= 3 from work where kind = 'mailbox'";
    until("a third claim", async || ask(&db, third).await).await;
    rename("alter table away rename to ledger").await;
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    // A lease lost on a busy machine may leave a draft.
    let (filed, distinct, _) = totals(&db.pool).await;
    assert_eq!((filed, distinct), (20, 20));
}

#[tokio::test]
async fn wrk_new_16_raw_count_sees_a_duplicate() {
    let (db, job) = one_job().await;
    let mut worker = Worker::start(&db, 0, 20, &[(STOP_AT, "filed:5")]);
    worker.says("at filed:5").await;
    worker.kill();
    let blind = Durable {
        blind: true,
        ..durable(&db.pool, 20)
    };
    // It lists nothing, so the check finds none of the copies.
    assert_eq!(finish(&db, job, blind).await, JobStatus::Partial);
    assert_eq!(totals(&db.pool).await, (21, 20, 0));
}
