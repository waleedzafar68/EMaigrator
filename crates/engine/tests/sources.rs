//! Whole jobs through the shipped connectors, from a mailbox in which something is bad, slow or
//! away: what it holds back, and what it must not hold back.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{sync::Arc, time::Duration};

use common::{Db, FAST, db, finished, scope};
use emaigrator_connectors::{BaseUrls, ConnectionSpec, Connectors, Waits};
use emaigrator_core::{
    AuthMethod, EngineSettings, ErrorCode, GraphSettings, ImapSettings, JobStatus, LimitSettings,
    ProviderId, RemediationAction, RetentionSettings, Side,
};
use emaigrator_engine::{Engine, NewConnection, Resolution, Scope};
use emaigrator_testkit::{FakeGmail, FakeGraph, Fault, message};
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const OLD: &str = "a@old.example.com";
const NEW: &str = "x@new.example.com";
/// The second mailbox of a job. Nothing is wrong with it.
const OLD_2: &str = "b@old.example.com";
const NEW_2: &str = "y@new.example.com";
const AT: &str = "2026-05-01T09:30:00Z";
const LATER: &str = "2026-05-02T09:30:00Z";
/// `AT` for Gmail.
const MS: i64 = 1_777_627_800_000;
const ALWAYS: usize = 100_000_000;
/// The lists of messages of the old mailbox.
const LIST: &str = "GET /users/a@old.example.com/mailFolders/*/messages";
/// The tries of one claim: four of the connector for each of four of the runner.
const ONE_CLAIM: usize = 16;

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

struct World {
    db: Db,
    google: FakeGmail,
    graph: FakeGraph,
    engine: Arc<Engine>,
}

async fn world() -> World {
    let (db, google, graph) = (
        db().await,
        FakeGmail::start(OLD).await,
        FakeGraph::start().await,
    );
    for address in [OLD, NEW, OLD_2, NEW_2] {
        graph.add_mailbox(address);
    }
    let urls = BaseUrls {
        google: google.urls().google,
        google_token: google.urls().google_token,
        ..graph.urls()
    };
    // No test waits for a budget.
    let limits = LimitSettings {
        gmail_imports_per_second: 1_000_000,
        graph_requests_per_10_min: 100_000_000,
        ..LimitSettings::default()
    };
    let waits = Waits {
        again: [ms(5), ms(10), ms(20)],
        last: [ms(5), ms(10)],
        away: ms(100),
    };
    let (imap, settings) = (ImapSettings::default(), GraphSettings::default());
    let engine = Engine::with_timing(
        db.store.clone(),
        Connectors::with_waits(imap, settings, limits, urls, waits).unwrap(),
        None,
        EngineSettings::default(),
        RetentionSettings::default(),
        "http://localhost:8080".into(),
        FAST,
    );
    World {
        db,
        google,
        graph,
        engine,
    }
}

fn mail(n: usize) -> Vec<u8> {
    let id = format!("<m{n}@x.example>");
    message(Some(&id), &format!("s{n}"), "text", &[])
}

/// Only its bytes tell which one it is.
fn without_id(n: usize) -> Vec<u8> {
    message(None, &format!("bad {n}"), "text", &[])
}

/// Every request about this mailbox fails from now on, as when nobody is there.
fn away(graph: &FakeGraph, address: &str) {
    for method in ["GET", "POST", "PATCH", "DELETE"] {
        for rest in ["/*", "/*/*", "/*/*/*", "/*/*/*/*"] {
            let all = format!("{method} /users/{address}{rest}");
            graph.fault(&all, ALWAYS, Fault::Status(503));
        }
    }
}

impl World {
    fn put(&self, folder: &[&str], raw: &[u8], at: &str) -> String {
        self.graph.add_message(OLD, folder, raw, at, 9)
    }

    /// Both sides are tested through the public functions.
    async fn job(&self, from: ProviderId, pairs: &[(&str, &str)]) -> Uuid {
        let (store, me) = (&self.db.store, self.db.me);
        let job = store.create_job(self.db.tenant, None).await.unwrap().id;
        let to = ProviderId::Graph;
        store.set_providers(me, job, from, to).await.unwrap();
        let microsoft = |side| NewConnection {
            side,
            auth: AuthMethod::GraphAppOAuth,
            spec: ConnectionSpec::Graph {
                tenant_id: FakeGraph::TENANT.into(),
                client_id: FakeGraph::CLIENT.into(),
                account: None,
            },
            secret: Some(FakeGraph::SECRET.into()),
        };
        let source = match from {
            ProviderId::Gmail => NewConnection {
                side: Side::From,
                auth: AuthMethod::GmailServiceAccountDwd,
                spec: ConnectionSpec::Gmail { account: None },
                secret: Some(self.google.key_file().to_string().into()),
            },
            _ => microsoft(Side::From),
        };
        let wanted = Scope {
            typed_for: Some((source.spec.clone(), source.auth)),
            ..scope(pairs)
        };
        for connection in [source, microsoft(Side::To)] {
            store.set_connection(me, job, connection).await.unwrap();
        }
        store.set_scope(me, job, wanted).await.unwrap();
        for side in [Side::From, Side::To] {
            let tested = self.engine.test_connection(me, job, side).await;
            tested.unwrap().unwrap();
        }
        job
    }

    fn start(&self) -> (CancellationToken, JoinHandle<()>) {
        let stop = CancellationToken::new();
        let run = Arc::clone(&self.engine).run(stop.clone());
        (stop, tokio::spawn(async { run.await.unwrap() }))
    }

    async fn status(&self, job: Uuid) -> JobStatus {
        self.db.store.job(self.db.me, job).await.unwrap().status
    }

    /// Runs the engine until the job has another status than this.
    async fn until_not(&self, job: Uuid, status: JobStatus) -> JobStatus {
        let (stop, run) = self.start();
        let wait = async {
            loop {
                let now = self.status(job).await;
                if now != status {
                    return now;
                }
                sleep(ms(10)).await;
            }
        };
        let ended = timeout(Duration::from_secs(40), wait).await;
        stop.cancel();
        run.await.unwrap();
        ended.unwrap_or(status)
    }

    /// The scan, and yes to its plan. Returns how many messages it counted.
    async fn approved(&self, job: Uuid) -> u64 {
        let (store, me) = (&self.db.store, self.db.me);
        store.start_preflight(me, job).await.unwrap();
        self.until_not(job, JobStatus::PreFlight).await;
        let scanned = store.job(me, job).await.unwrap();
        assert!(scanned.plan.is_some(), "{:?}", scanned.error_code);
        let plan = scanned.plan.unwrap();
        let open = plan.issues.iter().filter(|i| !i.options.is_empty());
        let answers = open.map(|issue| Resolution {
            issue_id: issue.id.clone(),
            action: RemediationAction::MergeFolder,
            new_name: None,
        });
        let answers = answers.collect();
        store.approve(me, job, 1, answers).await.unwrap();
        plan.estimate.message_count
    }

    /// Runs the job to its end. The code is that of the first mailbox.
    async fn end(&self, job: Uuid) -> (JobStatus, Option<String>) {
        let status = self.until_not(job, JobStatus::Running).await;
        (status, self.code(job).await)
    }

    async fn code(&self, job: Uuid) -> Option<String> {
        let mailboxes = self.db.store.mailboxes(self.db.me, job).await.unwrap();
        let code = mailboxes[0].error_code.as_ref().map(ErrorCode::as_str);
        code.map(str::to_owned)
    }

    /// The messages that did not arrive: code and number.
    async fn failures(&self, job: Uuid) -> Vec<(String, i64)> {
        let (_, _, results) = self.db.store.results(self.db.me, job).await.unwrap();
        let failures = results.failures.into_iter();
        failures
            .map(|(code, count)| (code.as_str().to_owned(), count))
            .collect()
    }

    /// Folder and bytes of each message.
    fn mail_of(&self, address: &str) -> Vec<(Vec<String>, Vec<u8>)> {
        let mut all = Vec::new();
        for path in self.graph.folders(address) {
            let names: Vec<_> = path.iter().map(String::as_str).collect();
            let messages = self.graph.folder(address, &names).into_iter();
            all.extend(messages.map(|message| (path.clone(), message.mime)));
        }
        all.sort();
        all
    }

    /// The clock goes on by so many hours. Somebody was at work all the time.
    async fn hours_pass(&self, hours: i32) {
        let later = "update work set failing_since = failing_since - make_interval(hours => $1)";
        let done = sqlx::query(later).bind(hours).execute(&self.db.pool);
        done.await.unwrap();
    }

    /// Two hours pass at each claim that ends without success. Returns how many until the job ends.
    async fn hours_until_the_end(&self, job: Uuid) -> i32 {
        let (stop, run) = self.start();
        let mut hours = 0;
        let mut seen = 0;
        let wait = async {
            while self.status(job).await == JobStatus::Running {
                let attempts = "select max(attempt) from work where kind = 'mailbox' and state = 'ready' and failing_since is not null";
                let attempts = sqlx::query_scalar::<_, Option<i32>>(attempts);
                let attempts = attempts.fetch_one(&self.db.pool).await.unwrap();
                if attempts.is_some_and(|attempts| attempts != seen) {
                    seen = attempts.unwrap_or_default();
                    self.hours_pass(2).await;
                    hours += 2;
                }
                assert!(hours <= 60, "nobody gives this mailbox up");
                sleep(ms(5)).await;
            }
        };
        let ended = timeout(Duration::from_secs(60), wait).await;
        assert!(ended.is_ok(), "after {hours} hours");
        stop.cancel();
        run.await.unwrap();
        hours
    }
}

#[tokio::test]
async fn a_mailbox_of_microsoft_365_arrives_byte_for_byte() {
    let world = world().await;
    let mails: [(&[&str], Vec<u8>); 12] = [
        (&["Inbox"], mail(1)),
        (&["Inbox", "Projects", "2026"], mail(2)),
        (&["Sent Items"], mail(3)),
        (&["Drafts"], mail(4)),
        // No id, and not the same.
        (&["Inbox"], message(None, "same", "one", &[])),
        (&["Inbox"], message(None, "same", "two", &[])),
        // The same id twice, once with other bytes.
        (&["Inbox"], mail(1)),
        (&["Inbox"], message(Some("<m1@x.example>"), "other", "text", &[])),
        (
            &["Inbox"],
            b"Message-ID: <c@x> (comment)\r\nSubject: raw\r\n\r\n8 bit \xe9\xff\r\n".to_vec(),
        ),
        (
            &["Clutter"],
            b"Message-ID: <a1@x>\r\nMessage-ID: <a2@x>\r\nSubject: two ids\r\n\r\nx".to_vec(),
        ),
        (
            &["Calendar mail"],
            b"Message-ID: <meet@x>\r\nMIME-Version: 1.0\r\nContent-Type: text/calendar; method=REQUEST\r\n\r\nBEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".to_vec(),
        ),
        (
            &["Inbox"],
            message(Some("<file@x>"), "file", "text", &[("a.bin", 200_000)]),
        ),
    ];
    for (folder, raw) in &mails {
        world.put(folder, raw, AT);
    }
    let before = world.mail_of(OLD);
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    assert_eq!(world.approved(job).await, 12);
    assert_eq!(world.end(job).await, (JobStatus::Completed, None));

    let arrived = world.mail_of(NEW);
    assert_eq!(arrived.len(), before.len());
    for ((folder, sent), (into, got)) in before.iter().zip(&arrived) {
        assert_eq!(folder, into);
        assert!(sent == got, "{}", String::from_utf8_lossy(sent));
    }
    let (_, _, results) = world.db.store.results(world.db.me, job).await.unwrap();
    assert_eq!(results.matched, Some(true));
    // The old mailbox is as it was, and nobody tried to change it.
    assert_eq!(world.mail_of(OLD), before);
    let mut requests = world.graph.requests();
    requests.retain(|line| line.contains(OLD) && !line.starts_with("GET "));
    assert_eq!(requests, Vec::<String>::new());
}

/// Bad for good: Microsoft 365 answers 500 for each of them, always.
#[tokio::test]
async fn bad_messages_stop_neither_the_scan_nor_the_job() {
    let world = world().await;
    let bad: Vec<_> = (0..20)
        .map(|n| world.put(&["Inbox"], &without_id(n), AT))
        .collect();
    for n in 0..200 {
        world.put(&["Inbox"], &mail(n), LATER);
    }
    for n in 200..210 {
        world.put(&["Work"], &mail(n), AT);
    }
    world.graph.add_message(OLD_2, &["Inbox"], &mail(1), AT, 9);
    let job = world
        .job(ProviderId::Graph, &[(OLD, NEW), (OLD_2, NEW_2)])
        .await;
    for id in &bad {
        let bytes = format!("GET /messages/{id}/$value");
        world.graph.fault(&bytes, ALWAYS, Fault::Status(500));
    }
    assert_eq!(world.approved(job).await, 231);
    assert_eq!(world.end(job).await.0, JobStatus::Partial);
    assert_eq!(world.mail_of(NEW).len(), 210);
    assert_eq!(world.mail_of(NEW_2).len(), 1);
    let failures = world.failures(job).await;
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].1, 20, "{failures:?}");
}

#[tokio::test]
async fn bad_messages_of_gmail_stop_neither_the_scan_nor_the_job() {
    let world = world().await;
    // Gmail lists the newest first.
    let put = |n: i64, id| {
        world
            .google
            .add_message(&["INBOX"], MS + n * 1000, &mail(id))
    };
    let bad: Vec<_> = (0..20).map(|n| put(1_000 + n, 1_000)).collect();
    for n in 0..200 {
        put(n.try_into().unwrap(), n);
    }
    let job = world.job(ProviderId::Gmail, &[(OLD, NEW)]).await;
    for id in &bad {
        let all = format!("GET /messages/{id}");
        world.google.fault(&all, ALWAYS, Fault::Status(500));
    }
    assert_eq!(world.approved(job).await, 220);
    assert_eq!(world.end(job).await.0, JobStatus::Partial);
    assert_eq!(world.mail_of(NEW).len(), 200);
    let failures = world.failures(job).await;
    assert_eq!(failures, [("gmail:500:backendError".to_owned(), 20)]);
}

/// Check and repair asks for the files of each message, and for six of them nobody ever answers.
#[tokio::test]
async fn bad_files_do_not_stop_check_and_repair() {
    let world = world().await;
    let bad: Vec<_> = (0..6)
        .map(|n| world.put(&["Inbox"], &mail(n), AT))
        .collect();
    for n in 10..30 {
        world.put(&["Work"], &mail(n), AT);
    }
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    world.approved(job).await;
    assert_eq!(world.end(job).await, (JobStatus::Completed, None));
    for id in &bad {
        let files = format!("GET /messages/{id}/attachments");
        world.graph.fault(&files, ALWAYS, Fault::Status(500));
    }
    // One copy of a good message is lost.
    let copies = world.graph.folder(NEW, &["Work"]);
    world.graph.remove(NEW, &["Work"], &copies[0].id);
    world.db.store.reconcile(world.db.me, job).await.unwrap();
    let (status, code) = world.end(job).await;
    assert_ne!(status, JobStatus::Running, "{code:?}");
    assert_ne!(status, JobStatus::Failed, "{code:?}");
    assert_eq!(world.graph.folder(NEW, &["Work"]).len(), 20);
    assert_eq!(world.graph.folder(NEW, &["Inbox"]).len(), 6);
}

/// Two short failures with a day of good work between them, in which nothing new arrives.
/// `good`: how long each of the good lists of messages takes.
async fn short_failures(
    world: &World,
    job: Uuid,
    good: &[Duration],
    after_the_copy: Option<usize>,
) {
    let (day, mut passes) = mpsc::unbounded_channel();
    let (count, good) = (good.len(), good.to_vec());
    let trouble = move |graph: &FakeGraph| {
        graph.fault(LIST, ONE_CLAIM, Fault::Status(503));
        for time in good {
            graph.fault(LIST, 1, Fault::Delay(time));
        }
        // Time enough for the clock below.
        graph.fault(LIST, 1, Fault::Delay(ms(300)));
        graph.fault(LIST, ONE_CLAIM, Fault::Status(503));
        graph.before(LIST, ONE_CLAIM + count, move |_| day.send(()).unwrap());
    };
    match after_the_copy {
        Some(messages) => {
            // The last step of each copy.
            world
                .graph
                .before("POST /messages/*/move", messages - 1, trouble);
        }
        None => trouble(&world.graph),
    }
    let (stop, run) = world.start();
    timeout(Duration::from_secs(20), passes.recv())
        .await
        .unwrap();
    let work =
        "select last_error is not null from work where kind = 'mailbox' and state = 'leased'";
    let has_failed = sqlx::query_scalar::<_, bool>(work).fetch_one(&world.db.pool);
    assert!(has_failed.await.unwrap(), "the claim after the failure");
    world.hours_pass(25).await;
    let status = finished(&world.db, job).await;
    stop.cancel();
    run.await.unwrap();
    assert_eq!(
        (status, world.code(job).await),
        (JobStatus::Completed, None)
    );
}

#[tokio::test]
async fn short_failures_a_day_apart_end_no_listing_of_many_folders() {
    let world = world().await;
    for n in 0..8 {
        world.put(&[&format!("F{n}")], &mail(n), AT);
    }
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    world.approved(job).await;
    // Quick ones: only the folders that are finished show that the mailbox is there.
    short_failures(&world, job, &[ms(1); 6], None).await;
}

#[tokio::test]
async fn short_failures_a_day_apart_end_no_listing_of_one_large_folder() {
    let world = world().await;
    for n in 0..1200 {
        world.put(&["Inbox"], &mail(n), AT);
    }
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    world.approved(job).await;
    short_failures(&world, job, &[ms(700)], None).await;
}

#[tokio::test]
async fn short_failures_a_day_apart_end_no_check() {
    let world = world().await;
    for n in 0..8 {
        world.put(&[&format!("F{n}")], &mail(n), AT);
    }
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    world.approved(job).await;
    short_failures(&world, job, &[ms(250); 3], Some(8)).await;
}

/// The other side answers all the time, and slowly: each attempt has much good work to do.
async fn is_given_up_after_a_day(world: &World, job: Uuid) {
    let hours = world.hours_until_the_end(job).await;
    assert!((24..=30).contains(&hours), "{hours}");
    assert_eq!(world.status(job).await, JobStatus::Failed);
    let code = world.code(job).await;
    assert_eq!(code.as_deref(), Some("engine:unreachable"));
}

/// Everything is copied. The second run has nothing to do but to look, and one look at the old mailbox
/// lasts longer than the hour of `FAST`.
#[tokio::test]
async fn a_new_mailbox_that_is_away_ends_the_job_after_a_day() {
    for from in [ProviderId::Graph, ProviderId::Gmail] {
        let world = world().await;
        for n in 0..3 {
            world.put(&["Inbox"], &mail(n), AT);
            let at = MS + i64::try_from(n).unwrap();
            world.google.add_message(&["INBOX"], at, &mail(n));
        }
        let job = world.job(from, &[(OLD, NEW)]).await;
        world.approved(job).await;
        assert_eq!(world.end(job).await, (JobStatus::Completed, None));
        world.db.store.rerun(world.db.me, job).await.unwrap();
        let slow = Fault::Delay(ms(700));
        world.graph.fault(LIST, ALWAYS, slow.clone());
        let graph = world.graph.clone();
        if from == ProviderId::Gmail {
            world.google.fault("GET /messages", ALWAYS, slow);
            let begin = move |_: &FakeGmail| away(&graph, NEW);
            world.google.before("GET /messages", 0, begin);
        } else {
            world.graph.before(LIST, 0, |graph| away(graph, NEW));
        }
        is_given_up_after_a_day(&world, job).await;
    }
}

/// It goes away after its messages were listed for check and repair, while the new mailbox has a short failure.
/// One message has no copy yet, so each later attempt would first read the new mailbox, which is long good work,
/// before it needs the old one.
#[tokio::test]
async fn an_old_mailbox_that_is_away_ends_the_job_after_a_day() {
    for from in [ProviderId::Graph, ProviderId::Gmail] {
        let world = world().await;
        for n in 0..3 {
            world.put(&["Inbox"], &mail(n), AT);
            let at = MS + i64::try_from(n).unwrap();
            world.google.add_message(&["INBOX"], at, &mail(n));
        }
        let job = world.job(from, &[(OLD, NEW)]).await;
        world.approved(job).await;
        assert_eq!(world.end(job).await, (JobStatus::Completed, None));
        world.put(&["Inbox"], &mail(3), AT);
        world.google.add_message(&["INBOX"], MS + 3, &mail(3));
        world.db.store.reconcile(world.db.me, job).await.unwrap();
        let there = "GET /users/x@new.example.com/mailFolders/*/messages";
        world.graph.fault(there, ONE_CLAIM, Fault::Status(503));
        world.graph.fault(there, ALWAYS, Fault::Delay(ms(700)));
        let google = world.google.clone();
        world.graph.before(there, 0, move |graph| {
            away(graph, OLD);
            google.fault("*", ALWAYS, Fault::Status(503));
        });
        is_given_up_after_a_day(&world, job).await;
        assert_eq!(world.mail_of(NEW).len(), 3);
    }
}

/// All else answers, and the other folders are finished in the first attempt.
#[tokio::test]
async fn a_folder_that_is_never_listed_ends_the_job_after_a_day() {
    let world = world().await;
    for n in 0..5 {
        world.put(&[&format!("F{n}")], &mail(n), AT);
    }
    let id = world.graph.add_folder(OLD, &["F2"]);
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    world.approved(job).await;
    let list = format!("GET /mailFolders/{id}/messages");
    world.graph.fault(&list, ALWAYS, Fault::Status(500));
    is_given_up_after_a_day(&world, job).await;
}
