#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{sync::Arc, time::Duration};

use common::{
    Db, FAST, Fake, Log, Msg, SHORT_LEASE, account, db, engine, engine_on, msg, ready, ready_imap,
    run_to_end, scope,
};
use emaigrator_connectors::{ConnectionSpec, ConnectorFactory, Connectors, ImapTls};
use emaigrator_core::{
    AuthMethod, EngineSettings, ErrorClass, ErrorCode, Flags, FolderPath, GraphSettings,
    ImapSettings, IssueType, ItemKind, JobStatus, LimitSettings, MailError, ProviderId,
    RetentionSettings, Side, destination_limits,
};
use emaigrator_engine::{
    Engine, Job, NewConnection, Resolution, Scope, StoreError, Timing, control,
};
use emaigrator_testkit::{FakeGraph, FakeImap, Fault, message};
use sqlx::AssertSqlSafe;
use time::macros::datetime;
use tokio::{
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const B: (&str, &str) = ("b@old.example.com", "y@new.example.com");
const OLD: &str = A.0;
const DATE: &str = "11-Jan-2026 12:00:00 +0000";

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Real connectors against both fake servers. Each source user has the password `pw-<address>`.
struct World {
    db: Db,
    imap: FakeImap,
    graph: FakeGraph,
    connectors: Arc<dyn ConnectorFactory>,
}

async fn world(users: &[(&str, &str)]) -> World {
    let (db, imap, graph) = (
        db().await,
        FakeImap::start('/').await,
        FakeGraph::start().await,
    );
    for (source, dest) in users {
        imap.add_user(source, &format!("pw-{source}"));
        graph.add_mailbox(dest);
    }
    let settings = ImapSettings {
        allowed_private_hosts: vec!["localhost".into()],
        allowed_ports: vec![imap.port()],
        extra_ca_file: Some(imap.ca_file()),
    };
    // One session for each mailbox: a scan that keeps its own open blocks the next one.
    let limits = LimitSettings {
        imap_connections: 1,
        ..LimitSettings::default()
    };
    let graph_settings = GraphSettings::default();
    let connectors = Connectors::new(settings, graph_settings, limits, graph.urls()).unwrap();
    World {
        db,
        imap,
        graph,
        connectors,
    }
}

impl World {
    fn put(&self, user: &str, folder: &str, date: &str, size: usize) {
        let id = format!("<{}@example.com>", Uuid::now_v7().simple());
        let bare = message(Some(&id), "s", "", &[]).len();
        let mail = message(Some(&id), "s", &"x".repeat(size - bare), &[]);
        self.imap.append(user, folder, "", date, &mail);
    }

    fn engine(&self) -> Arc<Engine> {
        self.engine_with(FAST)
    }

    fn engine_with(&self, timing: Timing) -> Arc<Engine> {
        Engine::with_timing(
            self.db.store.clone(),
            self.connectors.clone(),
            None,
            emaigrator_core::EngineSettings::default(),
            RetentionSettings::default(),
            "http://localhost:8080".into(),
            timing,
        )
    }

    /// A job through the public functions, both sides tested.
    async fn job(&self, pairs: &[(&str, &str)], change: impl FnOnce(Scope) -> Scope) -> Uuid {
        let (store, me) = (&self.db.store, self.db.me);
        let job = store.create_job(self.db.tenant, None).await.unwrap().id;
        let (from, to) = (ProviderId::Imap, ProviderId::Graph);
        store.set_providers(me, job, from, to).await.unwrap();
        let spec = ConnectionSpec::Imap {
            host: "localhost".into(),
            port: self.imap.port(),
            tls: ImapTls::Implicit,
            account: Some(account(pairs[0].0)),
        };
        let source = NewConnection {
            side: Side::From,
            auth: AuthMethod::ImapBasic,
            spec: spec.clone(),
            secret: Some(format!("pw-{}", pairs[0].0).into()),
        };
        let dest = NewConnection {
            side: Side::To,
            auth: AuthMethod::GraphAppOAuth,
            spec: ConnectionSpec::Graph {
                tenant_id: FakeGraph::TENANT.into(),
                client_id: FakeGraph::CLIENT.into(),
                account: None,
            },
            secret: Some(FakeGraph::SECRET.into()),
        };
        store.set_connection(me, job, source).await.unwrap();
        store.set_connection(me, job, dest).await.unwrap();
        let scope = Scope {
            typed_for: Some((spec, AuthMethod::ImapBasic)),
            ..scope(pairs)
        };
        store.set_scope(me, job, change(scope)).await.unwrap();
        let engine = self.engine();
        for side in [Side::From, Side::To] {
            engine
                .test_connection(me, job, side)
                .await
                .unwrap()
                .unwrap();
        }
        job
    }

    /// `start_preflight`, then an engine until the scan has ended.
    async fn scan(&self, job: Uuid) -> Job {
        self.db
            .store
            .start_preflight(self.db.me, job)
            .await
            .unwrap();
        let running = start(self.engine());
        let ended = ended(&self.db, job).await;
        running.stop().await;
        ended
    }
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
    async fn stop(self) {
        self.stop.cancel();
        self.run.await.unwrap().unwrap();
    }
}

/// Asks every 10 ms. Fails after 20 s.
async fn until(what: &str, check: impl AsyncFn() -> bool) {
    let wait = async {
        while !check().await {
            sleep(ms(10)).await;
        }
    };
    let came = timeout(ms(20_000), wait).await;
    assert!(came.is_ok(), "never came: {what}");
}

async fn job_of(db: &Db, job: Uuid) -> Job {
    db.store.job(db.me, job).await.unwrap()
}

/// Waits until the job is not in pre-flight any more.
async fn ended(db: &Db, job: Uuid) -> Job {
    until("the end of the scan", async || {
        job_of(db, job).await.status != JobStatus::PreFlight
    })
    .await;
    job_of(db, job).await
}

/// State and attempt of each scan of the job, the oldest first.
async fn items(db: &Db, job: Uuid) -> String {
    let query = "select string_agg(state || ' ' || attempt, ', ' order by run_no) from work
                 where job_id = $1 and kind = 'preflight'";
    let text = sqlx::query_scalar::<_, Option<String>>(query)
        .bind(job)
        .fetch_one(&db.pool);
    text.await.unwrap().unwrap_or_default()
}

async fn change(db: &Db, job: Uuid, query: &str) {
    let query = sqlx::query(AssertSqlSafe(query.to_owned())).bind(job);
    query.execute(&db.pool).await.unwrap();
}

fn code(job: &Job) -> Option<&str> {
    job.error_code.as_ref().map(ErrorCode::as_str)
}

fn path(names: &[&str]) -> FolderPath {
    FolderPath(names.iter().map(|&name| name.to_owned()).collect())
}

/// How many commands began with this.
fn sent(imap: &FakeImap, start: &str) -> usize {
    let commands = imap.commands().into_iter();
    commands
        .filter(|command| command.starts_with(start))
        .count()
}

/// The lines of this level, without the warnings of sqlx: it has one for each slow query of a busy computer.
fn lines(log: &Log, level: &str) -> Vec<String> {
    let mark = format!(" {level} ");
    let text = log.text();
    let is_slow = |line: &str| level == "WARN" && line.contains(" sqlx::");
    let lines = text.lines().filter(|l| l.contains(&mark) && !is_slow(l));
    lines.map(str::to_owned).collect()
}

#[tokio::test]
async fn g10_a_queued_scan_ends_in_awaiting_approval() {
    let world = world(&[A]).await;
    for _ in 0..3 {
        world.put(OLD, "INBOX", DATE, 1_000);
    }
    let job = world.job(&[A], |scope| scope).await;
    let asked = world.graph.requests().len();
    let before = world.imap.commands().len();

    let found = world.scan(job).await;
    assert_eq!(found.status, JobStatus::AwaitingApproval);
    assert_eq!(found.plan.unwrap().estimate.message_count, 3);
    assert_eq!(items(&world.db, job).await, "done 1");
    // Nothing is written: both sides only read.
    for request in &world.graph.requests()[asked..] {
        assert!(request.starts_with("GET "), "not a read: {request}");
    }
    let reads = [
        "CAPABILITY",
        "AUTHENTICATE",
        "NAMESPACE",
        "LIST",
        "STATUS",
        "EXAMINE",
        "UID SEARCH",
        "UID FETCH",
        "LOGOUT",
    ];
    let commands = world.imap.commands();
    for command in &commands[before..] {
        assert!(
            reads.iter().any(|read| command.starts_with(read)),
            "not a read: {command}"
        );
    }

    // Queued while no engine runs: a restart loses nothing.
    let again = world.db.store.start_preflight(world.db.me, job).await;
    assert_eq!(again.unwrap().status, JobStatus::PreFlight);
    let running = start(world.engine());
    let found = ended(&world.db, job).await;
    running.stop().await;
    assert_eq!(found.status, JobStatus::AwaitingApproval);
    assert_eq!(items(&world.db, job).await, "done 1, done 1");
}

#[tokio::test]
async fn g11_a_failed_scan_sets_draft_with_a_code_and_one_log_line() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    world
        .imap
        .answer("AUTHENTICATE", 1, "NO [AUTHENTICATIONFAILED] no");
    let log = Log::default();
    let guard = log.catch();
    let found = world.scan(job).await;
    drop(guard);

    assert_eq!(found.status, JobStatus::Draft);
    assert_eq!(code(&found), Some("imap:auth-failed"));
    assert!(found.plan.is_none());
    assert_eq!(items(&world.db, job).await, "done 1");
    let errors = lines(&log, "ERROR");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(&job.to_string()), "{errors:?}");
    assert!(errors[0].contains("imap:auth-failed"), "{errors:?}");
    for private in [OLD, A.1, "pw-", FakeGraph::SECRET] {
        assert!(!log.text().contains(private), "{private} is in the log");
    }
}

#[tokio::test]
async fn f5_every_message_size_is_checked_before_the_run() {
    let (db, fake) = (db().await, Fake::new());
    let limits = destination_limits(ProviderId::Graph);
    let (max, warn) = (limits.max_message.unwrap(), limits.warn_message.unwrap());
    let sizes = [
        Some(max + 1),
        Some(max),
        Some(warn + 1),
        Some(warn),
        Some(10_000),
        None,
    ];
    let messages = (1..).zip(sizes).map(|(n, size)| Msg { size, ..msg(n) });
    fake.put(OLD, &["Inbox"], messages.collect());
    let job = ready(&db, &[A]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let running = start(engine(&db, &fake));
    let found = ended(&db, job).await;
    running.stop().await;

    let plan = found.plan.unwrap();
    assert_eq!(plan.estimate.message_count, 6);
    let known: u64 = sizes.iter().flatten().sum();
    assert_eq!(plan.estimate.total_bytes, known + 75_000);
    let count = |wanted| {
        let issues = plan.issues.iter();
        let issues = issues.filter(move |issue| issue.issue_type == wanted);
        issues.map(|issue| issue.count).collect::<Vec<_>>()
    };
    assert_eq!(count(IssueType::MessageTooLarge), [Some(1)]);
    assert_eq!(count(IssueType::MessageLarge), [Some(2)]);
    let mut issues = plan.issues.iter();
    let large = issues.find(|issue| issue.issue_type == IssueType::MessageLarge);
    let large = large.unwrap();
    let text = "Messages over 35 MB: 2. Microsoft 365 can refuse them.";
    assert!(large.description.starts_with(text), "{}", large.description);
    // What the fake cannot supply is named.
    assert_eq!(count(IssueType::MissingCapability).len(), 2);
}

#[tokio::test]
async fn core_new_10_the_estimate_sums_every_mailbox() {
    let world = world(&[A, B]).await;
    for (user, count) in [(A.0, 2), (B.0, 3)] {
        for _ in 0..count {
            world.put(user, "INBOX", DATE, 1_000);
        }
    }
    let job = world.job(&[A, B], |scope| scope).await;
    let found = world.scan(job).await;
    assert_eq!(
        found.status,
        JobStatus::AwaitingApproval,
        "{:?}",
        found.error_code
    );
    let estimate = found.plan.unwrap().estimate;
    assert_eq!(estimate.mailbox_count, 2);
    assert_eq!(estimate.message_count, 5);
    assert_eq!(estimate.total_bytes, 5_000);
}

#[tokio::test]
async fn api_new_6_the_estimate_counts_only_mail_inside_the_window() {
    let world = world(&[A]).await;
    // V-8.
    for date in [
        "09-Jan-2026 23:59:59 +0000",
        "09-Jan-2026 23:30:00 -0800",
        "11-Jan-2026 23:59:59 +0000",
        "11-Jan-2026 23:30:00 -0800",
    ] {
        world.put(OLD, "INBOX", date, 1_000);
    }
    let window = |scope| Scope {
        since: Some(datetime!(2026-01-10 00:00 UTC)),
        before: Some(datetime!(2026-01-12 00:00 UTC)),
        ..scope
    };
    let job = world.job(&[A], window).await;
    let found = world.scan(job).await;
    assert_eq!(found.plan.unwrap().estimate.message_count, 2);

    let job = world
        .job(&[A], |scope| Scope {
            exclude: vec![path(&["INBOX"])],
            ..window(scope)
        })
        .await;
    let found = world.scan(job).await;
    assert_eq!(found.plan.unwrap().estimate.message_count, 0);
}

#[tokio::test]
async fn a_folder_that_cannot_be_listed_does_not_stop_the_scan() {
    // A refused folder is named in the plan and in the log. A folder that is gone is an empty one.
    for (answer, folders, refused) in [
        ("NO not allowed", 1, Some("imap:command-no")),
        ("NO [NONEXISTENT] gone", 2, None),
    ] {
        let world = world(&[A]).await;
        world.imap.add_folder(OLD, "Projects", "");
        for (folder, count) in [("INBOX", 2), ("Projects", 3)] {
            for _ in 0..count {
                world.put(OLD, folder, DATE, 1_000);
            }
        }
        let job = world.job(&[A], |scope| scope).await;
        world.imap.answer("EXAMINE", 1, answer);
        let log = Log::default();
        let guard = log.catch();
        let found = world.scan(job).await;
        drop(guard);

        assert_eq!(found.status, JobStatus::AwaitingApproval);
        let plan = found.plan.unwrap();
        let estimate = plan.estimate;
        assert_eq!(
            (estimate.folder_count, estimate.message_count),
            (folders, 3),
            "{answer}"
        );
        let named: Vec<_> = plan
            .issues
            .iter()
            .filter(|issue| issue.issue_type == IssueType::FolderNotRead)
            .map(|issue| issue.path.clone())
            .collect();
        let expected_issues: Vec<_> = refused.iter().map(|_| path(&["INBOX"])).collect();
        assert_eq!(named, expected_issues, "{answer}");
        let warnings = lines(&log, "WARN");
        assert_eq!(
            warnings.len(),
            usize::from(refused.is_some()),
            "{warnings:?}"
        );
        if let Some(expected) = refused {
            let mailbox = world.db.store.mailboxes(world.db.me, job).await.unwrap()[0].id;
            for part in [expected, &job.to_string(), &mailbox.to_string()] {
                assert!(warnings[0].contains(part), "{warnings:?}");
            }
            assert!(!warnings[0].contains("INBOX"), "{warnings:?}");
        }
    }
}

#[tokio::test]
async fn a_filter_that_matches_no_folder_is_in_the_plan() {
    let world = world(&[A]).await;
    world.imap.add_folder(OLD, "Projects", "");
    let exclude = |scope| Scope {
        exclude: vec![path(&["Projcts"])],
        ..scope
    };
    let job = world.job(&[A], exclude).await;
    let plan = world.scan(job).await.plan.unwrap();
    let missing: Vec<_> = plan
        .issues
        .iter()
        .filter(|issue| issue.issue_type == IssueType::ScopeNotFound)
        .map(|issue| issue.path.clone())
        .collect();
    assert_eq!(missing, [path(&["Projcts"])]);
    assert_eq!(plan.estimate.folder_count, 2);

    // An entry that does name a folder is not reported, also when it takes that folder out.
    let both = |scope| Scope {
        include: vec![path(&["inbox"]), path(&["Projects"]), path(&["Archiv"])],
        exclude: vec![path(&["Projects"])],
        ..scope
    };
    let job = world.job(&[A], both).await;
    let plan = world.scan(job).await.plan.unwrap();
    let missing: Vec<_> = plan
        .issues
        .iter()
        .filter(|issue| issue.issue_type == IssueType::ScopeNotFound)
        .map(|issue| issue.path.clone())
        .collect();
    assert_eq!(missing, [path(&["Archiv"])]);
    assert_eq!(plan.estimate.folder_count, 1);

    // The mailbox does not list `Clients` itself, only a folder below it.
    world.imap.add_folder(OLD, "Clients/2024", "");
    let clients = |scope| Scope {
        include: vec![path(&["Clients"])],
        ..scope
    };
    let job = world.job(&[A], clients).await;
    let plan = world.scan(job).await.plan.unwrap();
    let mut types = plan.issues.iter().map(|issue| issue.issue_type);
    assert!(
        !types.any(|found| found == IssueType::ScopeNotFound),
        "{:?}",
        plan.issues
    );
    assert_eq!(plan.estimate.folder_count, 1);
}

/// A folder that only holds folders is not listed, but its name is taken. An unreadable message
/// counts, what is no mail does not.
#[tokio::test]
async fn the_scan_counts_what_the_run_will_copy() {
    let (db, fake) = (db().await, Fake::new());
    let calendar = Msg {
        kind: ItemKind::Calendar,
        ..msg(3)
    };
    let inbox = vec![msg(1), msg(2), calendar];
    let size = inbox[0].size.unwrap();
    fake.put(OLD, &["Inbox"], inbox);
    fake.put_container(OLD, &["A:B"]);
    let unreadable = MailError {
        class: ErrorClass::Rejected,
        code: ErrorCode::new("imap:bad-body"),
    };
    fake.fail("list_messages Inbox 2", 1, unreadable);
    let job = ready(&db, &[A]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let running = start(engine(&db, &fake));
    let found = ended(&db, job).await;
    running.stop().await;

    let plan = found.plan.unwrap();
    assert_eq!(plan.estimate.folder_count, 1);
    assert_eq!(plan.estimate.message_count, 2);
    assert_eq!(plan.estimate.total_bytes, size + 75_000);
    let mailbox = db.store.mailboxes(db.me, job).await.unwrap()[0].id;
    assert!(plan.folders[&mailbox].contains(&path(&["A:B"])));
    let journal = fake.journal();
    assert!(
        !journal.contains(&"list_messages A:B".to_owned()),
        "{journal:?}"
    );
}

#[tokio::test]
async fn a_late_result_of_an_old_scan_is_dropped() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    world.imap.fault("LIST", 1, Fault::Delay(ms(1_000)));
    let lists = sent(&world.imap, "LIST");
    world
        .db
        .store
        .start_preflight(world.db.me, job)
        .await
        .unwrap();
    // No look at the job comes before the answer: the end of the scan alone drops the result.
    let running = start(world.engine_with(Timing {
        poll: Duration::from_secs(60),
        ..FAST
    }));
    until("the listing", async || sent(&world.imap, "LIST") > lists).await;
    world.db.store.cancel(world.db.me, job).await.unwrap();
    until("the end of the item", async || {
        items(&world.db, job).await == "done 1"
    })
    .await;
    running.stop().await;
    let found = job_of(&world.db, job).await;
    assert_eq!(found.status, JobStatus::Cancelled);
    assert!(found.plan.is_none() && found.error_code.is_none());
}

#[tokio::test]
async fn a_scan_whose_worker_died_three_times_ends_in_draft() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    world
        .db
        .store
        .start_preflight(world.db.me, job)
        .await
        .unwrap();
    change(
        &world.db,
        job,
        "update work set state = 'leased', attempt = 3, lease_token = gen_random_uuid(),
             lease_owner = 'dead', lease_until = now() - interval '1 hour' where job_id = $1",
    )
    .await;
    let running = start(world.engine());
    let found = ended(&world.db, job).await;
    running.stop().await;
    assert_eq!(found.status, JobStatus::Draft);
    assert_eq!(code(&found), Some("engine:worker-gave-up"));
}

#[tokio::test]
async fn a_server_that_is_away_is_asked_again() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    world
        .imap
        .answer("AUTHENTICATE", 1, "NO [UNAVAILABLE] later");
    let found = world.scan(job).await;
    assert_eq!(found.status, JobStatus::AwaitingApproval);
    assert_eq!(items(&world.db, job).await, "done 2");
}

#[tokio::test]
async fn after_three_tries_the_scan_gives_the_job_back_with_the_code() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    world
        .imap
        .answer("AUTHENTICATE", 3, "NO [UNAVAILABLE] later");
    let log = Log::default();
    let guard = log.catch();
    let found = world.scan(job).await;
    drop(guard);
    assert_eq!(found.status, JobStatus::Draft);
    assert_eq!(code(&found), Some("imap:unavailable"));
    assert_eq!(items(&world.db, job).await, "dead 3");
    assert_eq!(lines(&log, "ERROR").len(), 1);
}

#[tokio::test]
async fn a_secret_that_cannot_be_opened_ends_the_scan() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    change(
        &world.db,
        job,
        "update credentials set sealed = '\\x01'::bytea where job_id = $1",
    )
    .await;
    let found = world.scan(job).await;
    assert_eq!(found.status, JobStatus::Draft);
    assert_eq!(code(&found), Some("engine:secret-unreadable"));
    // At once: another try cannot open it either.
    assert_eq!(items(&world.db, job).await, "done 1");
}

/// Another worker has the item: the scan stops in the middle and writes nothing.
#[tokio::test]
async fn a_scan_that_lost_its_lease_stops_and_writes_nothing() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    world.imap.fault("LIST", 1, Fault::Delay(ms(1_000)));
    let (lists, examines) = (sent(&world.imap, "LIST"), sent(&world.imap, "EXAMINE"));
    world
        .db
        .store
        .start_preflight(world.db.me, job)
        .await
        .unwrap();
    let running = start(world.engine());
    until("the listing", async || sent(&world.imap, "LIST") > lists).await;
    change(
        &world.db,
        job,
        "update work set lease_token = gen_random_uuid(), lease_until = now() + interval '1 hour'
             where job_id = $1",
    )
    .await;
    sleep(ms(1_500)).await;
    running.stop().await;
    assert_eq!(sent(&world.imap, "EXAMINE"), examines, "the scan went on");
    assert_eq!(job_of(&world.db, job).await.status, JobStatus::PreFlight);
    assert_eq!(items(&world.db, job).await, "leased 1");
}

#[tokio::test]
async fn a_stop_gives_the_scan_back() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    world.imap.fault("LIST", 1, Fault::Delay(ms(10_000)));
    let lists = sent(&world.imap, "LIST");
    world
        .db
        .store
        .start_preflight(world.db.me, job)
        .await
        .unwrap();
    let running = start(world.engine());
    until("the listing", async || sent(&world.imap, "LIST") > lists).await;
    let stopped = timeout(ms(3_000), running.stop()).await;
    assert!(stopped.is_ok(), "the stop waited for the scan");
    assert_eq!(items(&world.db, job).await, "ready 0");
    assert_eq!(job_of(&world.db, job).await.status, JobStatus::PreFlight);
}

/// No heartbeat has seen it yet: the transaction of the end alone keeps the result out.
#[tokio::test]
async fn the_result_of_a_lost_lease_is_not_stored() {
    let long = Duration::from_secs(60);
    let slow = Timing {
        lease: long,
        heartbeat: long,
        give_up: long,
        ..FAST
    };
    for answer in [None, Some("NO [UNAVAILABLE] later")] {
        let world = world(&[A]).await;
        let job = world.job(&[A], |scope| scope).await;
        world.imap.fault("LIST", 1, Fault::Delay(ms(1_000)));
        if let Some(answer) = answer {
            world.imap.answer("EXAMINE", 1, answer);
        }
        let lists = sent(&world.imap, "LIST");
        world
            .db
            .store
            .start_preflight(world.db.me, job)
            .await
            .unwrap();
        let running = start(world.engine_with(slow));
        until("the listing", async || sent(&world.imap, "LIST") > lists).await;
        change(
            &world.db,
            job,
            "update work set lease_token = gen_random_uuid(),
                 lease_until = now() + interval '1 hour' where job_id = $1",
        )
        .await;
        until("the folder", async || sent(&world.imap, "EXAMINE") > 0).await;
        sleep(ms(500)).await;
        running.stop().await;
        let found = job_of(&world.db, job).await;
        assert_eq!(found.status, JobStatus::PreFlight);
        assert!(found.plan.is_none());
        assert_eq!(items(&world.db, job).await, "leased 1");
    }
}

/// Longer than any test waits: a scan that ends before this was stopped, not answered.
const NEVER: Duration = Duration::from_secs(30);

/// A queued scan and an engine at it, held at the folder list for this long.
async fn held(world: &World, timing: Timing, job: Uuid, wait: Duration) -> Running {
    world.imap.fault("LIST", 1, Fault::Delay(wait));
    let lists = sent(&world.imap, "LIST");
    world
        .db
        .store
        .start_preflight(world.db.me, job)
        .await
        .unwrap();
    let running = start(world.engine_with(timing));
    until("the listing", async || sent(&world.imap, "LIST") > lists).await;
    running
}

#[tokio::test]
async fn a_cancelled_scan_stops_reading() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    let running = held(&world, FAST, job, NEVER).await;
    world.db.store.cancel(world.db.me, job).await.unwrap();
    let done = until("the end of the item", async || {
        items(&world.db, job).await == "done 1"
    });
    let in_time = timeout(ms(5_000), done).await;
    assert!(in_time.is_ok(), "the scan reads on");
    running.stop().await;
    let found = job_of(&world.db, job).await;
    assert_eq!(found.status, JobStatus::Cancelled);
    assert!(found.plan.is_none() && found.error_code.is_none());
}

/// No action of a user gives a job in pre-flight a new number today, so the test writes it. The job
/// stays in pre-flight: only the number tells the first scan that it is out of date.
#[tokio::test]
async fn a_scan_that_was_started_anew_stops_for_the_next_one() {
    let world = world(&[A]).await;
    world.put(OLD, "INBOX", DATE, 1_000);
    let job = world.job(&[A], |scope| scope).await;
    let running = held(&world, FAST, job, NEVER).await;
    change(
        &world.db,
        job,
        "with anew as (
             update jobs set preflight_no = preflight_no + 1 where id = $1 returning preflight_no
         )
         insert into work (id, kind, lane, job_id, run_no, priority, max_attempts)
         select gen_random_uuid(), 'preflight', 'preflight:' || $1::text, $1, preflight_no, -10, 3
         from anew",
    )
    .await;
    let second = timeout(ms(5_000), ended(&world.db, job)).await;
    let found = second.expect("the second scan waits for the first one");
    running.stop().await;
    assert_eq!(
        found.status,
        JobStatus::AwaitingApproval,
        "{:?}",
        found.error_code
    );
    assert_eq!(found.plan.unwrap().estimate.message_count, 1);
    assert_eq!(items(&world.db, job).await, "done 1, done 1");
}

#[tokio::test]
async fn a_look_at_the_job_that_fails_does_not_end_the_scan() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    let running = held(&world, FAST, job, ms(1_000)).await;
    let rename = async |from: &str, to: &str| {
        let query = format!("alter table {from} rename to {to}");
        let query = sqlx::query(AssertSqlSafe(query));
        query.execute(&world.db.pool).await.unwrap();
    };
    rename("jobs", "jobs_away").await;
    // Some looks.
    sleep(ms(200)).await;
    rename("jobs_away", "jobs").await;
    let found = ended(&world.db, job).await;
    running.stop().await;
    assert_eq!(found.status, JobStatus::AwaitingApproval);
    assert_eq!(items(&world.db, job).await, "done 1");
}

/// The job of the first test was taken back before any engine saw the item: nobody signs in.
async fn claimed_out_of_date(world: &World, job: Uuid) {
    let sign_ins = sent(&world.imap, "AUTHENTICATE");
    // No second look: only the one before the scan can keep it from the source.
    let running = start(world.engine_with(Timing {
        poll: Duration::from_secs(60),
        ..FAST
    }));
    until("the end of the item", async || {
        items(&world.db, job).await.starts_with("done")
    })
    .await;
    running.stop().await;
    assert_eq!(sent(&world.imap, "AUTHENTICATE"), sign_ins, "it signed in");
}

#[tokio::test]
async fn an_item_of_a_job_that_is_in_draft_again_does_not_sign_in() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    world
        .db
        .store
        .start_preflight(world.db.me, job)
        .await
        .unwrap();
    // As the command line does after Ctrl-C.
    let mut conn = world.db.pool.acquire().await.unwrap();
    let interrupted = ErrorCode::new("engine:interrupted");
    control::finish_preflight(&mut conn, job, 1, Err(&interrupted))
        .await
        .unwrap();
    drop(conn);
    claimed_out_of_date(&world, job).await;
    let found = job_of(&world.db, job).await;
    assert_eq!(found.status, JobStatus::Draft);
    assert_eq!(code(&found), Some("engine:interrupted"));
}

#[tokio::test]
async fn a_scan_that_is_cancelled_and_stopped_at_once_does_not_sign_in_again() {
    let world = world(&[A]).await;
    let job = world.job(&[A], |scope| scope).await;
    world.imap.fault("LIST", 1, Fault::Delay(ms(10_000)));
    let lists = sent(&world.imap, "LIST");
    world
        .db
        .store
        .start_preflight(world.db.me, job)
        .await
        .unwrap();
    // A slow look, so that the stop comes first.
    let running = start(world.engine_with(Timing {
        poll: Duration::from_secs(60),
        ..FAST
    }));
    until("the listing", async || sent(&world.imap, "LIST") > lists).await;
    world.db.store.cancel(world.db.me, job).await.unwrap();
    running.stop().await;
    assert_eq!(items(&world.db, job).await, "ready 0");
    claimed_out_of_date(&world, job).await;
    assert_eq!(job_of(&world.db, job).await.status, JobStatus::Cancelled);
}

/// The connection test tries the first pair only, so the scan is the first to find this password.
#[tokio::test]
async fn a_mailbox_that_ends_the_scan_is_named_in_the_log() {
    let world = world(&[A, B]).await;
    let job = world.job(&[A, B], |scope| scope).await;
    world.imap.add_user(B.0, "changed");
    let log = Log::default();
    let guard = log.catch();
    let found = world.scan(job).await;
    drop(guard);
    assert_eq!(code(&found), Some("imap:auth-failed"));
    let second = world.db.store.mailboxes(world.db.me, job).await.unwrap()[1].id;
    let warnings = lines(&log, "WARN");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    for part in [&job.to_string(), &second.to_string(), "imap:auth-failed"] {
        assert!(warnings[0].contains(part), "{warnings:?}");
    }
    assert_eq!(lines(&log, "ERROR").len(), 1);
    for private in [B.0, B.1, "pw-", "changed"] {
        assert!(!log.text().contains(private), "{private} is in the log");
    }
}

/// The error of each mailbox, in the order of the pairs.
async fn errors(db: &Db, job: Uuid) -> Vec<Option<String>> {
    let all = db.store.mailboxes(db.me, job).await.unwrap();
    let codes = all.into_iter().map(|mailbox| mailbox.error_code);
    codes
        .map(|code| code.map(|code| code.as_str().to_owned()))
        .collect()
}

fn failing(class: ErrorClass, code: &'static str) -> MailError {
    MailError {
        class,
        code: ErrorCode::new(code),
    }
}

const C: (&str, &str) = ("c@old.example.com", "z@new.example.com");
const D: (&str, &str) = ("d@old.example.com", "w@new.example.com");

#[tokio::test]
async fn a_failed_pair_does_not_stop_the_scan_of_the_others() {
    let (db, fake) = (db().await, Fake::new());
    for (n, (source, _)) in (1..).zip([A, B, C, D]) {
        fake.put(source, &["Inbox"], vec![msg(n)]);
    }
    // The second pair fails last: the code of the job is that of the first one in the list.
    let slow = fake.block(&format!("source {}", B.0));
    fake.fail(
        &format!("source {}", B.0),
        1,
        failing(ErrorClass::Rejected, "imap:command-no"),
    );
    fake.fail(
        &format!("destination {}", C.1),
        1,
        failing(ErrorClass::Fatal, "graph:token:invalid_client"),
    );
    let job = ready(&db, &[A, B, C, D]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let log = Log::default();
    let guard = log.catch();
    let running = start(engine(&db, &fake));
    until("the last pair", async || {
        called(&fake, "list_messages Inbox") == 2
    })
    .await;
    drop(slow);
    let found = ended(&db, job).await;
    running.stop().await;
    drop(guard);
    assert_eq!(found.status, JobStatus::Draft);
    assert_eq!(code(&found), Some("imap:command-no"));
    assert!(found.plan.is_none());
    let refused = Some("imap:command-no".to_owned());
    let secret = Some("graph:token:invalid_client".to_owned());
    assert_eq!(errors(&db, job).await, [None, refused, secret, None]);
    assert_eq!(items(&db, job).await, "done 1");
    assert_eq!(lines(&log, "WARN").len(), 2, "{}", log.text());
    assert_eq!(lines(&log, "ERROR").len(), 1);

    // Both are repaired: the next scan forgets the errors.
    db.store.start_preflight(db.me, job).await.unwrap();
    let running = start(engine(&db, &fake));
    let found = ended(&db, job).await;
    running.stop().await;
    assert_eq!(found.status, JobStatus::AwaitingApproval);
    assert_eq!(found.plan.unwrap().estimate.message_count, 4);
    assert_eq!(errors(&db, job).await, [None, None, None, None]);
}

#[tokio::test]
async fn the_scan_opens_only_so_many_pairs_at_once() {
    let (db, fake) = (db().await, Fake::new());
    for (n, (source, _)) in (1..).zip([A, B, C, D]) {
        fake.put(source, &["Inbox"], vec![msg(n)]);
    }
    let job = ready(&db, &[A, B, C, D]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let blocks = [A, B].map(|(source, _)| fake.block(&format!("source {source}")));
    let settings = EngineSettings {
        max_mailboxes: 2,
        ..EngineSettings::default()
    };
    let running = start(engine_on(&db.store, &fake, settings, FAST));
    for block in &blocks {
        block.reached().await;
    }
    sleep(ms(300)).await;
    let mut opened: Vec<_> = fake.sign_ins().into_iter().map(|(user, _)| user).collect();
    opened.sort_unstable(); // both begin at once
    assert_eq!(opened, [A.0, B.0]);
    let [first, second] = blocks;
    // One that ends makes a place, while the other one still waits.
    drop(second);
    until("the last pair", async || fake.sign_ins().len() == 4).await;
    drop(first);
    let found = ended(&db, job).await;
    running.stop().await;
    assert_eq!(found.status, JobStatus::AwaitingApproval);
    // The plan has the order of the pairs, not that of the answers.
    let boxes = db.store.mailboxes(db.me, job).await.unwrap();
    let mut named = found.plan.unwrap().issues;
    named.dedup_by_key(|issue| issue.mailbox_id);
    let named: Vec<_> = named.iter().map(|issue| issue.mailbox_id).collect();
    let boxes: Vec<_> = boxes.iter().map(|mailbox| mailbox.id).collect();
    assert_eq!(named, boxes);
}

#[tokio::test]
async fn a_pair_whose_server_is_away_is_named_at_the_last_try() {
    let (db, fake) = (db().await, Fake::new());
    for (source, _) in [A, B] {
        fake.put(source, &["Inbox"], vec![msg(1)]);
    }
    let away = failing(ErrorClass::Unavailable, "imap:unavailable");
    fake.fail(&format!("source {}", B.0), 3, away);
    let job = ready(&db, &[A, B]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let running = start(engine(&db, &fake));
    let found = ended(&db, job).await;
    running.stop().await;
    assert_eq!(code(&found), Some("imap:unavailable"));
    assert_eq!(items(&db, job).await, "dead 3");
    let away = Some("imap:unavailable".to_owned());
    assert_eq!(errors(&db, job).await, [None, away]);
}

const E: (&str, &str) = ("e@old.example.com", "v@new.example.com");

/// Each pair with a password of its own.
fn own(mut scope: Scope) -> Scope {
    for pair in &mut scope.pairs {
        pair.source_secret = Some(format!("pw-{}", pair.source.as_str()).into());
    }
    scope
}

/// Opening a mailbox of Microsoft 365 asks nothing, so the scan reads its folders.
#[tokio::test]
async fn a_destination_that_does_not_exist_is_named_by_the_scan() {
    let world = world(&[A, B, D, E]).await;
    world.imap.add_user(C.0, &format!("pw-{}", C.0));
    let pairs = [A, B, C, D, E];
    let job = world.job(&pairs, own).await;
    let before = world.graph.requests().len();
    let found = world.scan(job).await;
    assert_eq!(found.status, JobStatus::Draft);
    let lost = Some("graph:404:ErrorInvalidUser".to_owned());
    assert_eq!(code(&found), lost.as_deref());
    let named = errors(&world.db, job).await;
    assert_eq!(named, [None, None, lost, None, None]);
    // What a good pair costs at the destination: its seven standard folders and Clutter by name, and the list of all.
    let requests = world.graph.requests();
    let of_a = requests[before..].iter().filter(|line| line.contains(A.1));
    assert_eq!(of_a.count(), 9, "{requests:?}");
}

/// The limit of one mailbox says nothing about the others.
#[tokio::test]
async fn a_mailbox_that_is_away_does_not_hide_the_wrong_passwords() {
    let pairs = [A, B, C, D];
    let world = world(&pairs).await;
    let job = world.job(&pairs, own).await;
    for (user, _) in [C, D] {
        world.imap.add_user(user, "changed");
    }
    // The first mailbox gets it in each of the three tries. The next one waits until its answer is ready.
    let full = "NO [LIMIT] too many connections";
    let timing = Timing {
        unit_waits: [Duration::from_secs(60); 4],
        ..FAST
    };
    let settings = EngineSettings {
        max_mailboxes: 1,
        ..EngineSettings::default()
    };
    let engine = Engine::with_timing(
        world.db.store.clone(),
        world.connectors.clone(),
        None,
        settings,
        RetentionSettings::default(),
        "http://localhost:8080".into(),
        timing,
    );
    let db = &world.db;
    world.imap.answer("AUTHENTICATE", 1, full);
    db.store.start_preflight(db.me, job).await.unwrap();
    let running = start(engine);
    for attempt in 1..3 {
        until("the next try", async || {
            items(db, job).await == format!("ready {attempt}")
        })
        .await;
        world.imap.answer("AUTHENTICATE", 1, full);
        change(db, job, "update work set run_at = now() where job_id = $1").await;
    }
    let found = ended(db, job).await;
    running.stop().await;
    let [limit, wrong] = ["imap:limit", "imap:auth-failed"].map(|code| Some(code.to_owned()));
    assert_eq!(code(&found), limit.as_deref());
    assert_eq!(items(db, job).await, "dead 3");
    assert_eq!(errors(db, job).await, [limit, None, wrong.clone(), wrong]);
}

/// One that is away is asked again, also when a wrong password stands before it.
#[tokio::test]
async fn a_wrong_password_before_it_does_not_hide_a_mailbox_that_is_away() {
    let (db, fake) = (db().await, Fake::new());
    let all = many(2);
    let pairs: Vec<_> = all.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let wrong = failing(ErrorClass::Fatal, "imap:auth-failed");
    let away = failing(ErrorClass::Unavailable, "imap:limit");
    for (source, error) in [(pairs[0].0, wrong), (pairs[1].0, away)] {
        fake.fail(&format!("source {source}"), 1000, error);
    }
    let job = ready(&db, &pairs).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let running = start(engine(&db, &fake));
    let found = ended(&db, job).await;
    running.stop().await;
    let [wrong, limit] = ["imap:auth-failed", "imap:limit"].map(|code| Some(code.to_owned()));
    assert_eq!(code(&found), limit.as_deref());
    assert_eq!(items(&db, job).await, "dead 3");
    assert_eq!(errors(&db, job).await, [wrong, limit]);
}

fn many(count: usize) -> Vec<(String, String)> {
    let name = |n, side| format!("u{n:03}@{side}.example.com");
    (0..count)
        .map(|n| (name(n, "old"), name(n, "new")))
        .collect()
}

/// A dead server does not cost four tries for each of 500 mailboxes. None of them counts as good.
#[tokio::test]
async fn a_dead_server_ends_a_long_scan_early() {
    let (db, fake) = (db().await, Fake::new());
    let all = many(500);
    let pairs: Vec<_> = all.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let dead = failing(
        ErrorClass::Transient { retry_after: None },
        "imap:connect-failed",
    );
    for (source, _) in &all {
        fake.fail(&format!("source {source}"), 1000, dead.clone());
    }
    let job = ready(&db, &pairs).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let running = start(engine(&db, &fake));
    let found = ended(&db, job).await;
    running.stop().await;
    assert_eq!(code(&found), Some("imap:connect-failed"));
    let errors = errors(&db, job).await;
    let is_dead = |code: &Option<String>| code.as_deref() == Some("imap:connect-failed");
    assert!(errors.iter().all(is_dead), "{errors:?}");
    // Three tries of at most 5 pairs that end and 7 beside them, each asked four times.
    let asked = fake.sign_ins().len();
    assert!((60..=144).contains(&asked), "{asked}");
}

/// One pair after the other, so that their order is known.
async fn scan_in_turn(db: &Db, fake: &Arc<Fake>, job: Uuid) -> Job {
    db.store.start_preflight(db.me, job).await.unwrap();
    let settings = EngineSettings {
        max_mailboxes: 1,
        ..EngineSettings::default()
    };
    let running = start(engine_on(&db.store, fake, settings, FAST));
    let found = ended(db, job).await;
    running.stop().await;
    found
}

#[tokio::test]
async fn a_dead_server_does_not_rename_what_the_scan_found_before() {
    let (db, fake) = (db().await, Fake::new());
    let all = many(9);
    let pairs: Vec<_> = all.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    fake.put(pairs[0].0, &["Inbox"], vec![msg(1)]);
    let wrong = failing(ErrorClass::Fatal, "imap:auth-failed");
    fake.fail(&format!("source {}", pairs[1].0), 1000, wrong);
    for (source, _) in &pairs[2..] {
        let dead = failing(ErrorClass::Unavailable, "imap:unavailable");
        fake.fail(&format!("source {source}"), 1000, dead);
    }
    let job = ready(&db, &pairs).await;
    let found = scan_in_turn(&db, &fake, job).await;
    assert_eq!(code(&found), Some("imap:unavailable"));
    let away = Some("imap:unavailable".to_owned());
    let mut named = vec![None, Some("imap:auth-failed".to_owned())];
    named.resize(9, away);
    assert_eq!(errors(&db, job).await, named);
}

/// The folder lists decide about them too, and an entry that names one is no typing error.
#[tokio::test]
async fn hidden_folders_are_named_when_the_job_takes_them() {
    for (include, exclude, issues) in [
        (&[][..], &[][..], &[IssueType::HiddenFolders][..]),
        (&["Inbox"], &[], &[]),
        (&[], &["Files"], &[]),
        (&["Inbox", "Files"], &[], &[IssueType::HiddenFolders]),
        // It holds no mail, but it is there: its name is no typing error.
        (&["Inbox", "Sync"], &[], &[]),
    ] {
        let (db, fake) = (db().await, Fake::new());
        fake.put(A.0, &["Inbox"], vec![msg(1)]);
        fake.put(A.0, &["Files"], vec![msg(2), msg(3)]);
        fake.hide(A.0, &["Files"]);
        fake.put(A.0, &["Sync"], vec![]);
        fake.hide(A.0, &["Sync"]);
        let job = ready(&db, &[A]).await;
        let list = |names: &[&str]| names.iter().map(|&name| path(&[name])).collect();
        let lists = Scope {
            include: list(include),
            exclude: list(exclude),
            ..scope(&[A])
        };
        db.store.set_scope(db.me, job, lists).await.unwrap();
        let plan = scan_in_turn(&db, &fake, job).await.plan.unwrap();
        let found = plan.issues.iter().map(|issue| issue.issue_type);
        let found = found.filter(|issue| *issue != IssueType::MissingCapability);
        assert_eq!(found.collect::<Vec<_>>(), issues, "{include:?} {exclude:?}");
        let estimate = &plan.estimate;
        assert_eq!((estimate.folder_count, estimate.message_count), (1, 1));
        let mut named = plan.issues.iter();
        let named = named.find(|issue| issue.issue_type == IssueType::HiddenFolders);
        assert!(named.is_none_or(|issue| issue.count == Some(2)));
    }
}

/// The limit of a mailbox comes at once and is its own: it says nothing about the server.
#[tokio::test]
async fn mailboxes_at_their_limit_do_not_end_the_scan() {
    let (db, fake) = (db().await, Fake::new());
    let all = many(7);
    let pairs: Vec<_> = all.iter().map(|(a, _)| (a.as_str(), A.1)).collect();
    for (source, _) in &pairs[..6] {
        let full = failing(ErrorClass::Unavailable, "imap:limit");
        fake.fail(&format!("source {source}"), 1000, full);
    }
    let wrong = failing(ErrorClass::Fatal, "imap:auth-failed");
    fake.fail(&format!("source {}", pairs[6].0), 1000, wrong);
    let two_kinds = ready(&db, &pairs).await;
    // The codes name the side then.
    let one_kind = ready_imap(&db, &pairs).await;
    for (job, side) in [(two_kinds, ""), (one_kind, ":old-mailbox")] {
        scan_in_turn(&db, &fake, job).await;
        let mut named = vec![Some(format!("imap:limit{side}")); 6];
        named.push(Some(format!("imap:auth-failed{side}")));
        assert_eq!(errors(&db, job).await, named);
    }
}

/// Two servers of one kind refuse with the same codes, so the code names the mailbox. Else the person
/// would change the wrong password.
#[tokio::test]
async fn a_refusal_of_two_servers_of_one_kind_names_the_mailbox() {
    let (source, dest) = (format!("source {OLD}"), format!("destination {}", A.1));
    let refused = "imap:command-no";
    for (call, code, expected) in [
        (&*source, refused, "imap:command-no:old-mailbox"),
        (&*dest, refused, "imap:command-no:new-mailbox"),
        ("list_folders", refused, "imap:command-no:old-mailbox"),
        (
            "list_folders at the destination",
            refused,
            "imap:command-no:new-mailbox",
        ),
        (
            "list_messages Inbox",
            refused,
            "imap:command-no:old-mailbox",
        ),
        // Our own words are of no mailbox.
        (&*source, "engine:timeout", "engine:timeout"),
    ] {
        let (db, fake) = (db().await, Fake::new());
        fake.put(OLD, &["Inbox"], vec![msg(1)]);
        fake.fail(call, 1, failing(ErrorClass::Fatal, code));
        let job = ready_imap(&db, &[A]).await;
        scan_in_turn(&db, &fake, job).await;
        let expected = [Some(expected.to_owned())];
        assert_eq!(errors(&db, job).await, expected, "{call}");
    }
}

/// A provider can lock an account after some wrong passwords.
#[tokio::test]
async fn a_refused_password_is_sent_once_in_each_scan() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(C.0, &["Inbox"], vec![msg(1)]);
    let wrong = failing(ErrorClass::Fatal, "imap:auth-failed");
    let full = failing(ErrorClass::Unavailable, "imap:limit");
    fake.fail(&format!("source {}", A.0), 1000, wrong);
    fake.fail(&format!("source {}", B.0), 1000, full);
    let job = ready(&db, &[A, B, C]).await;
    let asked = || [A, B, C].map(|(source, _)| called(&fake, &format!("source {source}")));
    let named = ["imap:auth-failed", "imap:limit"].map(|code| Some(code.to_owned()));
    let named = [named[0].clone(), named[1].clone(), None];
    let found = scan_in_turn(&db, &fake, job).await;
    assert_eq!(code(&found), Some("imap:limit"));
    assert_eq!(items(&db, job).await, "dead 3");
    assert_eq!(asked(), [1, 3, 3]);
    assert_eq!(errors(&db, job).await, named);
    // Somebody presses "Scan again": the password may be good now.
    scan_in_turn(&db, &fake, job).await;
    assert_eq!(asked(), [2, 6, 6]);
    assert_eq!(errors(&db, job).await, named);
}

/// All pairs of an IMAP destination go into one account, and some servers lock it after a few wrong
/// passwords.
#[tokio::test]
async fn a_refused_password_of_the_one_new_account_is_sent_once() {
    let (db, fake) = (db().await, Fake::new());
    let all = many(12);
    let pairs: Vec<_> = all.iter().map(|(a, _)| (a.as_str(), A.1)).collect();
    let sign_in = format!("destination {}", A.1);
    let wrong = failing(ErrorClass::Fatal, "imap:auth-failed");
    fake.fail(&sign_in, 1000, wrong);
    let job = ready_imap(&db, &pairs).await;
    let refused = vec![Some("imap:auth-failed:new-mailbox".to_owned()); 12];
    // The next scan asks again: the password may be good now.
    for scans in 1..=2 {
        db.store.start_preflight(db.me, job).await.unwrap();
        let running = start(engine(&db, &fake));
        ended(&db, job).await;
        running.stop().await;
        assert_eq!(called(&fake, &sign_in), scans);
        assert_eq!(errors(&db, job).await, refused);
    }
}

/// Only the first refusal is remembered, also when it does not come at once. A fault that passes says nothing about the password, and an
/// account that has opened has a good one.
#[tokio::test]
async fn a_scan_remembers_nothing_but_a_refused_password() {
    let wrong = failing(ErrorClass::Fatal, "imap:auth-failed");
    let away = failing(ErrorClass::Unavailable, "imap:unavailable");
    let refused = Some("imap:auth-failed:new-mailbox");
    let unavailable = Some("imap:unavailable:new-mailbox");
    // One account in two spellings, and what the server says to each. The scan of a server that is away begins three times.
    let (small, large) = ("x@new.example.com", "X@new.example.com");
    let pairs = [(A.0, small), (B.0, large), (C.0, small)];
    for (faults, ends, asked) in [
        (
            [Some(&away), Some(&wrong)],
            [unavailable, refused, refused],
            [3, 1],
        ),
        ([None, Some(&wrong)], [None, refused, None], [2, 1]),
        ([None, Some(&away)], [None, unavailable, None], [6, 3]),
    ] {
        let (db, fake) = (db().await, Fake::new());
        for (account, fault) in [small, large].iter().zip(faults) {
            if let Some(fault) = fault {
                fake.fail(&format!("destination {account}"), 1000, fault.clone());
            }
        }
        let job = ready_imap(&db, &pairs).await;
        scan_in_turn(&db, &fake, job).await;
        assert_eq!(
            errors(&db, job).await,
            ends.map(|code| code.map(str::to_owned))
        );
        let calls = [small, large].map(|account| called(&fake, &format!("destination {account}")));
        assert_eq!(calls, asked);
    }
}

/// The account opens once, and then its password is changed: the second refusal is remembered.
#[tokio::test]
async fn a_password_that_changes_in_a_scan_is_not_sent_by_every_pair() {
    for (at_once, most) in [(1, 2), (8, 9)] {
        let (db, fake) = (db().await, Fake::new());
        let (small, large) = ("x@new.example.com", "X@new.example.com");
        let sources: Vec<_> = (0..24).map(|n| format!("u{n}@old.example.com")).collect();
        let dests = std::iter::once(small).chain(std::iter::repeat(large));
        let pairs: Vec<_> = sources.iter().map(String::as_str).zip(dests).collect();
        let wrong = failing(ErrorClass::Fatal, "imap:auth-failed");
        fake.fail(&format!("destination {large}"), 1000, wrong);
        let job = ready_imap(&db, &pairs).await;
        db.store.start_preflight(db.me, job).await.unwrap();
        let settings = EngineSettings {
            max_mailboxes: at_once,
            ..EngineSettings::default()
        };
        let running = start(engine_on(&db.store, &fake, settings, FAST));
        ended(&db, job).await;
        running.stop().await;
        let sent = called(&fake, &format!("destination {large}"));
        assert!(sent <= most, "{sent}");
    }
}

/// A mailbox that is left out says nothing about the server, neither good nor bad.
#[tokio::test]
async fn refused_mailboxes_between_dead_ones_do_not_keep_a_scan_going() {
    let all = many(100);
    let pairs: Vec<_> = all.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    for (at_once, most) in [(1, 5), (8, 12)] {
        let (db, fake) = (db().await, Fake::new());
        for (source, _) in &pairs {
            let dead = failing(ErrorClass::Unavailable, "imap:unavailable");
            fake.fail(&format!("source {source}"), 1000, dead);
        }
        let job = ready(&db, &pairs).await;
        db.store.start_preflight(db.me, job).await.unwrap();
        // As the first try left it: every second password was refused.
        let refused = "update mailboxes set error_code = 'imap:auth-failed' where job_id = $1 and position % 2 = 0";
        change(&db, job, refused).await;
        let noted = errors(&db, job).await;
        let settings = EngineSettings {
            max_mailboxes: at_once,
            ..EngineSettings::default()
        };
        let running = start(engine_on(&db.store, &fake, settings, FAST));
        let found = ended(&db, job).await;
        running.stop().await;
        assert_eq!(code(&found), Some("imap:unavailable"));
        let is_asked = |pair: &&(&str, &str)| called(&fake, &format!("source {}", pair.0)) > 0;
        let asked = pairs.iter().filter(is_asked).count();
        assert!((5..=most).contains(&asked), "{at_once} at once: {asked}");
        // The scan stopped before most of them, and still knows them in its next tries and at its end.
        let ends = errors(&db, job).await;
        for (n, (source, _)) in pairs.iter().enumerate() {
            if noted[n].is_some() {
                assert_eq!(called(&fake, &format!("source {source}")), 0, "{source}");
                assert_eq!(ends[n], noted[n], "{source}");
            }
        }
    }
}

/// The scan was started anew while an older one was on its way.
#[tokio::test]
async fn a_late_try_of_an_old_scan_refuses_nobody() {
    let (db, fake) = (db().await, Fake::new());
    let wrong = failing(ErrorClass::Fatal, "imap:auth-failed");
    let full = failing(ErrorClass::Unavailable, "imap:limit");
    fake.fail(&format!("source {}", A.0), 1, wrong);
    let last = format!("source {}", B.0);
    fake.fail(&last, 1, full);
    let block = fake.block(&last);
    let job = ready(&db, &[A, B]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    // No look at the job comes before the answer, and no second try.
    let timing = Timing {
        poll: Duration::from_secs(60),
        unit_waits: [Duration::from_secs(60); 4],
        ..FAST
    };
    let settings = EngineSettings::default();
    let running = start(engine_on(&db.store, &fake, settings, timing));
    block.reached().await;
    change(&db, job, "update jobs set preflight_no = 2 where id = $1").await;
    drop(block);
    until("the end of the try", async || {
        items(&db, job).await == "ready 1"
    })
    .await;
    running.stop().await;
    assert_eq!(errors(&db, job).await, [None, None]);
}

/// Five that are away are a dead server only when nothing else comes between them.
#[tokio::test]
async fn mailboxes_that_are_away_here_and_there_do_not_end_the_scan() {
    let (db, fake) = (db().await, Fake::new());
    let all = many(12);
    let pairs: Vec<_> = all.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    for (n, (source, _)) in all.iter().enumerate() {
        fake.put(source, &["Inbox"], vec![msg(1)]);
        let code = if n < 8 {
            "imap:limit"
        } else {
            "imap:unavailable"
        };
        if n != 4 && n != 11 {
            let away = failing(ErrorClass::Unavailable, code);
            fake.fail(&format!("source {source}"), 1000, away);
        }
    }
    let job = ready(&db, &pairs).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let settings = EngineSettings {
        max_mailboxes: 1,
        ..EngineSettings::default()
    };
    let running = start(engine_on(&db.store, &fake, settings, FAST));
    ended(&db, job).await;
    running.stop().await;
    let good = errors(&db, job).await.into_iter().enumerate();
    let good: Vec<_> = good
        .filter(|(_, code)| code.is_none())
        .map(|(n, _)| n)
        .collect();
    assert_eq!(good, [4, 11]);
}

/// Another scan began meanwhile, or the job was cancelled: the errors of the old one name nobody.
#[tokio::test]
async fn a_late_error_of_an_old_scan_is_dropped() {
    let (db, fake) = (db().await, Fake::new());
    let call = format!("source {}", A.0);
    let block = fake.block(&call);
    fake.fail(&call, 1, failing(ErrorClass::Fatal, "imap:auth-failed"));
    let job = ready(&db, &[A]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    // No look at the job comes before the answer.
    let timing = Timing {
        poll: Duration::from_secs(60),
        ..FAST
    };
    let running = start(engine_on(
        &db.store,
        &fake,
        EngineSettings::default(),
        timing,
    ));
    block.reached().await;
    change(&db, job, "update jobs set preflight_no = 2 where id = $1").await;
    drop(block);
    until("the end of the item", async || {
        items(&db, job).await == "done 1"
    })
    .await;
    running.stop().await;
    assert_eq!(errors(&db, job).await, [None]);
    assert_eq!(job_of(&db, job).await.status, JobStatus::PreFlight);
}

/// `Rejected` and `Gone` mean an empty or a refused folder only for the listing of one folder.
#[tokio::test]
async fn a_refused_sign_in_or_folder_list_ends_the_scan() {
    let calls = [format!("source {OLD}"), "list_folders".to_owned()];
    for call in &calls {
        for class in [ErrorClass::Rejected, ErrorClass::Gone] {
            let (db, fake) = (db().await, Fake::new());
            fake.put(OLD, &["Inbox"], vec![msg(1)]);
            let error = MailError {
                class,
                code: ErrorCode::new("imap:command-no"),
            };
            fake.fail(call, 1, error);
            let job = ready(&db, &[A]).await;
            db.store.start_preflight(db.me, job).await.unwrap();
            let running = start(engine(&db, &fake));
            let found = ended(&db, job).await;
            running.stop().await;
            assert_eq!(found.status, JobStatus::Draft, "{call} {class:?}");
            assert_eq!(code(&found), Some("imap:command-no"), "{call} {class:?}");
            assert_eq!(items(&db, job).await, "done 1", "{call} {class:?}");
        }
    }
}

fn passing(class: ErrorClass) -> MailError {
    MailError {
        class,
        code: ErrorCode::new("imap:later"),
    }
}

/// How often the fake got this call.
fn called(fake: &Fake, call: &str) -> usize {
    fake.journal().iter().filter(|&c| c == call).count()
}

#[tokio::test]
async fn passing_faults_cost_no_attempt() {
    let (db, fake) = (db().await, Fake::new());
    for folder in ["Inbox", "Sent", "Archive", "Projects"] {
        fake.put(OLD, &[folder], vec![msg(1), msg(2)]);
    }
    let transient = passing(ErrorClass::Transient { retry_after: None });
    let throttled = passing(ErrorClass::Throttled { retry_after: None });
    let sign_in = format!("source {OLD}");
    fake.fail(&sign_in, 1, transient.clone());
    fake.fail("list_folders", 1, transient.clone());
    fake.fail(&format!("destination {}", A.1), 1, transient.clone());
    fake.fail("list_folders at the destination", 1, transient.clone());
    // It breaks after one message, so a folder that does not start from zero counts 3.
    fake.fail("list_messages Inbox before 2", 1, transient.clone());
    fake.fail("list_messages Sent", 1, transient);
    fake.fail("list_messages Archive", 5, throttled);
    let job = ready(&db, &[A]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let begin = Instant::now();
    let running = start(engine(&db, &fake));
    let found = ended(&db, job).await;
    // The server names no time, so each wait is twice as long as the one before.
    assert!(begin.elapsed() >= FAST.throttle * (1 + 2 + 4 + 8 + 16));
    running.stop().await;
    assert_eq!(found.status, JobStatus::AwaitingApproval);
    assert_eq!(items(&db, job).await, "done 1");
    assert_eq!(found.plan.unwrap().estimate.message_count, 8);
    assert_eq!(called(&fake, &sign_in), 2);
    for (folder, reads) in [("Inbox", 2), ("Sent", 2), ("Archive", 6), ("Projects", 1)] {
        let call = format!("list_messages {folder}");
        assert_eq!(called(&fake, &call), reads, "{folder}");
    }
}

#[tokio::test]
async fn the_fourth_passing_fault_of_one_call_uses_an_attempt() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["Inbox"], vec![msg(1)]);
    let transient = passing(ErrorClass::Transient { retry_after: None });
    fake.fail("list_messages Inbox", 4, transient);
    let job = ready(&db, &[A]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    // A long wait for the next attempt, so that the item is seen while it waits.
    let timing = Timing {
        unit_waits: [Duration::from_secs(60); 4],
        ..FAST
    };
    let settings = EngineSettings::default();
    let running = start(engine_on(&db.store, &fake, settings, timing));
    until("the end of the try", async || {
        items(&db, job).await == "ready 1" || job_of(&db, job).await.status != JobStatus::PreFlight
    })
    .await;
    running.stop().await;
    assert_eq!(items(&db, job).await, "ready 1");
    assert_eq!(job_of(&db, job).await.status, JobStatus::PreFlight);
    assert_eq!(called(&fake, "list_messages Inbox"), 4);
}

/// Every write of this table fails until the trigger is dropped. The reads work.
/// The sequence `refused` counts: it keeps its number when the refused write is rolled back.
async fn refuse_writes(db: &Db, table: &str, when: &str) {
    let text = format!(
        "create sequence refused;
         create function refuse() returns trigger language plpgsql
             as $$ begin perform nextval('refused'); raise exception 'away'; end $$;
         create trigger away before update on {table} for each row when ({when})
             execute function refuse()"
    );
    sqlx::raw_sql(AssertSqlSafe(text))
        .execute(&db.pool)
        .await
        .unwrap();
}

async fn counted(db: &Db, sequence: &str) -> i64 {
    let text = format!("select case when is_called then last_value else 0 end from {sequence}");
    let count = sqlx::query_scalar(AssertSqlSafe(text)).fetch_one(&db.pool);
    count.await.unwrap()
}

async fn allow_writes(db: &Db, table: &str) {
    let text = format!("drop trigger away on {table}");
    sqlx::raw_sql(AssertSqlSafe(text))
        .execute(&db.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_scan_is_not_thrown_away_when_the_database_is_away_at_its_end() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["Inbox"], vec![msg(1)]);
    let job = ready(&db, &[A]).await;
    refuse_writes(&db, "jobs", "new.status = 'AwaitingApproval'").await;
    db.store.start_preflight(db.me, job).await.unwrap();
    // The lease outlasts the test on a slow computer too: only a refusal can end the tries here.
    let timing = Timing {
        lease: Duration::from_secs(600),
        give_up: Duration::from_secs(500),
        heartbeat_timeout: Duration::from_secs(60),
        ..FAST
    };
    let settings = EngineSettings::default();
    let running = start(engine_on(&db.store, &fake, settings, timing));
    until("the third try", async || counted(&db, "refused").await > 2).await;
    assert_eq!(job_of(&db, job).await.status, JobStatus::PreFlight);
    allow_writes(&db, "jobs").await;
    let found = ended(&db, job).await;
    running.stop().await;
    assert_eq!(found.status, JobStatus::AwaitingApproval);
    assert_eq!(items(&db, job).await, "done 1");
    assert_eq!(called(&fake, "list_messages Inbox"), 1);
}

#[tokio::test]
async fn an_end_that_never_passes_uses_the_attempts_up() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["Inbox"], vec![msg(1)]);
    let job = ready(&db, &[A]).await;
    // Only the write of a plan: the job can still go back to `Draft`.
    refuse_writes(&db, "jobs", "new.status = 'AwaitingApproval'").await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let settings = EngineSettings::default();
    let running = start(engine_on(&db.store, &fake, settings, SHORT_LEASE));
    let found = ended(&db, job).await;
    running.stop().await;
    assert_eq!(found.status, JobStatus::Draft);
    assert_eq!(code(&found), Some("engine:worker-gave-up"));
    assert_eq!(items(&db, job).await, "dead 3");
    assert_eq!(called(&fake, "list_messages Inbox"), 3);
}

/// The end of a scan that the database refuses is tried every `poll`, and says so twice.
#[tokio::test]
async fn a_refused_end_of_a_scan_logs_one_warning_and_one_error() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["Inbox"], vec![msg(1)]);
    let job = ready(&db, &[A]).await;
    refuse_writes(&db, "jobs", "new.status = 'AwaitingApproval'").await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let log = Log::default();
    let guard = log.catch();
    let settings = EngineSettings::default();
    let running = start(engine_on(&db.store, &fake, settings, SHORT_LEASE));
    assert_eq!(ended(&db, job).await.status, JobStatus::Draft);
    running.stop().await;
    drop(guard);
    let of_the_end = |level| {
        let lines = lines(&log, level).into_iter();
        lines
            .filter(|line| line.contains("the end of a scan"))
            .count()
    };
    // Three claims used the attempts up, and each gave its end up once.
    assert_eq!((of_the_end("WARN"), of_the_end("ERROR")), (3, 3));
}

/// The heartbeat fails too, so the lease is given up and the end is not tried again.
#[tokio::test]
async fn the_end_of_a_scan_is_not_tried_again_without_the_lease() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["Inbox"], vec![msg(1)]);
    let job = ready(&db, &[A]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let block = fake.block("list_messages Inbox");
    let log = Log::default();
    let guard = log.catch();
    // A long lease: only the lost one can end the tries here.
    let timing = Timing {
        give_up: ms(2_500),
        ..FAST
    };
    let settings = EngineSettings::default();
    let running = start(engine_on(&db.store, &fake, settings, timing));
    block.reached().await;
    // Counts the tries at the end of the scan, and not those of the heartbeat.
    let count = "create sequence ends;
        create function count_end() returns trigger language plpgsql
            as $$ begin perform nextval('ends'); raise exception 'away'; end $$;
        create trigger counted before update on work for each row when (new.state = 'done')
            execute function count_end()";
    sqlx::raw_sql(count).execute(&db.pool).await.unwrap();
    refuse_writes(&db, "work", "new.state <> 'done'").await;
    drop(block);
    // Longer than `give_up`.
    sleep(ms(4_000)).await;
    let before = counted(&db, "ends").await;
    sleep(ms(500)).await;
    assert!(before > 0, "the end was never tried");
    assert_eq!(
        counted(&db, "ends").await,
        before,
        "tried without the lease"
    );
    running.stop().await;
    drop(guard);
    assert_eq!(job_of(&db, job).await.status, JobStatus::PreFlight);
}

/// The approved plan against the ledger of the run that follows it.
#[tokio::test]
async fn the_plan_says_what_the_run_does() {
    let (db, fake) = (db().await, Fake::new());
    let limit = destination_limits(ProviderId::Graph).max_message.unwrap();
    // `msg(n)` is received n minutes after this.
    let start_of_day = datetime!(2026-01-10 00:00 UTC);
    let minute = |n: i64| start_of_day + time::Duration::minutes(n);
    // 1 and 8 are outside of the window, 2 and 7 are on its edges.
    let mut inbox: Vec<_> = (1..=8).map(msg).collect();
    inbox[2].size = None;
    inbox[3].size = Some(limit + 1);
    inbox[4].kind = ItemKind::Calendar;
    fake.put(OLD, &["Inbox"], inbox);
    let draft = Msg {
        flags: Flags {
            draft: true,
            ..Flags::default()
        },
        ..msg(3)
    };
    fake.put(OLD, &["Drafts"], vec![draft]);
    fake.put_container(OLD, &["Projects"]);
    fake.put(OLD, &["Projects", "Alpha"], vec![msg(4), msg(5)]);
    fake.put(OLD, &["Old"], vec![msg(6)]);
    // Once for the scan, once for the run.
    let damaged = MailError {
        class: ErrorClass::Rejected,
        code: ErrorCode::new("imap:bad-body"),
    };
    fake.fail("list_messages Inbox 6", 2, damaged);
    let job = ready(&db, &[A]).await;
    let chosen = Scope {
        exclude: vec![path(&["Old"])],
        since: Some(minute(2)),
        before: Some(minute(8)),
        ..scope(&[A])
    };
    db.store.set_scope(db.me, job, chosen).await.unwrap();
    db.store.start_preflight(db.me, job).await.unwrap();
    let running = start(engine(&db, &fake));
    let plan = ended(&db, job).await.plan.unwrap();
    running.stop().await;

    let answers = plan
        .issues
        .iter()
        .filter(|issue| !issue.options.is_empty())
        .map(|issue| Resolution {
            issue_id: issue.id.clone(),
            action: issue.options[0],
            new_name: None,
        });
    db.store
        .approve(db.me, job, 1, answers.collect())
        .await
        .unwrap();
    run_to_end(&db, &fake, job).await;
    let rows = async |condition: &str| {
        let query = format!(
            "select count(*) from ledger l join mailboxes m on m.id = l.mailbox_id
             where m.job_id = $1 and {condition}"
        );
        let count = sqlx::query_scalar::<_, i64>(AssertSqlSafe(query));
        let count = count.bind(job).fetch_one(&db.pool).await.unwrap();
        u64::try_from(count).unwrap()
    };
    let too_large: u64 = plan
        .issues
        .iter()
        .filter(|issue| issue.issue_type == IssueType::MessageTooLarge)
        .filter_map(|issue| issue.count)
        .sum();
    assert_eq!(plan.estimate.message_count, rows("true").await);
    assert_eq!(plan.estimate.message_count, 8);
    assert_eq!(too_large, rows("l.error_code = 'graph:too-large'").await);
    assert_eq!(too_large, 1);
}
