//! The engine behind a relay that loses or holds single statements on their way to PostgreSQL. A
//! connection that lost one stays open and silent, as after a failover. New connections work.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{
    Db, FAST, Fake, Log, SHORT_LEASE, TEST_KEY, approved, db, engine_on, finished, imap, keys, msg,
    ready, settings,
};
use emaigrator_connectors::ConnectionSpec;
use emaigrator_core::{EngineSettings, JobStatus, Side};
use emaigrator_engine::{Event, Store, StoreError, Timing};
use futures_util::StreamExt;
use sqlx::ConnectOptions;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy, sink},
    net::{TcpListener, TcpStream},
    sync::Notify,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const INBOX: &[&str] = &["Inbox"];

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[derive(Clone)]
enum Fate {
    /// The statement never arrives.
    Lost,
    /// It arrives, and the answer is lost.
    AnswerLost,
    /// It waits until the test lets it go.
    Held(Arc<Notify>),
    /// This text arrives instead of the one of the rule. Both have the same length.
    Changed(&'static str),
}

#[derive(Default)]
struct Rules {
    /// Text of a statement, how often, and what happens to it.
    fates: Vec<(String, usize, Fate)>,
    /// Statements that met their fate.
    met: usize,
}

#[derive(Clone, Default)]
struct Relay {
    rules: Arc<Mutex<Rules>>,
    /// From now on nothing passes at all, also on new connections.
    away: CancellationToken,
}

impl Relay {
    /// A store whose connections go through a new relay.
    async fn store(db: &Db) -> (Self, Store) {
        let relay = Self::default();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let real = db.pool.connect_options();
        let server = (real.get_host().to_owned(), real.get_port());
        let accept = relay.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let server = TcpStream::connect(server.clone()).await.unwrap();
                tokio::spawn(accept.clone().pass(client, server));
            }
        });
        let mut through = settings(&db.pool);
        let url = (*real).clone().host("127.0.0.1").port(port).to_url_lossy();
        through.url = url.to_string().into();
        let store = Store::connect(&through, keys(TEST_KEY, &[]).await).await;
        (relay, store.unwrap())
    }

    /// The next `times` statements of this file name, each on another connection: `sqlx` sends the text
    /// of a statement once for each connection.
    fn set(&self, statement: &str, times: usize, fate: Fate) {
        self.on(&format!("-- prepare {statement}"), times, fate);
    }

    /// The same for a statement that holds this text.
    fn on(&self, text: &str, times: usize, fate: Fate) {
        let rule = (text.to_owned(), times, fate);
        self.rules.lock().unwrap().fates.push(rule);
    }

    fn met(&self) -> usize {
        self.rules.lock().unwrap().met
    }

    /// Writes a `Changed` text into the bytes.
    fn fate(&self, bytes: &mut [u8]) -> Option<Fate> {
        let mut rules = self.rules.lock().unwrap();
        let place = |text: &str| {
            let mut parts = bytes.windows(text.len());
            parts.position(|part| part == text.as_bytes())
        };
        let mut found = rules.fates.iter_mut().filter(|(_, times, _)| *times > 0);
        let (at, times, fate) =
            found.find_map(|(text, times, fate)| Some((place(text)?, times, fate)))?;
        *times -= 1;
        let fate = fate.clone();
        if let Fate::Changed(new) = fate {
            bytes[at..at + new.len()].copy_from_slice(new.as_bytes());
        }
        rules.met += 1;
        Some(fate)
    }

    async fn pass(self, client: TcpStream, server: TcpStream) {
        let (mut from_client, mut to_client) = client.into_split();
        let (mut from_server, mut to_server) = server.into_split();
        let there = async {
            let mut bytes = vec![0; 64 * 1024];
            loop {
                let length = from_client.read(&mut bytes).await.unwrap_or(0);
                if length == 0 {
                    return None;
                }
                let sent = &mut bytes[..length];
                match self.fate(sent) {
                    Some(Fate::Held(go)) => go.notified().await,
                    Some(Fate::AnswerLost) => return Some(sent.to_vec()),
                    Some(Fate::Lost) => return Some(vec![]),
                    Some(Fate::Changed(_)) | None => {}
                }
                if to_server.write_all(sent).await.is_err() {
                    return None;
                }
            }
        };
        let last = tokio::select! {
            last = there => last,
            _ = copy(&mut from_server, &mut to_client) => None,
            () = self.away.cancelled() => Some(vec![]),
        };
        let Some(last) = last else { return };
        if !last.is_empty() {
            to_server.write_all(&last).await.unwrap();
            sleep(ms(200)).await;
        }
        // The server is gone, with its locks. Nobody tells the client.
        drop((from_server, to_server));
        _ = copy(&mut from_client, &mut sink()).await;
        drop(to_client);
    }
}

/// Copies three messages while this happens to a statement, and gives the log.
async fn copied(statement: &str, times: usize, then: Fate) -> String {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, (1..=3).map(msg).collect());
    let job = approved(&db, &[A]).await;
    let (relay, store) = Relay::store(&db).await;
    relay.set(statement, times, then);
    let log = Log::default();
    let guard = log.catch();
    let stop = CancellationToken::new();
    let engine = engine_on(&store, &fake, EngineSettings::default(), SHORT_LEASE);
    let run = tokio::spawn(engine.run(stop.clone()));
    assert_eq!(
        finished(&db, job).await,
        JobStatus::Completed,
        "{statement}"
    );
    stop.cancel();
    run.await.unwrap().unwrap();
    drop(guard);
    assert_eq!(fake.mail_in(A.1, INBOX).len(), 3, "{statement}");
    assert_eq!(relay.met(), times, "{statement}");
    log.text()
}

#[tokio::test]
async fn a_silent_connection_does_not_stop_the_claim_loop() {
    for (statement, fate) in [
        ("bury", Fate::Lost),
        ("dead_open", Fate::Lost),
        ("claim_small(", Fate::Lost),
        ("claim(", Fate::Lost),
        ("claim(", Fate::AnswerLost),
    ] {
        let log = copied(statement, 1, fate).await;
        let lines = log.matches("the queue is out of reach").count();
        assert_eq!(lines, 1, "{statement}: {log}");
    }
}

#[tokio::test]
async fn a_silent_connection_keeps_no_mailbox() {
    for (statement, fate) in [
        ("unit", Fate::Lost),
        ("open_rows", Fate::Lost),
        ("finish_row", Fate::Lost),
        ("lock_job", Fate::Lost),
    ] {
        copied(statement, 1, fate).await;
    }
}

#[tokio::test]
async fn a_progress_that_is_not_saved_stops_nothing() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, (1..=3).map(msg).collect());
    let job = approved(&db, &[A]).await;
    let (relay, store) = Relay::store(&db).await;
    relay.set("save_progress", 1, Fate::Lost);
    let block = fake.block("write 2");
    // The lost query ends with the lease, and a computer that stands still for a moment keeps it.
    let timing = Timing {
        lease: ms(5_000),
        give_up: ms(4_500),
        ..FAST
    };
    let log = Log::default();
    let guard = log.catch();
    let stop = CancellationToken::new();
    let engine = engine_on(&store, &fake, EngineSettings::default(), timing);
    let run = tokio::spawn(engine.run(stop.clone()));
    block.reached().await;
    let saved = "select total from mailboxes where job_id = $1";
    let wait = async {
        loop {
            let total = sqlx::query_scalar::<_, i32>(saved).bind(job);
            if total.fetch_one(&db.pool).await.unwrap() == 3 {
                return;
            }
            sleep(ms(20)).await;
        }
    };
    timeout(ms(10_000), wait).await.unwrap();
    drop(block);
    assert_eq!(finished(&db, job).await, JobStatus::Completed);
    stop.cancel();
    run.await.unwrap().unwrap();
    drop(guard);
    let log = log.text();
    assert_eq!(log.matches("the progress is not saved").count(), 1, "{log}");
    assert!(!log.contains("the work on a mailbox stops"), "{log}");
    assert_eq!(fake.sign_ins().len(), 1);
}

/// A scan runs longer than one lease, so no limit is around it: each of its queries needs its own.
#[tokio::test]
async fn a_silent_connection_does_not_hold_a_scan() {
    // The first `job_get` is the look before the scan, the second one is the scan's. In the last case
    // the job has a newer scan number, and the item is only ended.
    for (statement, times, out_of_date) in [
        ("job_get", 2, false),
        ("mailboxes_of", 1, false),
        ("connections_of", 1, false),
        ("lock_job", 1, false),
        ("complete", 1, true),
    ] {
        let (db, fake) = (db().await, Fake::new());
        fake.put(A.0, INBOX, vec![msg(1)]);
        let job = ready(&db, &[A]).await;
        db.store.start_preflight(db.me, job).await.unwrap();
        if out_of_date {
            let newer = "update jobs set preflight_no = preflight_no + 1 where id = $1";
            sqlx::query(newer)
                .bind(job)
                .execute(&db.pool)
                .await
                .unwrap();
        }
        let (relay, store) = Relay::store(&db).await;
        relay.set(statement, times, Fate::Lost);
        let stop = CancellationToken::new();
        let engine = engine_on(&store, &fake, EngineSettings::default(), SHORT_LEASE);
        let run = tokio::spawn(engine.run(stop.clone()));
        let done = "select state = 'done' from work where job_id = $1 and kind = 'preflight'";
        let wait = async {
            while !sqlx::query_scalar::<_, bool>(done)
                .bind(job)
                .fetch_one(&db.pool)
                .await
                .unwrap()
            {
                sleep(ms(20)).await;
            }
        };
        let ended = timeout(ms(15_000), wait).await;
        assert!(ended.is_ok(), "{statement}: the scan hangs");
        stop.cancel();
        run.await.unwrap().unwrap();
        assert_eq!(relay.met(), times, "{statement}");
        let status = db.store.job(db.me, job).await.unwrap().status;
        let expected = if out_of_date {
            JobStatus::PreFlight
        } else {
            JobStatus::AwaitingApproval
        };
        assert_eq!(status, expected, "{statement}");
    }
}

#[tokio::test]
async fn silent_connections_give_their_places_in_the_pool_back() {
    // The pool has 5, and the listener keeps one.
    copied("bury", 5, Fate::Lost).await;
}

#[tokio::test]
async fn run_job_returns_in_time_without_a_database() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, (1..=3).map(msg).collect());
    let job = approved(&db, &[A]).await;
    let (relay, store) = Relay::store(&db).await;
    let block = fake.block("write 2");
    let stop = CancellationToken::new();
    let engine = engine_on(&store, &fake, EngineSettings::default(), SHORT_LEASE);
    let run = tokio::spawn(engine.run_job(job, stop.clone()));
    block.reached().await;
    relay.away.cancel();
    // Longer than a lease, so that the loop hangs in a round.
    sleep(ms(1_500)).await;
    let stopped = Instant::now();
    stop.cancel();
    let ended = timeout(ms(20_000), run).await.unwrap().unwrap();
    assert!(ended.is_err());
    let took = stopped.elapsed();
    assert!(took < SHORT_LEASE.shutdown + ms(5_500), "{took:?}");
}

#[tokio::test]
async fn an_engine_without_a_database_ends_after_ten_leases() {
    let short = Timing {
        lease: ms(500),
        heartbeat: ms(100),
        give_up: ms(350),
        ..FAST
    };
    let ends = async |only_job| {
        let (db, fake) = (db().await, Fake::new());
        fake.put(A.0, INBOX, vec![msg(1)]);
        let job = approved(&db, &[A]).await;
        let (relay, store) = Relay::store(&db).await;
        // A message is in progress, and never let go.
        let block = fake.block("write 1");
        let engine = engine_on(&store, &fake, EngineSettings::default(), short);
        let stop = CancellationToken::new();
        let run = async {
            if only_job {
                engine.run_job(job, stop).await.map(drop)
            } else {
                engine.run(stop).await
            }
        };
        let silence = async {
            block.reached().await;
            // The ten leases count from the first failed round, not from the start.
            sleep(short.lease * 5).await;
            relay.away.cancel();
            Instant::now()
        };
        let both = async {
            let (ended, since) = tokio::join!(run, silence);
            (ended, since.elapsed())
        };
        let (ended, took) = timeout(ms(20_000), both).await.unwrap();
        assert!(matches!(ended, Err(StoreError::Database(_))), "{ended:?}");
        // The first round fails a lease after the silence. The end is seen when a round ends.
        assert!(
            took > short.lease * 9 && took < short.lease * 14,
            "{took:?}"
        );
    };
    let log = Log::default();
    let guard = log.catch();
    tokio::join!(ends(false), ends(true));
    drop(guard);
    let log = log.text();
    assert_eq!(log.matches("the engine ends").count(), 2, "{log}");
}

/// As after Ctrl+Z and `fg`, or a laptop that slept: the round in progress fails, the database is fine.
#[tokio::test]
async fn an_engine_that_stood_still_goes_on() {
    let short = Timing {
        lease: ms(200),
        ..FAST
    };
    let (db, fake) = (db().await, Fake::new());
    let (relay, store) = Relay::store(&db).await;
    let go = Arc::new(Notify::new());
    relay.set("bury", 1, Fate::Held(go.clone()));
    let log = Log::default();
    let guard = log.catch();
    let stop = CancellationToken::new();
    let engine = engine_on(&store, &fake, EngineSettings::default(), short);
    let run = tokio::spawn(engine.run(stop.clone()));
    let failed = async || {
        while !log.text().contains("out of reach") {
            sleep(ms(10)).await;
        }
    };
    while relay.met() == 0 {
        sleep(ms(5)).await;
    }
    // Nothing else runs on this thread in the meantime.
    std::thread::sleep(short.lease * 11);
    timeout(ms(10_000), failed()).await.unwrap();
    go.notify_one();
    sleep(short.lease * 2).await;
    assert!(!run.is_finished(), "{}", log.text());
    stop.cancel();
    run.await.unwrap().unwrap();
    drop(guard);
    let log = log.text();
    assert_eq!(log.matches("the queue is out of reach").count(), 1, "{log}");
}

#[tokio::test]
async fn run_job_ends_when_its_first_query_gets_no_answer() {
    let (db, fake) = (db().await, Fake::new());
    let job = approved(&db, &[A]).await;
    let (relay, store) = Relay::store(&db).await;
    relay.set("job_get", 1, Fate::Lost);
    let engine = engine_on(&store, &fake, EngineSettings::default(), SHORT_LEASE);
    let run = engine.run_job(job, CancellationToken::new());
    let ended = timeout(ms(10_000), run).await.unwrap();
    assert!(matches!(ended, Err(StoreError::Database(_))), "{ended:?}");
}

#[tokio::test]
async fn a_connection_test_that_meets_a_save_tests_the_new_connection() {
    let (db, fake) = (db().await, Fake::new());
    let job = ready(&db, &[A]).await;
    let (relay, store) = Relay::store(&db).await;
    let go = Arc::new(Notify::new());
    relay.set("credential_for", 1, Fate::Held(go.clone()));
    let engine = engine_on(&store, &fake, EngineSettings::default(), FAST);
    let me = db.me;
    let test = tokio::spawn(async move { engine.test_connection(me, job, Side::From).await });
    let wait = async {
        while relay.met() == 0 {
            sleep(ms(10)).await;
        }
    };
    timeout(ms(10_000), wait).await.unwrap();
    let mut saved = imap(A.0);
    if let ConnectionSpec::Imap { host, .. } = &mut saved.spec {
        *host = "imap.other.example.com".into();
    }
    db.store.set_connection(db.me, job, saved).await.unwrap();
    go.notify_one();
    test.await.unwrap().unwrap().unwrap();
    assert_eq!(fake.journal(), ["probe a@old.example.com"]);
    // `save_test` stores a result only for the connection that is stored now.
    let ok = "select test_ok from connections where job_id = $1 and side = 'from'";
    let ok = sqlx::query_scalar::<_, Option<bool>>(ok).bind(job);
    assert_eq!(ok.fetch_one(&db.pool).await.unwrap(), Some(true));
}

/// A server on Windows refuses the value.
#[tokio::test]
async fn a_server_that_refuses_the_check_interval_is_named_once() {
    let db = db().await;
    let (relay, store) = Relay::store(&db).await;
    let mut held = vec![store.pool().acquire().await.unwrap()];
    relay.on("interval = '5s'", 3, Fate::Changed("interval = '-1'"));
    let log = Log::default();
    let guard = log.catch();
    for _ in 0..3 {
        let mut one = store.pool().acquire().await.unwrap();
        let interval = sqlx::query_scalar("show client_connection_check_interval");
        let interval: String = interval.fetch_one(&mut *one).await.unwrap();
        assert_eq!(interval, "0");
        held.push(one);
    }
    drop(guard);
    assert_eq!(relay.met(), 3);
    let log = log.text();
    // sqlx warns of each slow query of a busy computer.
    let warned = |line: &&str| line.contains(" WARN ") && !line.contains(" sqlx::");
    assert_eq!(log.lines().filter(warned).count(), 1, "{log}");
    assert_eq!(
        log.matches("does not take client_connection_check_interval")
            .count(),
        1,
        "{log}"
    );
}

#[tokio::test]
async fn a_connection_that_cannot_be_set_up_is_not_used() {
    let db = db().await;
    let (relay, store) = Relay::store(&db).await;
    let _held = store.pool().acquire().await.unwrap();
    let unknown = Fate::Changed("client_connection_check_intervaX");
    relay.on("client_connection_check_interval", usize::MAX, unknown);
    let another = timeout(ms(2_000), store.pool().acquire()).await;
    assert!(another.is_err());
    assert!(relay.met() > 0);
}

/// The program goes on, and so do the comments of the streams. Without a limit every page would show old numbers and
/// not say so.
#[tokio::test]
async fn a_silent_connection_ends_the_event_streams() {
    let db = db().await;
    let job = approved(&db, &[A]).await;
    let (relay, store) = Relay::store(&db).await;
    relay.set("mailboxes_of", 1, Fate::Lost);
    let log = Log::default();
    let guard = log.catch();
    let open = || store.events(db.me, Some(vec![job]));
    for mut stream in [open(), open()] {
        let ended = timeout(ms(60_000), stream.next()).await.unwrap();
        assert!(
            matches!(ended, Some(Err(StoreError::Database(_)))),
            "{ended:?}"
        );
        assert!(stream.next().await.is_none());
    }
    let mut stream = open();
    let first = timeout(ms(60_000), stream.next()).await.unwrap();
    let Some(Ok(Event::Snapshot(jobs))) = first else {
        panic!("{first:?}");
    };
    assert_eq!(jobs[0].view.job.id, job);
    // The look gave its place back. Only the listener keeps one.
    let pool = store.pool();
    let wait = async {
        while pool.size() as usize - pool.num_idle() > 1 {
            sleep(ms(20)).await;
        }
    };
    timeout(ms(60_000), wait).await.unwrap();
    drop(guard);
    let log = log.text();
    assert_eq!(log.matches("the event streams end").count(), 1, "{log}");
    for private in [&job.to_string(), A.0, A.1] {
        assert!(!log.contains(private), "{log}");
    }
}

#[tokio::test]
async fn a_listener_that_gets_no_answer_is_replaced() {
    let db = db().await;
    let job = approved(&db, &[A]).await;
    let (relay, store) = Relay::store(&db).await;
    let lost = ("LISTEN \"em_events\"".to_owned(), 1, Fate::Lost);
    relay.rules.lock().unwrap().fates.push(lost);
    let mut stream = store.events(db.me, Some(vec![job]));
    let mut next = async || timeout(ms(60_000), stream.next()).await.unwrap().unwrap();
    assert!(matches!(next().await, Ok(Event::Snapshot(_))));
    let change = async || {
        let change = "with m as (update mailboxes set migrated = migrated + 1) select pg_notify('em_events', '')";
        sqlx::query(change).execute(&db.pool).await.unwrap();
    };
    // The look every 5 s does not need it.
    change().await;
    assert!(matches!(next().await, Ok(Event::Progress(_))));
    assert_eq!(relay.met(), 1);
    // Once it rings again, a change takes no 5 s.
    let since = Instant::now();
    loop {
        let changed = Instant::now();
        change().await;
        assert!(matches!(next().await, Ok(Event::Progress(_))));
        if changed.elapsed() < ms(1_500) && since.elapsed() > ms(15_000) {
            break;
        }
        assert!(since.elapsed() < ms(120_000), "nobody rings");
    }
}

/// The job ends between two statements of the look. The end is told with everything that led to it, not before it.
#[tokio::test]
async fn a_look_shows_one_moment() {
    let db = db().await;
    let job = approved(&db, &[A]).await;
    let run = async |statement: &'static str| {
        sqlx::raw_sql(statement).execute(&db.pool).await.unwrap();
    };
    run("update jobs set status = 'Running'").await;
    let (relay, store) = Relay::store(&db).await;
    let go = Arc::new(Notify::new());
    relay.set("job_view", 1, Fate::Held(go.clone()));
    let mut stream = store.events(db.me, Some(vec![job]));
    let mut next = async || timeout(ms(60_000), stream.next()).await.unwrap().unwrap();
    let end = async {
        while relay.met() == 0 {
            sleep(ms(20)).await;
        }
        run("update mailboxes set migrated = 3; update jobs set status = 'Completed', version = version + 1").await;
        go.notify_one();
    };
    let (first, ()) = tokio::join!(next(), end);
    let Ok(Event::Snapshot(jobs)) = first else {
        panic!("{first:?}");
    };
    assert_eq!(jobs[0].view.job.status, JobStatus::Running);
    assert_eq!(jobs[0].view.counts.migrated, 0);
    let Ok(Event::Progress(last)) = next().await else {
        panic!("the last numbers are lost");
    };
    assert_eq!(last.mailbox.unwrap().counts.migrated, 3);
    assert!(matches!(
        next().await,
        Ok(Event::Status {
            status: JobStatus::Completed,
            ..
        })
    ));
}
