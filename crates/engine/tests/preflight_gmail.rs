//! A whole job from Gmail, through the shipped connectors: the scan, the copy and the check must
//! count the same mailbox.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{sync::Arc, time::Duration};

use common::{Db, FAST, Log, db, finished, scope};
use emaigrator_connectors::{BaseUrls, ConnectionSpec, Connectors};
use emaigrator_core::{
    AuthMethod, EngineSettings, ErrorCode, GraphSettings, ImapSettings, Issue, IssueType,
    JobStatus, LimitSettings, Plan, ProviderId, RemediationAction, RetentionSettings, Severity,
    Side,
};
use emaigrator_engine::{Engine, NewConnection, Resolution, Scope, Timing};
use emaigrator_testkit::{FakeGmail, FakeGraph, Fault, message};
use sqlx::AssertSqlSafe;
use time::macros::datetime;
use tokio::time::{advance, pause, resume, sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const OLD: &str = "a@old.example.com";
const NEW: &str = "x@new.example.com";
/// 10 January 2026, 00:00 UTC.
const MS: i64 = 1_768_003_200_000;
const HOUR: i64 = 3_600_000;

struct World {
    db: Db,
    google: FakeGmail,
    graph: FakeGraph,
    engine: Arc<Engine>,
}

async fn world() -> World {
    world_with(FAST).await
}

async fn world_with(timing: Timing) -> World {
    let (db, google, graph) = (
        db().await,
        FakeGmail::start(OLD).await,
        FakeGraph::start().await,
    );
    graph.add_mailbox(NEW);
    let urls = BaseUrls {
        google: google.urls().google,
        google_token: google.urls().google_token,
        ..graph.urls()
    };
    // No test waits for a budget.
    let limits = LimitSettings {
        graph_requests_per_10_min: 1_000_000,
        gmail_imports_per_second: 1_000_000,
        ..LimitSettings::default()
    };
    let (imap, settings) = (ImapSettings::default(), GraphSettings::default());
    let engine = Engine::with_timing(
        db.store.clone(),
        Connectors::new(imap, settings, limits, urls).unwrap(),
        None,
        EngineSettings::default(),
        RetentionSettings::default(),
        "http://localhost:8080".into(),
        timing,
    );
    World {
        db,
        google,
        graph,
        engine,
    }
}

impl World {
    /// The five messages of vector V-9, one each hour.
    fn put_v9(&self) -> Vec<String> {
        self.google.add_label("Label_10", "Work");
        self.google.add_label("Label_12", "alpha");
        let labels: [&[&str]; 5] = [
            &["INBOX", "IMPORTANT", "CATEGORY_UPDATES", "Label_10"],
            &["Label_12", "Label_10", "STARRED", "UNREAD"],
            &["SENT"],
            &[],
            &["TRASH", "INBOX"],
        ];
        (0..).zip(labels).map(|(n, l)| self.put(l, n)).collect()
    }

    /// Received `n` hours after `MS`.
    fn put(&self, labels: &[&str], n: i64) -> String {
        let id = format!("<m{}@x.example>", Uuid::now_v7().simple());
        let mail = message(Some(&id), "s", "text", &[]);
        self.google.add_message(labels, MS + n * HOUR, &mail)
    }

    /// Both sides are tested through the public functions.
    async fn job(&self, change: impl FnOnce(Scope) -> Scope) -> Uuid {
        let (store, me) = (&self.db.store, self.db.me);
        let job = store.create_job(self.db.tenant, None).await.unwrap().id;
        let (from, to) = (ProviderId::Gmail, ProviderId::Graph);
        store.set_providers(me, job, from, to).await.unwrap();
        let spec = ConnectionSpec::Gmail { account: None };
        let source = NewConnection {
            side: Side::From,
            auth: AuthMethod::GmailServiceAccountDwd,
            spec: spec.clone(),
            secret: Some(self.google.key_file().to_string().into()),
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
        let wanted = Scope {
            typed_for: Some((spec, AuthMethod::GmailServiceAccountDwd)),
            ..scope(&[(OLD, NEW)])
        };
        store.set_scope(me, job, change(wanted)).await.unwrap();
        for side in [Side::From, Side::To] {
            let tested = self.engine.test_connection(me, job, side).await;
            tested.unwrap().unwrap();
        }
        job
    }

    async fn scan(&self, job: Uuid) -> Plan {
        self.db
            .store
            .start_preflight(self.db.me, job)
            .await
            .unwrap();
        self.until_not(job, JobStatus::PreFlight).await;
        let job = self.db.store.job(self.db.me, job).await.unwrap();
        assert_eq!(
            job.status,
            JobStatus::AwaitingApproval,
            "{:?}",
            job.error_code
        );
        job.plan.unwrap()
    }

    /// Runs the engine until the job has another status than this.
    async fn until_not(&self, job: Uuid, status: JobStatus) {
        let stop = CancellationToken::new();
        let run = tokio::spawn(Arc::clone(&self.engine).run(stop.clone()));
        let wait = async {
            while self.db.store.job(self.db.me, job).await.unwrap().status == status {
                sleep(Duration::from_millis(10)).await;
            }
        };
        let ended = timeout(Duration::from_secs(20), wait).await;
        assert!(ended.is_ok(), "still {status:?}");
        stop.cancel();
        run.await.unwrap().unwrap();
    }

    /// Status of the job and the code of its mailbox.
    async fn copy(&self, job: Uuid) -> (JobStatus, Option<String>) {
        self.until_not(job, JobStatus::Running).await;
        let status = finished(&self.db, job).await;
        let mailbox = self.db.store.mailboxes(self.db.me, job).await.unwrap();
        let code = mailbox[0].error_code.as_ref().map(ErrorCode::as_str);
        (status, code.map(str::to_owned))
    }

    async fn ready_job(&self) -> Uuid {
        let job = self.job(|scope| scope).await;
        self.scan(job).await;
        self.approve(job).await;
        job
    }

    /// Runs the engine until the job or `is_enough` ends it. The minutes that a listing waits pass
    /// at once, and only while it waits: a jump of the clock ends every request and every query
    /// that has a limit and is on its way just then.
    async fn run_without_waits(&self, job: Uuid, is_enough: impl Fn() -> bool) {
        let log = Log::default();
        let _guard = log.catch();
        let stop = CancellationToken::new();
        let run = tokio::spawn(Arc::clone(&self.engine).run(stop.clone()));
        let mut jumps = 0;
        // Of `std`: the clock of `tokio` jumps here.
        let begun = std::time::Instant::now();
        while !is_enough()
            && self.db.store.job(self.db.me, job).await.unwrap().status == JobStatus::Running
        {
            let lasts = begun.elapsed();
            assert!(lasts.as_secs() < 60, "no end after {jumps} jumps of 2 min");
            // The line and the wait come in one step, and one thread does all the work.
            if log.text().matches("a listing waits").count() > jumps {
                jumps += 1;
                assert!(jumps < 200, "the listing never ends");
                pause();
                advance(Duration::from_mins(2)).await;
                resume();
            }
            sleep(Duration::from_millis(5)).await;
        }
        stop.cancel();
        run.await.unwrap().unwrap();
    }

    async fn copy_without_waits(&self, job: Uuid) -> (JobStatus, Option<String>) {
        self.run_without_waits(job, || false).await;
        self.copy(job).await
    }

    /// Message, status and code of the rows that failed.
    async fn failed(&self, job: Uuid) -> Vec<String> {
        let rows = "select concat_ws(' ', l.source_ref, l.status, l.error_code)
                    from ledger l join mailboxes m on m.id = l.mailbox_id
                    where m.job_id = $1 and l.status = 'Failed' order by l.source_ref";
        let rows = sqlx::query_scalar::<_, String>(rows).bind(job);
        rows.fetch_all(&self.db.pool).await.unwrap()
    }

    /// Mail without a label goes into the archive that Microsoft 365 has already.
    async fn approve(&self, job: Uuid) {
        let (store, me) = (&self.db.store, self.db.me);
        let plan = store.job(me, job).await.unwrap().plan.unwrap();
        let open = plan.issues.iter().filter(|i| !i.options.is_empty());
        let answers = open.map(|issue| Resolution {
            issue_id: issue.id.clone(),
            action: RemediationAction::MergeFolder,
            new_name: None,
        });
        let approved = store.approve(me, job, 1, answers.collect()).await;
        approved.unwrap();
    }

    async fn number(&self, job: Uuid, query: &str) -> u64 {
        let query = format!("{query} join mailboxes m on m.id = t.mailbox_id where m.job_id = $1");
        let number = sqlx::query_scalar::<_, i64>(AssertSqlSafe(query)).bind(job);
        u64::try_from(number.fetch_one(&self.db.pool).await.unwrap()).unwrap()
    }

    /// Messages with a row in the ledger, and messages that the check found at the source.
    async fn counted(&self, job: Uuid) -> (u64, u64) {
        let ledger = "select count(*) from ledger t";
        let folders = "select coalesce(sum(t.source_count), 0)::bigint from folders t";
        (
            self.number(job, ledger).await,
            self.number(job, folders).await,
        )
    }

    /// Folder and number of messages at the destination, without the empty ones.
    fn arrived(&self) -> Vec<(String, usize)> {
        let folders = self.graph.folders(NEW).into_iter();
        let mut all: Vec<_> = folders
            .map(|path| {
                let names: Vec<&str> = path.iter().map(String::as_str).collect();
                (path.join("/"), self.graph.folder(NEW, &names).len())
            })
            .filter(|(_, count)| *count > 0)
            .collect();
        all.sort();
        all
    }

    fn asked(&self, part: &str) -> usize {
        let requests = self.google.requests();
        requests.iter().filter(|line| line.contains(part)).count()
    }
}

fn arrived(expected: &[(&str, usize)]) -> Vec<(String, usize)> {
    let own = |&(path, count): &(&str, usize)| (path.to_owned(), count);
    expected.iter().map(own).collect()
}

#[tokio::test]
async fn mail_new_14_preflight_counts_every_message_once() {
    let world = world().await;
    world.put_v9();
    let job = world.job(|scope| scope).await;
    let plan = world.scan(job).await;
    assert_eq!(plan.estimate.message_count, 5);
    assert_eq!(plan.estimate.total_bytes, 5 * 75_000);
    // 5 messages at 75 a minute.
    assert_eq!(plan.estimate.estimated_duration_seconds, 4);
    assert_eq!(world.asked("/messages/"), 0);
    let issues = plan.issues.iter();
    let issues: Vec<_> = issues.map(|i| (i.issue_type, i.path.to_string())).collect();
    assert_eq!(
        issues,
        [
            (IssueType::MissingCapability, String::new()),
            (IssueType::ReservedFolderName, "Archive".into()),
        ]
    );
    let first = &plan.issues[0];
    assert_eq!(
        (first.severity, first.description.as_str()),
        (
            Severity::Info,
            "The source cannot supply: message sizes before the copy."
        )
    );

    world.approve(job).await;
    assert_eq!(world.copy(job).await, (JobStatus::Completed, None));
    // The check of the run asks for ids, not for messages.
    assert_eq!(world.asked("format=metadata"), 5);
    assert_eq!(world.asked("format=raw"), 5);
    assert_eq!(world.asked("/messages/"), 10);
    assert_eq!(world.counted(job).await, (5, 5));
    assert_eq!(
        world.arrived(),
        arrived(&[
            ("Archive", 1),
            ("Deleted Items", 1),
            ("Inbox", 1),
            ("Sent Items", 1),
            ("Work", 1),
        ])
    );
}

#[tokio::test]
async fn mail_new_14_a_date_range_counts_only_what_is_inside() {
    let world = world().await;
    world.put_v9();
    let since = datetime!(2026-01-10 01:00 UTC);
    let before = datetime!(2026-01-10 03:00 UTC);
    let job = world.job(|scope| Scope {
        since: Some(since),
        before: Some(before),
        ..scope
    });
    let job = job.await;
    let plan = world.scan(job).await;
    assert_eq!(plan.estimate.message_count, 2);
    let missing = |issue: &Issue| issue.issue_type == IssueType::MissingCapability;
    assert!(!plan.issues.iter().any(missing), "{:?}", plan.issues);
    // The real sizes, because each message inside was looked at.
    let kept = world.google.messages();
    let sizes = kept
        .iter()
        .filter(|m| (MS + HOUR..MS + 3 * HOUR).contains(&m.internal_ms));
    let bytes: usize = sizes.map(|m| m.raw.len()).sum();
    assert_eq!(plan.estimate.total_bytes, bytes as u64);
    world.approve(job).await;
    assert_eq!(world.copy(job).await, (JobStatus::Completed, None));
    assert_eq!(world.counted(job).await, (2, 2));
    assert_eq!(world.arrived(), arrived(&[("Sent Items", 1), ("Work", 1)]));
    assert_eq!(world.asked("format=raw"), 2);
}

/// Chats, drafts, spam, nested and merged labels: the scan promises what the run copies and what
/// the check finds, and a second run writes nothing.
#[tokio::test]
async fn scan_copy_and_check_count_the_same_mailbox() {
    let world = world().await;
    world.put_v9();
    for (id, name) in [
        ("Label_1", "A//B"),
        ("Label_2", "A/B"),
        ("Label_3", "Archive"),
    ] {
        world.google.add_label(id, name);
    }
    let more: [&[&str]; 9] = [
        &["CHAT"],
        &["CHAT", "UNREAD"],
        &["CHAT", "Label_1"],
        &["SPAM", "Label_1"],
        &["DRAFT"],
        &["Label_1"],
        &["Label_2", "Label_1"],
        &["Label_3"],
        &["CATEGORY_PROMOTIONS"],
    ];
    for (n, labels) in (5..).zip(more) {
        world.put(labels, n);
    }
    let job = world.job(|scope| scope).await;
    let plan = world.scan(job).await;
    // 14 items, and two of them are nothing but chats.
    assert_eq!(plan.estimate.message_count, 12);
    world.approve(job).await;
    assert_eq!(world.copy(job).await, (JobStatus::Completed, None));
    assert_eq!(world.counted(job).await, (12, 12));
    let expected = arrived(&[
        ("A/B", 3),
        ("Archive", 3),
        ("Deleted Items", 1),
        ("Drafts", 1),
        ("Inbox", 1),
        ("Junk Email", 1),
        ("Sent Items", 1),
        ("Work", 1),
    ]);
    assert_eq!(world.arrived(), expected);

    let raw = world.asked("format=raw");
    world.db.store.rerun(world.db.me, job).await.unwrap();
    assert_eq!(world.copy(job).await, (JobStatus::Completed, None));
    assert_eq!(world.arrived(), expected);
    assert_eq!(world.asked("format=raw"), raw);
}

/// The label goes between the approval and the run. Its mail is in the mailbox, so it is copied.
#[tokio::test]
async fn mail_of_a_label_that_goes_before_the_run_is_copied() {
    let world = world().await;
    world.put_v9();
    let job = world.job(|scope| scope).await;
    world.scan(job).await;
    world.approve(job).await;
    world.google.remove_label("Label_10");
    assert_eq!(world.copy(job).await, (JobStatus::Completed, None));
    assert_eq!(world.counted(job).await, (5, 5));
    assert_eq!(
        world.arrived(),
        arrived(&[
            ("Archive", 1),
            ("Deleted Items", 1),
            ("Inbox", 1),
            ("Sent Items", 1),
            ("alpha", 1),
        ])
    );
}

/// Mail that comes while the run copies is left for the next one, and the user is told.
#[tokio::test]
async fn mail_that_arrives_during_the_run_is_reported() {
    let world = world().await;
    world.put_v9();
    let job = world.job(|scope| scope).await;
    world.scan(job).await;
    world.approve(job).await;
    let mail = message(Some("<late@x.example>"), "s", "text", &[]);
    world.google.before("GET /messages/*", 5, move |google| {
        google.add_message(&["INBOX"], MS, &mail);
    });
    let changed = Some("engine:source-changed".to_owned());
    assert_eq!(world.copy(job).await, (JobStatus::Completed, changed));
    world.db.store.rerun(world.db.me, job).await.unwrap();
    assert_eq!(world.copy(job).await, (JobStatus::Completed, None));
    assert_eq!(world.counted(job).await, (6, 6));
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum End {
    Pause,
    Cancel,
    Stop,
}

/// The listing waits 5 s before it asks again. The work is given back long before that.
async fn a_waiting_listing_ends_at_once(end: End) {
    // A stop that has to wait for the listing would end only after `shutdown`.
    let world = world_with(Timing {
        shutdown: Duration::from_secs(10),
        ..FAST
    });
    let world = world.await;
    let ids: Vec<_> = (0..3).map(|n| world.put(&["INBOX"], n)).collect();
    let job = world.job(|scope| scope).await;
    world.scan(job).await;
    world.approve(job).await;
    // The second message.
    world.google.before("GET /messages/*", 0, |google| {
        google.fault("GET /messages/*", 1, Fault::DropConnection);
    });
    let stop = CancellationToken::new();
    let run = tokio::spawn(Arc::clone(&world.engine).run(stop.clone()));
    let soon = Duration::from_millis(10);
    let begun = async {
        while world.asked("format=metadata") < 2 {
            sleep(soon).await;
        }
    };
    timeout(Duration::from_secs(20), begun).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    let (store, me) = (&world.db.store, world.db.me);
    match end {
        End::Pause => _ = store.pause(me, job).await.unwrap(),
        End::Cancel => _ = store.cancel(me, job).await.unwrap(),
        End::Stop => stop.cancel(),
    }
    let given_back = async {
        loop {
            let state = "select state from work where job_id = $1 and kind = 'mailbox'";
            let state = sqlx::query_scalar::<_, String>(state).bind(job);
            let state = state.fetch_one(&world.db.pool).await.unwrap();
            if state != "leased" {
                return state;
            }
            sleep(soon).await;
        }
    };
    let given_back = timeout(Duration::from_secs(3), given_back).await;
    let state = given_back.unwrap();
    assert_eq!(world.asked("format=metadata"), 2);
    stop.cancel();
    run.await.unwrap().unwrap();
    let status = store.job(me, job).await.unwrap().status;
    match end {
        End::Pause => assert_eq!((&*state, status), ("held", JobStatus::Paused)),
        End::Cancel => {
            assert_eq!(status, JobStatus::Cancelled);
            return;
        }
        End::Stop => assert_eq!((&*state, status), ("ready", JobStatus::Running)),
    }
    if end == End::Pause {
        store.resume(me, job).await.unwrap();
    }
    assert_eq!(world.copy(job).await, (JobStatus::Completed, None));
    assert_eq!(world.arrived(), arrived(&[("Inbox", ids.len())]));
}

#[tokio::test]
async fn a_pause_ends_the_wait_of_a_listing() {
    a_waiting_listing_ends_at_once(End::Pause).await;
}

#[tokio::test]
async fn a_cancel_ends_the_wait_of_a_listing() {
    a_waiting_listing_ends_at_once(End::Cancel).await;
}

#[tokio::test]
async fn a_stop_of_the_program_ends_the_wait_of_a_listing() {
    a_waiting_listing_ends_at_once(End::Stop).await;
}

/// Five messages side by side that Google always refuses are five failed rows, and the rest of their folder
/// is copied.
#[tokio::test]
async fn refused_messages_do_not_hold_back_their_folder() {
    let world = world().await;
    let ids: Vec<_> = (0..8).map(|n| world.put(&["INBOX"], n)).collect();
    let job = world.job(|scope| scope).await;
    world.scan(job).await;
    world.approve(job).await;
    for id in &ids[1..6] {
        let one = format!("GET /messages/{id}");
        for _ in 0..10 {
            world.google.refuse(&one, 400, "invalidArgument");
        }
    }
    let (status, _) = world.copy(job).await;
    assert_eq!(status, JobStatus::Partial);
    assert_eq!(world.arrived(), arrived(&[("Inbox", 3)]));
    let failed = |id: &String| format!("{id} Failed gmail:400:invalidArgument");
    let failed: Vec<_> = ids[1..6].iter().map(failed).collect();
    assert_eq!(world.failed(job).await, failed);
    world.google.heal();
    world.db.store.rerun(world.db.me, job).await.unwrap();
    assert_eq!(world.copy(job).await, (JobStatus::Completed, None));
    assert_eq!(world.arrived(), arrived(&[("Inbox", 8)]));
}

/// While a listing waits, the engine asks the database nothing: a jump of the clock would end the
/// query, and with it the work on the mailbox.
async fn quiet_world() -> World {
    let day = Duration::from_hours(24);
    world_with(Timing {
        lease: day,
        heartbeat: day,
        give_up: day,
        poll: day,
        progress: day,
        // Nobody looks at the queue later, so a mailbox that is given back is claimed at once.
        unit_waits: [Duration::ZERO; 4],
        ..FAST
    })
    .await
}

/// 40 messages in the inbox, and a job that is ready to run.
async fn forty() -> (World, Vec<String>, Uuid) {
    let world = quiet_world().await;
    let ids = (0..40).map(|n| world.put(&["INBOX"], n)).collect();
    let job = world.ready_job().await;
    (world, ids, job)
}

/// Five messages side by side that Google can never give are five failed rows, and the other 35
/// arrive.
#[tokio::test]
async fn messages_that_always_fail_do_not_hold_back_their_mailbox() {
    let (world, ids, job) = forty().await;
    for id in &ids[20..25] {
        let one = format!("GET /messages/{id}");
        world.google.fault(&one, 1_000, Fault::Status(500));
    }
    let (status, _) = world.copy_without_waits(job).await;
    assert_eq!(status, JobStatus::Partial);
    assert_eq!(world.arrived(), arrived(&[("Inbox", 35)]));
    let failed = |id: &String| format!("{id} Failed gmail:500:backendError");
    let failed: Vec<_> = ids[20..25].iter().map(failed).collect();
    assert_eq!(world.failed(job).await, failed);
}

/// From message 20 on nobody answers, or Google answers the profile and gives no message. The
/// listing ends without a failed row, and a later attempt copies all.
#[tokio::test]
async fn a_mailbox_is_copied_whole_after_google_was_away() {
    // The requests of one listing until it gives up.
    for (matching, requests) in [("*", 11 + 8), ("GET /messages/*", 6 * 4)] {
        let (world, ids, job) = forty().await;
        world.google.before("GET /messages/*", 18, move |google| {
            google.fault(matching, requests, Fault::Status(500));
        });
        let done = world.copy_without_waits(job).await;
        assert_eq!(done, (JobStatus::Completed, None), "{matching}");
        assert_eq!(world.failed(job).await, [""; 0], "{matching}");
        assert_eq!(world.arrived(), arrived(&[("Inbox", 40)]), "{matching}");
        // The listing began again.
        let first = format!("/messages/{}?format=metadata", ids[0]);
        assert_eq!(world.asked(&first), 2, "{matching}");
    }
}

/// The runner stores its rows in blocks of 1,000, and the block is full in the middle of a row of
/// messages that Google does not give. None of them may be stored as failed.
#[tokio::test]
async fn a_full_block_stores_no_message_that_is_in_doubt() {
    let world = quiet_world().await;
    let ids: Vec<_> = (0..1_005).map(|_| world.put(&["INBOX"], 0)).collect();
    let job = world.ready_job().await;
    world.google.before("GET /messages/*", 997, |google| {
        google.fault("GET /messages/*", 6 * 4, Fault::Status(500));
    });
    let first = format!("/messages/{}?format=metadata", ids[0]);
    let is_listed_again = || world.asked(&first) == 2;
    world.run_without_waits(job, is_listed_again).await;
    assert!(is_listed_again());
    assert_eq!(world.failed(job).await, [""; 0]);
}
