//! Whole jobs through the shipped connectors, from a mailbox in which something is bad, slow or
//! away: what it holds back, and what it must not hold back.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{Db, FAST, db, finished_within, scope};
use emaigrator_connectors::{BaseUrls, ConnectionSpec, Connectors, ImapTls, Waits};
use emaigrator_core::{
    Account, AuthMethod, EngineSettings, ErrorCode, FolderPath, GraphSettings, ImapSettings,
    IssueType, JobStatus, LimitSettings, ProviderId, RemediationAction, RetentionSettings, Side,
};
use emaigrator_engine::{AuditFilter, Engine, NewConnection, Page, Resolution, Scope, Timing};
use emaigrator_testkit::{FakeGmail, FakeGraph, FakeImap, Fault, message};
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
    imap: FakeImap,
    engine: Arc<Engine>,
}

async fn world() -> World {
    world_at(FAST).await
}

async fn world_at(timing: Timing) -> World {
    let (db, google, graph, imap) = (
        db().await,
        FakeGmail::start(OLD).await,
        FakeGraph::start().await,
        FakeImap::start('/').await,
    );
    imap.add_user(OLD, "pw");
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
    let for_imap = ImapSettings {
        allowed_private_hosts: vec!["localhost".into()],
        allowed_ports: vec![imap.port()],
        extra_ca_file: Some(imap.ca_file()),
    };
    let settings = GraphSettings::default();
    let engine = Engine::with_timing(
        db.store.clone(),
        Connectors::with_waits(for_imap, settings, limits, urls, waits).unwrap(),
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
        imap,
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
            ProviderId::Imap => NewConnection {
                side: Side::From,
                auth: AuthMethod::ImapBasic,
                spec: ConnectionSpec::Imap {
                    host: "localhost".into(),
                    port: self.imap.port(),
                    tls: ImapTls::Implicit,
                    account: Some(Account::parse(OLD).unwrap()),
                },
                secret: Some("pw".into()),
            },
            ProviderId::Graph => microsoft(Side::From),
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

    /// So many hours pass at each claim that ends without success. Returns how many until the job ends.
    async fn hours_until_the_end(&self, job: Uuid, each: i32) -> i32 {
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
                    self.hours_pass(each).await;
                    hours += each;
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
    let read = world.put(&["Inbox"], &mail(5), LATER);
    world.graph.mark_read(OLD, &read);
    let before = world.mail_of(OLD);
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    assert_eq!(world.approved(job).await, 13);
    assert_eq!(world.end(job).await, (JobStatus::Completed, None));

    let states = |address| {
        let inbox = world.graph.folder(address, &["Inbox"]).into_iter();
        let states = inbox.map(|found| (found.mime, (found.read, found.received)));
        states.collect::<BTreeMap<_, _>>()
    };
    assert_eq!(states(NEW), states(OLD));
    let later = Some(LATER.to_owned());
    assert_eq!(states(NEW)[&mail(5)], (true, later));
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

/// People do not see them, and programs keep their own data there.
#[tokio::test]
async fn hidden_folders_are_named_in_the_plan_and_stay_where_they_are() {
    let world = world().await;
    let mails: [(&[&str], usize); 5] = [
        (&["Inbox"], 1),
        (&["Work"], 2),
        (&["Files"], 3),
        (&["Files"], 4),
        (&["Yammer"], 5),
    ];
    for (folder, n) in mails {
        world.put(folder, &mail(n), AT);
    }
    for hidden in ["Files", "Yammer"] {
        world.graph.hide(OLD, &[hidden]);
    }
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    assert_eq!(world.approved(job).await, 2);
    let plan = world.db.store.job(world.db.me, job).await.unwrap().plan;
    let mut issues = plan.unwrap().issues;
    issues.retain(|issue| issue.issue_type == IssueType::HiddenFolders);
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].count, Some(3));
    let names = r#"Folders: "Files" and "Yammer"."#;
    assert!(issues[0].description.contains(names), "{issues:?}");

    // The copy, then check and repair. Nobody calls the rest new or missing.
    for run in 0..2 {
        assert_eq!(world.end(job).await, (JobStatus::Completed, None), "{run}");
        assert_eq!(world.mail_of(NEW).len(), 2);
        let folders = world.graph.folders(NEW);
        assert!(!folders.contains(&vec!["Files".to_owned()]), "{folders:?}");
        let (_, _, results) = world.db.store.results(world.db.me, job).await.unwrap();
        assert_eq!((results.counts.total, results.matched), (2, Some(true)));
        world.db.store.reconcile(world.db.me, job).await.unwrap();
    }
}

/// Outlook does not show it, and who deletes the old mailbox would never see the mail in it.
#[tokio::test]
async fn a_hidden_folder_of_the_new_mailbox_gets_no_mail() {
    let world = world().await;
    let folders: [&[&str]; 3] = [&["Files"], &["Files", "Sub"], &["Inbox"]];
    for (n, folder) in (1..).zip(folders) {
        world.put(folder, &mail(n), AT);
    }
    world.graph.add_folder(NEW, &["Files"]);
    world.graph.hide(NEW, &["Files"]);
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    assert_eq!(world.approved(job).await, 3);
    // The copy, then check and repair twice.
    for run in 0..3 {
        assert_eq!(world.end(job).await, (JobStatus::Completed, None), "{run}");
        let found: BTreeSet<_> = world.mail_of(NEW).into_iter().map(|one| one.0).collect();
        let shown: [&[&str]; 3] = [&["Files_"], &["Files_", "Sub"], &["Inbox"]];
        let shown = shown.map(|path| path.iter().map(ToString::to_string).collect());
        assert_eq!(found, BTreeSet::from(shown), "{run}");
        assert_eq!(world.mail_of(NEW).len(), 3);
        let (_, _, results) = world.db.store.results(world.db.me, job).await.unwrap();
        assert_eq!((results.counts.total, results.matched), (3, Some(true)));
        world.db.store.reconcile(world.db.me, job).await.unwrap();
    }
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

/// The mailbox shows a message, and every request for it answers that it is not there. The plan counts it, and the result
/// names it.
#[tokio::test]
async fn a_message_that_is_shown_and_not_found_is_counted_and_named() {
    for from in [ProviderId::Graph, ProviderId::Gmail] {
        let world = world().await;
        let put = |n: usize| {
            let at = MS + i64::try_from(n).unwrap();
            if from == ProviderId::Gmail {
                world.google.add_message(&["INBOX"], at, &mail(n))
            } else {
                world.put(&["Inbox"], &mail(n), AT)
            }
        };
        let ids: Vec<_> = (0..5).map(put).collect();
        let job = world.job(from, &[(OLD, NEW)]).await;
        let (code, paths) = if from == ProviderId::Gmail {
            (
                "gmail:404:notFound",
                vec![format!("GET /messages/{}", ids[2])],
            )
        } else {
            let all = ["", "/*"].map(|rest| format!("GET /messages/{}{rest}", ids[2]));
            ("graph:404:ErrorItemNotFound", all.to_vec())
        };
        for path in &paths {
            world.graph.fault(path, ALWAYS, Fault::Status(404));
            world.google.fault(path, ALWAYS, Fault::Status(404));
        }
        assert_eq!(world.approved(job).await, 5, "{from:?}");
        // The copy, then check and repair.
        for run in 0..2 {
            let what = format!("{from:?}, run {run}");
            assert_eq!(world.end(job).await, (JobStatus::Partial, None), "{what}");
            assert_eq!(world.mail_of(NEW).len(), 4, "{what}");
            let named = [(code.to_owned(), 1)];
            assert_eq!(world.failures(job).await, named, "{what}");
            let (_, _, results) = world.db.store.results(world.db.me, job).await.unwrap();
            assert_eq!(results.counts.total, 5, "{what}");
            world.db.store.reconcile(world.db.me, job).await.unwrap();
        }
        world.graph.heal();
        world.google.heal();
        assert_eq!(world.end(job).await, (JobStatus::Completed, None));
        assert_eq!(world.mail_of(NEW).len(), 5, "{from:?}");
    }
}

/// The copy lacks a file. Somebody deletes the message for good after its folder was listed, right before the program opens it.
#[tokio::test]
async fn mail_that_is_deleted_during_a_repair_is_no_failure() {
    let whole = message(Some("<m1@x.example>"), "s1", "text", &[("a.pdf", 400)]);
    for from in [ProviderId::Graph, ProviderId::Gmail] {
        let world = world().await;
        let id = if from == ProviderId::Gmail {
            world.google.add_message(&["INBOX"], MS, &whole)
        } else {
            world.put(&["Inbox"], &whole, AT)
        };
        // Another tool made it.
        world.graph.add_message(NEW, &["Inbox"], &mail(1), AT, 9);
        let job = world.job(from, &[(OLD, NEW)]).await;
        world.approved(job).await;
        let repair = "update jobs set mode = 'reconcile' where id = $1";
        let repair = sqlx::query(repair).bind(job).execute(&world.db.pool);
        repair.await.unwrap();
        // Gmail gives the names of the files with the whole message, in the listing.
        let gone = id.clone();
        let open = format!("GET /messages/{id}?format=raw");
        world
            .google
            .before(&open, 1, move |google| google.remove_message(&gone));
        let gone = id.clone();
        let open = format!("GET /messages/{id}");
        world
            .graph
            .before(&open, 0, move |graph| graph.remove(OLD, &["Inbox"], &gone));
        for run in 0..2 {
            let what = format!("{from:?}, run {run}");
            assert_eq!(world.end(job).await, (JobStatus::Completed, None), "{what}");
            assert_eq!(world.failures(job).await, [], "{what}");
            assert_eq!(world.mail_of(NEW).len(), 1, "{what}");
            world.db.store.reconcile(world.db.me, job).await.unwrap();
        }
    }
}

/// The trash is not copied. An id finds its message there too.
#[tokio::test]
async fn mail_that_is_deleted_in_both_mailboxes_does_not_come_back() {
    for (from, trash) in [
        (ProviderId::Graph, "Deleted Items"),
        (ProviderId::Gmail, "TRASH"),
    ] {
        let world = world().await;
        let mut ids = Vec::new();
        for n in 0..4 {
            ids.push(if from == ProviderId::Gmail {
                let at = MS + i64::try_from(n).unwrap() * 1000;
                world.google.add_message(&["INBOX"], at, &mail(n))
            } else {
                world.put(&["Inbox"], &mail(n), AT)
            });
        }
        let job = world.job(from, &[(OLD, NEW)]).await;
        let left_out = "update jobs set exclude_folders = jsonb_build_array(jsonb_build_array($2)) where id = $1";
        let left_out = sqlx::query(left_out).bind(job).bind(trash);
        left_out.execute(&world.db.pool).await.unwrap();
        world.approved(job).await;
        assert_eq!(world.end(job).await, (JobStatus::Completed, None));
        for id in &ids[..3] {
            if from == ProviderId::Gmail {
                world.google.set_labels(id, &[trash]);
            } else {
                world.graph.move_message(OLD, id, &[trash]);
            }
        }
        for copy in world.graph.folder(NEW, &["Inbox"]) {
            if copy.mime != mail(3) {
                world.graph.remove(NEW, &["Inbox"], &copy.id);
            }
        }
        for run in 0..2 {
            world.db.store.reconcile(world.db.me, job).await.unwrap();
            let what = format!("{from:?}, run {run}");
            assert_eq!(world.end(job).await, (JobStatus::Completed, None), "{what}");
            let there = world.mail_of(NEW);
            assert!(there.len() == 1 && there[0].1 == mail(3), "{what}");
            let (_, _, results) = world.db.store.results(world.db.me, job).await.unwrap();
            assert_eq!(
                (results.counts.total, results.matched),
                (1, Some(true)),
                "{what}"
            );
        }
    }
}

/// The person does it after the repair has begun, and before the folder has its turn.
#[tokio::test]
async fn mail_that_is_deleted_in_both_mailboxes_during_a_repair_does_not_come_back() {
    for (from, trash) in [
        (ProviderId::Graph, "Deleted Items"),
        (ProviderId::Gmail, "TRASH"),
    ] {
        let world = world().await;
        let mut ids = Vec::new();
        for n in 0..4 {
            ids.push(if from == ProviderId::Gmail {
                let at = MS + i64::try_from(n).unwrap() * 1000;
                world.google.add_message(&["INBOX"], at, &mail(n))
            } else {
                world.put(&["Inbox"], &mail(n), AT)
            });
        }
        let job = world.job(from, &[(OLD, NEW)]).await;
        let left_out = "update jobs set exclude_folders = jsonb_build_array(jsonb_build_array($2)) where id = $1";
        let left_out = sqlx::query(left_out).bind(job).bind(trash);
        left_out.execute(&world.db.pool).await.unwrap();
        world.approved(job).await;
        assert_eq!(world.end(job).await, (JobStatus::Completed, None));
        world.db.store.reconcile(world.db.me, job).await.unwrap();
        // The first look at the copies comes after the listing of the old mailbox.
        let (google, id) = (world.google.clone(), ids[0].clone());
        let copies = "GET /users/x@new.example.com/mailFolders/*/messages";
        world.graph.before(copies, 0, move |graph| {
            if from == ProviderId::Gmail {
                google.set_labels(&id, &[trash]);
            } else {
                graph.move_message(OLD, &id, &[trash]);
            }
            for copy in graph.folder(NEW, &["Inbox"]) {
                if copy.mime == mail(0) {
                    graph.remove(NEW, &["Inbox"], &copy.id);
                }
            }
        });
        assert_eq!(world.end(job).await, (JobStatus::Completed, None));
        assert_eq!(world.mail_of(NEW).len(), 3, "{from:?}");
        let (_, _, results) = world.db.store.results(world.db.me, job).await.unwrap();
        let ended = (results.counts.total, results.matched);
        assert_eq!(ended, (3, Some(true)), "{from:?}");
    }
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

/// Another tool made both copies, one of them without its file. When nobody can say what they lack, nobody may say that all
/// is there. A copy that was compared once, and got its file then, counts like our own.
#[tokio::test]
async fn a_copy_of_another_tool_that_nobody_can_check_is_named() {
    for was_checked in [false, true] {
        let world = world().await;
        let whole = |n: usize| {
            let (id, subject) = (format!("<m{n}@x.example>"), format!("s{n}"));
            message(Some(&id), &subject, "text", &[("a.pdf", 400)])
        };
        let mut ids = Vec::new();
        for (n, copy) in [(1, mail(1)), (2, whole(2))] {
            ids.push(world.put(&["Inbox"], &whole(n), AT));
            world.graph.add_message(NEW, &["Inbox"], &copy, AT, 9);
        }
        for n in 3..20 {
            world.put(&["Work"], &mail(n), AT);
        }
        let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
        world.approved(job).await;
        let repair = "update jobs set mode = 'reconcile' where id = $1";
        let repair = sqlx::query(repair).bind(job).execute(&world.db.pool);
        repair.await.unwrap();
        if was_checked {
            assert_eq!(world.end(job).await, (JobStatus::Completed, None));
            world.db.store.reconcile(world.db.me, job).await.unwrap();
        }
        for id in &ids {
            let files = format!("GET /messages/{id}/attachments");
            world.graph.fault(&files, ALWAYS, Fault::Status(500));
        }
        for run in 0..2 {
            let what = format!("checked before: {was_checked}, run {run}");
            let (status, named) = if was_checked {
                (JobStatus::Completed, vec![])
            } else {
                let code = "graph:500:InternalServerError".to_owned();
                (JobStatus::Partial, vec![(code, 2)])
            };
            assert_eq!(world.end(job).await, (status, None), "{what}");
            assert_eq!(world.failures(job).await, named, "{what}");
            let (_, _, results) = world.db.store.results(world.db.me, job).await.unwrap();
            assert_eq!(results.matched, Some(was_checked), "{what}");
            assert_eq!(world.mail_of(NEW).len(), 19, "{what}");
            world.db.store.reconcile(world.db.me, job).await.unwrap();
        }
    }
}

/// Two short failures with a day of good work between them, in which nothing new arrives.
/// `good`: how long each of the good lists of messages takes. `limit`: for the first failure, and again for the rest.
async fn short_failures(
    world: &World,
    job: Uuid,
    good: &[Duration],
    after_the_copy: Option<usize>,
    limit: Duration,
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
    timeout(limit, passes.recv()).await.unwrap();
    let work =
        "select last_error is not null from work where kind = 'mailbox' and state = 'leased'";
    let has_failed = sqlx::query_scalar::<_, bool>(work).fetch_one(&world.db.pool);
    assert!(has_failed.await.unwrap(), "the claim after the failure");
    world.hours_pass(25).await;
    let status = finished_within(&world.db, job, limit).await;
    stop.cancel();
    run.await.unwrap();
    assert_eq!(
        (status, world.code(job).await),
        (JobStatus::Completed, None)
    );
}

#[tokio::test]
async fn short_failures_a_day_apart_end_no_listing_of_many_folders() {
    // No claim lasts for the hour that is good work too.
    let mut timing = FAST;
    timing.unit_waits[3] = ms(3_000);
    let world = world_at(timing).await;
    for n in 0..8 {
        world.put(&[&format!("F{n}")], &mail(n), AT);
    }
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    world.approved(job).await;
    // Only the folders that are finished show that the mailbox is there.
    short_failures(&world, job, &[ms(1); 6], None, ms(20_000)).await;
}

#[tokio::test]
async fn short_failures_a_day_apart_end_no_listing_of_one_large_folder() {
    let world = world().await;
    for n in 0..1200 {
        world.put(&["Inbox"], &mail(n), AT);
    }
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    world.approved(job).await;
    // 1200 copies take more than 20 s on a computer that is busy.
    short_failures(&world, job, &[ms(700)], None, ms(120_000)).await;
}

#[tokio::test]
async fn short_failures_a_day_apart_end_no_check() {
    let world = world().await;
    for n in 0..8 {
        world.put(&[&format!("F{n}")], &mail(n), AT);
    }
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    world.approved(job).await;
    short_failures(&world, job, &[ms(250); 3], Some(8), ms(20_000)).await;
}

/// The other side answers all the time, and slowly: each attempt has much good work to do.
async fn is_given_up_after_a_day(world: &World, job: Uuid) {
    let hours = world.hours_until_the_end(job, 2).await;
    assert!((24..=30).contains(&hours), "{hours}");
    is_given_up(world, job).await;
}

async fn is_given_up(world: &World, job: Uuid) {
    assert_eq!(world.status(job).await, JobStatus::Failed);
    let code = world.code(job).await;
    assert_eq!(code.as_deref(), Some("engine:unreachable"));
}

/// Everything is copied. The second run has nothing to do but to look, and one look at the old mailbox
/// lasts longer than the hour of `FAST`.
#[tokio::test]
async fn a_new_mailbox_that_is_away_ends_the_job_after_a_day() {
    // Also when the job leaves a folder out.
    for (from, left_out) in [
        (ProviderId::Graph, "[]"),
        (ProviderId::Gmail, "[]"),
        (ProviderId::Graph, r#"[["Old"]]"#),
    ] {
        let world = world().await;
        world.put(&["Old"], &mail(9), AT);
        for n in 0..3 {
            world.put(&["Inbox"], &mail(n), AT);
            let at = MS + i64::try_from(n).unwrap();
            world.google.add_message(&["INBOX"], at, &mail(n));
        }
        let job = world.job(from, &[(OLD, NEW)]).await;
        let leave_out = "update jobs set exclude_folders = $2::text::jsonb where id = $1";
        let leave_out = sqlx::query(leave_out).bind(job).bind(left_out);
        leave_out.execute(&world.db.pool).await.unwrap();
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

/// Each attempt asks for the refused folder once more. The answer is no good work.
async fn a_refused_folder_and_a_broken_one(from: ProviderId, timing: Timing) {
    let world = world_at(timing).await;
    for n in 0..4 {
        let folder = format!("F{n}");
        world.put(&[&folder], &mail(n), AT);
        world.imap.add_folder(OLD, &folder, "");
        let at = "01-May-2026 09:30:00 +0000";
        world.imap.append(OLD, &folder, "", at, &mail(n));
    }
    let job = world.job(from, &[(OLD, NEW)]).await;
    world.approved(job).await;
    for (folder, status, answer) in [
        ("F0", 400, "NO [NOPERM] not yours"),
        ("F2", 500, "NO [UNAVAILABLE] later"),
    ] {
        let id = world.graph.add_folder(OLD, &[folder]);
        let list = format!("GET /mailFolders/{id}/messages");
        world.graph.fault(&list, ALWAYS, Fault::Status(status));
        let examine = format!("EXAMINE {folder}");
        world.imap.answer(&examine, ALWAYS, answer);
    }
    let hours = world.hours_until_the_end(job, 6).await;
    assert!((24..=30).contains(&hours), "{hours}");
    is_given_up(&world, job).await;
}

#[tokio::test]
async fn a_refused_folder_of_microsoft_365_does_not_begin_the_day_anew() {
    a_refused_folder_and_a_broken_one(ProviderId::Graph, FAST).await;
}

#[tokio::test]
async fn a_refused_folder_of_imap_does_not_begin_the_day_anew() {
    let mut timing = FAST;
    // This source waits for seconds before it gives up. That is no hour of good work.
    timing.unit_waits[3] = ms(3_000);
    a_refused_folder_and_a_broken_one(ProviderId::Imap, timing).await;
}

/// The new mailbox gives all its lists but one, and that takes longer than the hour of `FAST` in each attempt.
#[tokio::test]
async fn an_hour_of_good_work_in_each_attempt_does_not_last_for_weeks() {
    let world = world().await;
    for n in 0..3 {
        world.put(&["Inbox"], &mail(n), AT);
    }
    world.graph.add_message(NEW, &["Broken"], &mail(99), AT, 9);
    let job = world.job(ProviderId::Graph, &[(OLD, NEW)]).await;
    world.approved(job).await;
    assert_eq!(world.end(job).await, (JobStatus::Completed, None));
    world.put(&["Inbox"], &mail(3), AT);
    let broken = world.graph.add_folder(NEW, &["Broken"]);
    let broken = format!("GET /mailFolders/{broken}/messages");
    world.graph.fault(&broken, ALWAYS, Fault::Status(500));
    let all = "GET /users/x@new.example.com/mailFolders/*/messages";
    world.graph.fault(all, ALWAYS, Fault::Delay(ms(700)));
    world.db.store.rerun(world.db.me, job).await.unwrap();
    // The next two are the last ones with an hour that counts.
    let many = "update work set attempt = 46 where kind = 'mailbox' and state = 'ready'";
    let many = sqlx::query(many).execute(&world.db.pool).await.unwrap();
    assert_eq!(many.rows_affected(), 1);
    let hours = world.hours_until_the_end(job, 6).await;
    assert!((24..=36).contains(&hours), "{hours}");
    is_given_up(&world, job).await;
}

// ---------- mail that moves, against the truth ----------

/// The same numbers for the same seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mixed = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        usize::try_from((mixed ^ (mixed >> 27)) >> 33).unwrap() % sides
    }
}

const PLACES: [&str; 5] = ["Inbox", "Work", "Old", "Kept", "Misc"];

/// An old mailbox, and what a person knows about it.
#[derive(Clone)]
struct Person {
    from: ProviderId,
    google: FakeGmail,
    graph: FakeGraph,
    old: String,
    new: String,
    truth: Arc<Mutex<Truth>>,
}

#[derive(Default)]
struct Truth {
    /// Folder and id of each message that the old mailbox has.
    live: BTreeMap<usize, (String, String)>,
    /// The label of Gmail for each folder.
    labels: BTreeMap<String, String>,
    next: usize,
    /// The copies that the person has moved in the new mailbox.
    sorted: BTreeSet<usize>,
}

/// Message n. Every fourth has no Message-ID, and every third has one of two that others have too. All have other
/// text and another size.
fn numbered(n: usize) -> Vec<u8> {
    let id = match n % 12 {
        0 | 4 | 8 => None,
        3 | 9 => Some(format!("<twin{}@x.example>", n / 3 % 2)),
        _ => Some(format!("<n{n}@x.example>")),
    };
    message(id.as_deref(), &format!("s{n}."), &"x".repeat(n), &[])
}

fn number_of(mime: &[u8]) -> usize {
    let text = String::from_utf8_lossy(mime);
    let rest = text.split_once("Subject: s").unwrap().1;
    rest.split_once('.').unwrap().0.parse().unwrap()
}

impl Person {
    fn label(&self, truth: &mut Truth, folder: &str) -> String {
        if folder == PLACES[0] {
            return "INBOX".into();
        }
        let next = format!("L{}", truth.next);
        if let Some(label) = truth.labels.get(folder) {
            return label.clone();
        }
        truth.next += 1;
        self.google.add_label(&next, folder);
        truth.labels.insert(folder.into(), next.clone());
        next
    }

    fn arrives(&self, folder: &str) {
        let mut truth = self.truth.lock().unwrap();
        truth.next += 1;
        let n = truth.next;
        let id = if self.from == ProviderId::Gmail {
            let label = self.label(&mut truth, folder);
            let at = MS + i64::try_from(n).unwrap() * 60_000;
            self.google.add_message(&[&label], at, &numbered(n))
        } else {
            let at = format!("2026-05-01T{:02}:{:02}:00Z", n / 60, n % 60);
            let (raw, size) = (numbered(n), i32::try_from(500 + n).unwrap());
            self.graph
                .add_message(&self.old, &[folder], &raw, &at, size)
        };
        truth.live.insert(n, (folder.into(), id));
    }

    fn moves(&self, at: usize, folder: &str) {
        let mut truth = self.truth.lock().unwrap();
        let label = (self.from == ProviderId::Gmail).then(|| self.label(&mut truth, folder));
        let Some(n) = truth.live.keys().nth(at).copied() else {
            return;
        };
        let (now, id) = truth.live.get_mut(&n).unwrap();
        folder.clone_into(now);
        match label {
            Some(label) => self.google.set_labels(id, &[&label]),
            None => self.graph.move_message(&self.old, id, &[folder]),
        }
    }

    fn deletes(&self, at: usize) {
        let mut truth = self.truth.lock().unwrap();
        let Some(n) = truth.live.keys().nth(at).copied() else {
            return;
        };
        let (folder, id) = truth.live.remove(&n).unwrap();
        if self.from == ProviderId::Gmail {
            self.google.remove_message(&id);
        } else {
            self.graph.remove(&self.old, &[&folder], &id);
        }
    }

    /// Not the inbox, and not to a name that is there.
    fn renames(&self, from: &str, to: &str) {
        let mut truth = self.truth.lock().unwrap();
        if from == PLACES[0] || to == PLACES[0] {
            return;
        }
        if self.from == ProviderId::Gmail {
            if truth.labels.contains_key(to) {
                return;
            }
            let Some(label) = truth.labels.remove(from) else {
                return;
            };
            self.google.rename_label(&label, to);
            truth.labels.insert(to.into(), label);
        } else {
            let there = self.graph.folders(&self.old);
            let has = |name: &str| there.iter().any(|path| path[..] == [name]);
            if has(to) || !has(from) {
                return;
            }
            self.graph.rename_folder(&self.old, &[from], to);
        }
        for (folder, _) in truth.live.values_mut() {
            if folder == from {
                to.clone_into(folder);
            }
        }
    }

    /// One thing that a person does in the old mailbox.
    fn act(&self, [what, at, one, two]: [usize; 4]) {
        let count = self.truth.lock().unwrap().live.len().max(1);
        match what {
            0 | 1 => self.arrives(PLACES[one]),
            2 => self.deletes(at % count),
            3 | 4 => self.renames(PLACES[one], PLACES[two]),
            _ => self.moves(at % count, PLACES[one]),
        }
    }

    /// Folder, number and id of each copy. A half one that a lost answer left in the drafts is none.
    fn copies(&self) -> Vec<(String, usize, String)> {
        let mut all = Vec::new();
        for path in self.graph.folders(&self.new) {
            if path[..] == ["Drafts"] {
                continue;
            }
            let names: Vec<_> = path.iter().map(String::as_str).collect();
            let messages = self.graph.folder(&self.new, &names).into_iter();
            all.extend(messages.map(|copy| (path.join("/"), number_of(&copy.mime), copy.id)));
        }
        all
    }

    /// The person deletes or sorts a copy.
    fn tidies(&self, deletes: bool, at: usize, folder: &str) {
        let mut copies = self.copies();
        if copies.is_empty() {
            return;
        }
        let (from, n, id) = copies.swap_remove(at % copies.len());
        if deletes {
            self.graph.remove(&self.new, &[&from], &id);
        } else {
            self.graph.move_message(&self.new, &id, &[folder]);
            self.truth.lock().unwrap().sorted.insert(n);
        }
    }
}

impl World {
    /// Runs the job to its end. `stop`: whoever takes it ends the engine, and a new one goes on.
    async fn end_after_stops(&self, job: Uuid, stop: &Mutex<Option<CancellationToken>>) {
        let wait = async {
            while self.status(job).await == JobStatus::Running {
                let (token, run) = self.start();
                *stop.lock().unwrap() = Some(token.clone());
                while self.status(job).await == JobStatus::Running && !token.is_cancelled() {
                    sleep(ms(5)).await;
                }
                token.cancel();
                run.await.unwrap();
            }
        };
        let ended = timeout(Duration::from_secs(40), wait).await;
        assert!(ended.is_ok(), "the job never ended");
    }

    async fn run_again(&self, job: Uuid, repairs: bool) {
        let mode = "update jobs set mode = 'migrate' where id = $1";
        let mode = sqlx::query(mode).bind(job).execute(&self.db.pool);
        mode.await.unwrap();
        let (store, me) = (&self.db.store, self.db.me);
        let started = if repairs {
            store.reconcile(me, job).await
        } else {
            store.rerun(me, job).await
        };
        started.unwrap();
    }

    /// After a run in which nobody touched anything: the new mailbox, the results and the CSV say all the same, and
    /// it is the truth.
    async fn is_true(&self, person: &Person, job: Uuid, repaired: bool, what: &str) {
        let (store, me) = (&self.db.store, self.db.me);
        let copies = person.copies();
        let (live, sorted) = {
            let truth = person.truth.lock().unwrap();
            (truth.live.clone(), truth.sorted.clone())
        };
        let place: BTreeMap<_, _> = copies.iter().map(|(at, n, _)| (*n, at.clone())).collect();
        assert_eq!(
            place.len(),
            copies.len(),
            "{what}: a message is there twice: {copies:?}"
        );
        let is_missing = |n: &usize| !place.contains_key(n);
        let missing = live.keys().filter(|n| is_missing(n)).count();
        assert!(
            !repaired || missing == 0,
            "{what}: {missing} messages are missing"
        );

        // Gmail has a name of its own for one folder.
        let name = |source: &FolderPath| source.to_string().replace("INBOX", PLACES[0]);

        // The CSV has one line for each message.
        let page = Page {
            limit: Some(500),
            ..Page::default()
        };
        let mut rows = store
            .audit(me, job, AuditFilter::default(), page)
            .await
            .unwrap();
        rows.retain(|row| {
            let code = row.error_code.as_ref().map(ErrorCode::as_str);
            code != Some("engine:source-gone")
        });
        let mut lines = BTreeMap::new();
        for row in &rows {
            assert_eq!(row.status, "Migrated", "{what}");
            let minutes = (row.date.unwrap().unix_timestamp() - person.begin()) / 60;
            let n = usize::try_from(minutes).unwrap();
            assert!(lines.insert(n, row).is_none(), "{what}: {n} has two lines");
            if let Some(at) = place.get(&n).filter(|_| !sorted.contains(&n)) {
                assert_eq!(name(&row.dest), *at, "{what}: the copy of {n}");
                assert_eq!(name(&row.source), *at, "{what}: {n}");
            }
        }
        for n in live.keys().chain(place.keys()) {
            assert!(lines.contains_key(n), "{what}: {n} has no line");
        }

        // The results, folder by folder and as a sum.
        let (_, mailboxes, results) = store.results(me, job).await.unwrap();
        let (mut total, mut found, mut shown) = (0, 0, 0);
        for folder in &results.folders {
            let name = name(&folder.source);
            let own = live.iter().filter(|(_, (at, _))| *at == name);
            let own: Vec<_> = own.map(|(n, _)| n).collect();
            let gone = own.iter().filter(|n| is_missing(n)).count();
            let number = |n: Option<i32>| usize::try_from(n.unwrap()).unwrap();
            assert_eq!(number(folder.source_count), own.len(), "{what}: {name}");
            assert_eq!(number(folder.dest_missing), gone, "{what}: {name}");
            let count = usize::try_from(folder.counts.total).unwrap();
            assert!(count >= own.len(), "{what}: {name}");
            assert_eq!(folder.counts.failed, 0, "{what}: {name}");
            (total, found, shown) = (
                total + count,
                found + number(folder.dest_found),
                shown + own.len(),
            );
        }
        assert_eq!(shown, live.len(), "{what}: a folder is not in the results");
        assert_eq!(total, rows.len(), "{what}");
        assert_eq!(
            usize::try_from(results.counts.total).unwrap(),
            total,
            "{what}"
        );
        assert_eq!(found, place.len(), "{what}");
        assert_eq!(results.matched, Some(missing == 0), "{what}");
        let code = mailboxes[0].error_code.as_ref().map(ErrorCode::as_str);
        let told = (missing > 0).then_some("engine:missing-at-destination");
        assert_eq!(code, told, "{what}");
    }
}

impl Person {
    /// The time of message 0.
    fn begin(&self) -> i64 {
        match self.from {
            ProviderId::Gmail => MS / 1000,
            _ => 1_777_593_600,
        }
    }
}

/// Each seed: a first copy, then twice a run in which much goes wrong, and one in which nothing does.
async fn moved_mail(from: ProviderId, part: u64) {
    const SEEDS: u64 = 125;
    let world = world().await;
    let (mut done, mut labels) = ([0; 3], Vec::<String>::new());
    for seed in part * SEEDS..(part + 1) * SEEDS {
        let mut dice = Dice(seed);
        let person = Person {
            from,
            google: world.google.clone(),
            graph: world.graph.clone(),
            old: if from == ProviderId::Gmail {
                OLD.into()
            } else {
                format!("a{seed}@old.example.com")
            },
            new: format!("x{seed}@new.example.com"),
            truth: Arc::default(),
        };
        // Google has one mailbox, so it is made empty.
        for mail in world.google.messages() {
            world.google.remove_message(&mail.id);
        }
        for label in labels.drain(..) {
            world.google.remove_label(&label);
        }
        world.graph.add_mailbox(&person.old);
        world.graph.add_mailbox(&person.new);
        for _ in 0..4 + dice.roll(6) {
            person.arrives(PLACES[dice.roll(3)]);
        }
        let job = world.job(from, &[(&person.old, &person.new)]).await;
        world.approved(job).await;
        for round in 0..5 {
            let what = format!("{from:?}, seed {seed}, round {round}");
            let is_quiet = round % 2 == 0;
            let repairs = round > 0 && dice.roll(2) == 0;
            if round > 0 {
                for _ in 0..dice.roll(5) {
                    person.act([dice.roll(10), dice.roll(99), dice.roll(5), dice.roll(5)]);
                }
                for _ in 0..dice.roll(3) {
                    let deletes = dice.roll(2) == 0;
                    person.tidies(deletes, dice.roll(99), PLACES[dice.roll(5)]);
                }
                world.run_again(job, repairs).await;
            }
            let stop = Arc::new(Mutex::new(None::<CancellationToken>));
            let is_over = Arc::new(Mutex::new(is_quiet));
            if !is_quiet {
                world.trouble(&person, &mut dice, &stop, &is_over);
            }
            let before: BTreeSet<_> = person.copies().into_iter().map(|copy| copy.2).collect();
            world.end_after_stops(job, &stop).await;
            *is_over.lock().unwrap() = true;
            world.graph.heal();
            world.google.heal();
            let copies = person.copies();
            let numbers: BTreeSet<_> = copies.iter().map(|copy| copy.1).collect();
            assert_eq!(numbers.len(), copies.len(), "{what}: twice: {copies:?}");
            let after: BTreeSet<_> = copies.into_iter().map(|copy| copy.2).collect();
            assert!(before.is_subset(&after), "{what}: a copy is gone");
            if is_quiet {
                world
                    .is_true(&person, job, repairs || round == 0, &what)
                    .await;
            }
            done[round % 2] += 1;
        }
        let truth = person.truth.lock().unwrap();
        done[2] += truth.live.len();
        labels.extend(truth.labels.values().cloned());
    }
    // Else it would be the truth about mail that stays where it is.
    let marks = "select array[count(moved_to), count(copied_to)] from ledger";
    let marks: Vec<i64> = sqlx::query_scalar(marks)
        .fetch_one(&world.db.pool)
        .await
        .unwrap();
    println!("runs, runs with trouble, messages: {done:?}, moved, copied after a move: {marks:?}");
    assert!(marks[0] > 100 && marks[1] > 10, "{marks:?}");
}

impl World {
    /// The person goes on in the old mailbox during the run, requests fail, and the engine is stopped.
    fn trouble(
        &self,
        person: &Person,
        dice: &mut Dice,
        stop: &Arc<Mutex<Option<CancellationToken>>>,
        is_over: &Arc<Mutex<bool>>,
    ) {
        let person_is_at_google = person.from == ProviderId::Gmail;
        for _ in 0..dice.roll(4) {
            let (person, stop, is_over) = (person.clone(), stop.clone(), is_over.clone());
            let stops = dice.roll(3) == 0;
            let what = [dice.roll(10), dice.roll(99), dice.roll(5), dice.roll(5)];
            let act = move || {
                if *is_over.lock().unwrap() {
                    return;
                }
                if stops {
                    let token = stop.lock().unwrap().take();
                    token.inspect(CancellationToken::cancel);
                } else {
                    person.act(what);
                }
            };
            let after = dice.roll(60);
            if person_is_at_google && dice.roll(2) == 0 {
                self.google.before("*", after, move |_| act());
            } else {
                self.graph.before("*", after, move |_| act());
            }
        }
        let new = &person.new;
        for _ in 0..dice.roll(3) {
            let times = [1, 1, 2, 20][dice.roll(4)];
            let (call, fault) = match dice.roll(7) {
                0 => (format!("POST /users/{new}/messages"), Fault::ApplyThenDrop),
                1 => (
                    format!("POST /users/{new}/messages/*/move"),
                    Fault::ApplyThenDrop,
                ),
                2 => (
                    format!("POST /users/{new}/messages/*/move"),
                    Fault::Status(503),
                ),
                3 => (format!("POST /users/{new}/messages"), Fault::Status(400)),
                4 => ("GET /messages/*/$value".into(), Fault::Status(500)),
                5 => ("GET /mailFolders/*/messages".into(), Fault::Status(503)),
                _ => (format!("PATCH /users/{new}/messages/*"), Fault::Status(503)),
            };
            self.graph.fault(&call, times, fault);
            match dice.roll(if person_is_at_google { 4 } else { 1 }) {
                1 => (self.google).fault("GET /messages/*", times, Fault::Status(500)),
                2 => (self.google).fault("GET /messages", times, Fault::Status(503)),
                _ => {}
            }
        }
    }
}

#[tokio::test]
async fn mail_that_moves_in_microsoft_365_ends_as_the_truth_says_1() {
    moved_mail(ProviderId::Graph, 0).await;
}

#[tokio::test]
async fn mail_that_moves_in_microsoft_365_ends_as_the_truth_says_2() {
    moved_mail(ProviderId::Graph, 1).await;
}

#[tokio::test]
async fn mail_that_moves_in_microsoft_365_ends_as_the_truth_says_3() {
    moved_mail(ProviderId::Graph, 2).await;
}

#[tokio::test]
async fn mail_that_moves_in_microsoft_365_ends_as_the_truth_says_4() {
    moved_mail(ProviderId::Graph, 3).await;
}

#[tokio::test]
async fn mail_that_moves_in_gmail_ends_as_the_truth_says_1() {
    moved_mail(ProviderId::Gmail, 0).await;
}

#[tokio::test]
async fn mail_that_moves_in_gmail_ends_as_the_truth_says_2() {
    moved_mail(ProviderId::Gmail, 1).await;
}

#[tokio::test]
async fn mail_that_moves_in_gmail_ends_as_the_truth_says_3() {
    moved_mail(ProviderId::Gmail, 2).await;
}

#[tokio::test]
async fn mail_that_moves_in_gmail_ends_as_the_truth_says_4() {
    moved_mail(ProviderId::Gmail, 3).await;
}
