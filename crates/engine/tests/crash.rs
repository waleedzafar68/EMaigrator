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
    process::{Child, Command, Stdio, exit},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use async_trait::async_trait;
use common::{Db, FAST, approved, db, finished, settings, store};
use durable::{Durable, create, totals};
use emaigrator_connectors::{ConnectorFactory, Endpoint};
use emaigrator_core::{
    EngineSettings, JobStatus, MailDestination, MailError, MailSource, Probe, RetentionSettings,
    Side,
};
use emaigrator_engine::{Engine, Store, StoreError, Timing, queue};
use secrecy::ExposeSecret;
use sqlx::{PgPool, postgres::PgPoolOptions};
use tokio::{
    sync::mpsc::{UnboundedReceiver, unbounded_channel},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
/// What a worker process gets from the test that starts it.
const DATABASE: &str = "CRASH_DATABASE";
const STOP_AT: &str = "CRASH_STOP_AT";
const DELAY: &str = "CRASH_DELAY_MS";
const MESSAGES: &str = "CRASH_MESSAGES";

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
    let number = |name| env::var(name).unwrap().parse::<usize>().unwrap();
    let pool = PgPoolOptions::new().max_connections(2);
    let pool = pool.connect(&url).await.unwrap();
    let ends = Durable {
        writer: "child".into(),
        stop_at: env::var(STOP_AT).ok(),
        delay: ms(number(DELAY) as u64),
        ..durable(&pool, number(MESSAGES))
    };
    let job = "select id from jobs";
    let job = sqlx::query_scalar(job).fetch_one(&pool).await.unwrap();
    let engine = engine(store(&pool).await, ends.clone(), FAST);
    println!("up");
    let ended = engine.run_job(job, CancellationToken::new()).await;
    // The job may be over before this process begins. Every other error is a fault.
    let is_over = matches!(ended, Ok(_) | Err(StoreError::InvalidState(_)));
    assert!(is_over, "{ended:?}");
    // The last crash point: the job is committed.
    ends.stop("end").await;
}

struct Worker {
    process: Child,
    lines: UnboundedReceiver<String>,
}

impl Worker {
    fn start(db: &Db, stop_at: Option<&str>, delay: u64, messages: usize) -> Self {
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", "child_worker", "--nocapture"])
            .env(DATABASE, settings(&db.pool).url.expose_secret())
            .env(DELAY, delay.to_string())
            .env(MESSAGES, messages.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(point) = stop_at {
            command.env(STOP_AT, point);
        }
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

fn engine(store: Store, ends: impl ConnectorFactory + 'static, timing: Timing) -> Arc<Engine> {
    Engine::with_timing(
        store,
        Arc::new(ends),
        None,
        EngineSettings::default(),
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
    start(engine(db.store.clone(), ends, FAST))
        .end(db, job)
        .await
}

// ---------- what the tests ask ----------

/// Asks every 10 ms. Fails after 40 s.
async fn until(what: &str, check: impl AsyncFn() -> bool) {
    let wait = async {
        while !check().await {
            sleep(ms(10)).await;
        }
    };
    let came = timeout(ms(40_000), wait).await;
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

/// An approved job with one mailbox, and the empty destination.
async fn one_job() -> (Db, Uuid) {
    let db = db().await;
    create(&db.pool).await;
    let job = approved(&db, &[A]).await;
    (db, job)
}

const MIGRATED: &str = "select count(*) from ledger where status = 'Migrated'";
/// Drafts too.
const BY_CHILD: &str = "select count(*) from outside.mail where writer = 'child'";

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

fn crashes() -> [Crash; 10] {
    let copied = format!("20 Migrated; {LISTED}");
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
        Crash {
            lock: Some("begin; select 1 from jobs for update"),
            ..crash("lock_job", copied.clone(), (20, 20, 0), 20, 1)
        },
        Crash {
            lock: Some("select pg_advisory_lock(42)"),
            ..crash("commit", copied, (20, 20, 0), 20, 1)
        },
        crash(
            "end",
            "20 Migrated; listed: 2; mailbox Completed and listed; item done, attempt 0; job Completed"
                .into(),
            (20, 20, 0),
            20,
            1,
        ),
    ]
}

#[tokio::test]
async fn g17_every_crash_point_ends_with_each_message_once() {
    // Every point runs, also after a wrong one.
    let mut wrong = Vec::new();
    for (index, crash) in crashes().into_iter().enumerate() {
        let point = format!("point {}, {}", index + 1, crash.at);
        let (db, job) = one_job().await;
        if crash.at == "commit" {
            let trigger = sqlx::raw_sql(WAITS_FOR_PARENT).execute(&db.pool);
            trigger.await.unwrap();
        }
        let mut worker;
        let mut held = None;
        if let Some(lock) = crash.lock {
            let mut session = db.pool.acquire().await.unwrap();
            sqlx::raw_sql(lock).execute(&mut *session).await.unwrap();
            held = Some(session);
            worker = Worker::start(&db, None, 0, 20);
            // Of this database only: the other tests use the same server.
            let waits = "select (select count(*) from ledger where status = 'Migrated') = 20
                and exists (select 1 from pg_locks join pg_stat_activity using (pid)
                            where not granted and pg_stat_activity.datname = current_database())";
            until(&point, async || ask(&db, waits).await).await;
        } else {
            worker = Worker::start(&db, Some(crash.at), 0, 20);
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

        if crash.at == "end" {
            // Ten looks at the queue: the next worker finds nothing to do.
            let rows = "select to_jsonb(j)::text || to_jsonb(m)::text from jobs j, mailboxes m";
            let before: String = ask(&db, rows).await;
            let idle = start(engine(db.store.clone(), durable(&db.pool, 20), FAST));
            sleep(10 * FAST.poll).await;
            idle.stop().await;
            assert_eq!(ask::<String>(&db, rows).await, before);
        }
        // Folder 1 was listed before the kill: a worker that lists it again stops there for ever.
        let trap = (crash.at == "list:2").then(|| "list:1".to_owned());
        let next = Durable {
            stop_at: trap,
            ..durable(&db.pool, 20)
        };
        let status = finish(&db, job, next).await;
        let end = totals(&db.pool).await;
        let rows: i64 = ask(&db, "select count(*) from ledger").await;
        let migrated: i64 = ask(&db, MIGRATED).await;
        let by_child: i64 = ask(&db, BY_CHILD).await;
        let writes = "select attempts from ledger where source_ref = '5'";
        let writes: i32 = ask(&db, writes).await;
        println!("{point}: {status:?} with {end:?}, {by_child} by the dead worker");
        let seen = (status, end, rows, migrated, by_child, writes);
        let right = (
            JobStatus::Completed,
            crash.end,
            20,
            20,
            crash.by_child,
            crash.writes,
        );
        if seen != right {
            wrong.push(format!("{point}: {seen:?}, not {right:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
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
    let old = queue::claim(db.store.pool(), "old", FAST.lease, Some(job)).await;
    assert!(old.unwrap().is_some());
    // A child copies for 1.1 s at most: 1.8 s less what is left of the old lease. So five of them cannot
    // finish 400 messages at 15 ms each, and there are always five kills or more.
    let mut kills = 0;
    for turn in 0..10 {
        let mut random = DefaultHasher::new();
        (seed, turn).hash(&mut random);
        let mut worker = Worker::start(&db, None, 15, 400);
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

#[cfg(unix)]
#[tokio::test]
async fn a_frozen_worker_writes_nothing_after_waking() {
    let (db, job) = one_job().await;
    let mut worker = Worker::start(&db, None, 500, 20);
    // From here on it waits for 500 ms with message 6 in its hands.
    let sixth =
        "select exists (select 1 from ledger where source_ref = '6' and status = 'Writing')";
    until("message 6", async || ask(&db, sixth).await).await;
    worker.signal("-STOP");

    // A long lease: on a slow machine the sleeper could else claim the mailbox again, and rightly so.
    let timing = Timing {
        lease: ms(60_000),
        give_up: ms(45_000),
        ..FAST
    };
    let ends = Durable {
        delay: ms(50),
        ..durable(&db.pool, 20)
    };
    let next = start(engine(db.store.clone(), ends, timing));
    let mine = format!(":{}", std::process::id());
    let owner = "select coalesce(lease_owner, '') from work where kind = 'mailbox'";
    let is_mine = async || ask::<String>(&db, owner).await.ends_with(&mine);
    until("a claim by the next worker", is_mine).await;
    let before: i64 = ask(&db, BY_CHILD).await;
    assert!((5..20).contains(&before), "{before}");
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
    assert_eq!(ask::<i64>(&db, BY_CHILD).await, before);
    let (filed, distinct, _) = totals(&db.pool).await;
    assert_eq!((filed, distinct), (20, 20));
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
    until("50 messages", async || totals(&db.pool).await.0 >= 50).await;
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
    let run = start(engine(db.store.clone(), ends, FAST));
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
    let run = start(engine(db.store.clone(), ends, FAST));
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    assert_eq!(totals(&db.pool).await, (20, 20, 0));
    assert_eq!(calls.load(Ordering::Relaxed), 4);
    // A Failed row stays Failed until the next run.
    assert_eq!(ask::<i64>(&db, MIGRATED).await, 20);
}

#[tokio::test]
async fn wrk_new_16_raw_count_sees_a_duplicate() {
    let (db, job) = one_job().await;
    let mut worker = Worker::start(&db, Some("filed:5"), 0, 20);
    worker.says("at filed:5").await;
    worker.kill();
    let blind = Durable {
        blind: true,
        ..durable(&db.pool, 20)
    };
    assert_eq!(finish(&db, job, blind).await, JobStatus::Completed);
    assert_eq!(totals(&db.pool).await, (21, 20, 0));
}
