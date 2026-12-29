//! Whole jobs into an IMAP server, which cannot store the key of a message: every message arrives once, whatever
//! happens on the way.
#![allow(clippy::unwrap_used)]

mod common;
#[path = "../../engine/tests/common/mod.rs"]
mod engine;
#[allow(dead_code)]
#[path = "api/support.rs"]
mod support;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::Arc,
    time::Duration,
};

use emaigrator::{
    output,
    profile::{Connection, Profile},
};
use emaigrator_connectors::{BaseUrls, ConnectionSpec, Connectors, ImapTls, Waits};
use emaigrator_core::{
    Access, AuthMethod, EngineSettings, ErrorCode, GraphSettings, ImapSettings, IssueType,
    JobStatus, LimitSettings, ProviderId, RemediationAction, RetentionSettings, Side,
};
use emaigrator_engine::{Engine, NewConnection, Resolution, Scope};
use emaigrator_testkit::{FakeGraph, FakeImap, Fault, message};
use engine::{Db, FAST, account, db, scope};
use serde_json::{Value, json};
use tokio::{
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const OLD: &str = "a@old.example.com";
const NEW: &str = "a@new.example.com";
/// Every message of a test has this date, unless it says another one: twins are as alike as they can be.
const DATE: &str = "05-Jan-2026 10:00:00 +0000";
const LATER: &str = "05-Jan-2026 10:00:01 +0000";
const MID: &str = "<m1@example.com>";
const TOO_BIG: &str = "NO [TOOBIG] too big";

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

struct World {
    db: Db,
    old: FakeImap,
    new: FakeImap,
    graph: FakeGraph,
    engine: Arc<Engine>,
}

fn settings_for(old: &FakeImap, new: &FakeImap) -> ImapSettings {
    // One file for both servers.
    let both = [old.ca_file(), new.ca_file()].map(|file| fs::read(file).unwrap());
    fs::write(new.ca_file(), both.concat()).unwrap();
    ImapSettings {
        allowed_private_hosts: vec!["localhost".into()],
        allowed_ports: vec![old.port(), new.port()],
        extra_ca_file: Some(new.ca_file()),
    }
}

/// `uidplus`: the new server tells the number of a message that it takes.
async fn world(uidplus: bool) -> World {
    world_with(uidplus, '/').await
}

/// `separator`: between the levels of a folder name of the new server.
async fn world_with(uidplus: bool, separator: char) -> World {
    let (db, old, new, graph) = (
        db().await,
        FakeImap::start('/').await,
        FakeImap::start(separator).await,
        FakeGraph::start().await,
    );
    old.add_user(OLD, "old-pw");
    new.add_user(NEW, "new-pw");
    if !uidplus {
        new.without("UIDPLUS");
    }
    let waits = Waits {
        again: [ms(5), ms(10), ms(20)],
        last: [ms(5), ms(10)],
        away: ms(100),
    };
    let limits = LimitSettings {
        graph_requests_per_10_min: 100_000_000,
        ..LimitSettings::default()
    };
    let graph_settings = GraphSettings::default();
    let imap = settings_for(&old, &new);
    let urls: BaseUrls = graph.urls();
    let engine = Engine::with_timing(
        db.store.clone(),
        Connectors::with_waits(imap, graph_settings, limits, urls, waits).unwrap(),
        None,
        EngineSettings::default(),
        RetentionSettings::default(),
        "http://localhost:8080".into(),
        FAST,
    );
    World {
        db,
        old,
        new,
        graph,
        engine,
    }
}

/// A message whose subject says which one it is.
fn mail(id: &str, name: &str) -> Vec<u8> {
    message(Some(id), name, &format!("body of {name}"), &[])
}

fn subject(mime: &[u8]) -> String {
    let text = String::from_utf8_lossy(mime);
    let rest = text.split_once("Subject: ").unwrap().1;
    rest.split_once("\r\n").unwrap().0.to_owned()
}

impl World {
    fn put(&self, folder: &str, id: &str, name: &str) {
        self.put_at(folder, id, name, DATE);
    }

    fn put_at(&self, folder: &str, id: &str, name: &str, date: &str) {
        if !self.old.folders(OLD).iter().any(|known| known == folder) {
            self.old.add_folder(OLD, folder, "");
        }
        self.old
            .append(OLD, folder, "\\Seen", date, &mail(id, name));
    }

    /// `one` and `two` with one Message-ID in the Inbox.
    fn put_twins(&self) {
        self.put("INBOX", MID, "one");
        self.put("INBOX", MID, "two");
    }

    /// The subjects of what lies in a folder of the new mailbox, sorted.
    fn there(&self, folder: &str) -> Vec<String> {
        let all = self.new.messages(NEW, folder).into_iter();
        let mut all: Vec<_> = all.map(|message| subject(&message.mime)).collect();
        all.sort();
        all
    }

    /// The writes into this folder of the new mailbox.
    fn writes(&self, folder: &str) -> usize {
        let start = format!("APPEND {folder} ");
        let quoted = format!("APPEND \"{folder}\" ");
        let all = self.new.commands();
        let is_one = |line: &&String| line.starts_with(&start) || line.starts_with(&quoted);
        all.iter().filter(is_one).count()
    }

    fn imap(&self, side: Side) -> NewConnection {
        let (server, address, secret) = match side {
            Side::From => (&self.old, OLD, "old-pw"),
            Side::To => (&self.new, NEW, "new-pw"),
        };
        NewConnection {
            side,
            auth: AuthMethod::ImapBasic,
            spec: ConnectionSpec::Imap {
                host: "localhost".into(),
                port: server.port(),
                tls: ImapTls::Implicit,
                account: Some(account(address)),
            },
            secret: Some(secret.into()),
        }
    }

    async fn job(&self) -> Uuid {
        self.job_from(ProviderId::Imap).await
    }

    /// A job for the one mailbox, tested, and with a scan that has begun.
    async fn scanning(&self, from: ProviderId) -> Uuid {
        self.scanning_of(from, &[(OLD, NEW)]).await
    }

    async fn scanning_of(&self, from: ProviderId, pairs: &[(&str, &str)]) -> Uuid {
        let (store, me) = (&self.db.store, self.db.me);
        let job = store.create_job(self.db.tenant, None).await.unwrap().id;
        let to = ProviderId::Imap;
        store.set_providers(me, job, from, to).await.unwrap();
        let source = match from {
            ProviderId::Graph => NewConnection {
                side: Side::From,
                auth: AuthMethod::GraphAppOAuth,
                spec: ConnectionSpec::Graph {
                    tenant_id: FakeGraph::TENANT.into(),
                    client_id: FakeGraph::CLIENT.into(),
                    account: None,
                },
                secret: Some(FakeGraph::SECRET.into()),
            },
            _ => self.imap(Side::From),
        };
        let wanted = Scope {
            typed_for: Some((source.spec.clone(), source.auth)),
            ..scope(pairs)
        };
        for connection in [source, self.imap(Side::To)] {
            store.set_connection(me, job, connection).await.unwrap();
        }
        store.set_scope(me, job, wanted).await.unwrap();
        for side in [Side::From, Side::To] {
            let tested = self.engine.test_connection(me, job, side).await;
            tested.unwrap().unwrap();
        }
        store.start_preflight(me, job).await.unwrap();
        job
    }

    /// A job for the one mailbox, tested, scanned and approved.
    async fn job_from(&self, from: ProviderId) -> Uuid {
        let job = self.scanning(from).await;
        self.approved(job).await
    }

    /// The same for these pairs.
    async fn job_of(&self, pairs: &[(&str, &str)]) -> Uuid {
        let job = self.scanning_of(ProviderId::Imap, pairs).await;
        self.approved(job).await
    }

    async fn approved(&self, job: Uuid) -> Uuid {
        let (store, me) = (&self.db.store, self.db.me);
        self.until_not(job, JobStatus::PreFlight).await;
        let plan = store.job(me, job).await.unwrap().plan.unwrap();
        let open = plan.issues.iter().filter(|i| !i.options.is_empty());
        let answers = open.map(|issue| Resolution {
            issue_id: issue.id.clone(),
            action: RemediationAction::MergeFolder,
            new_name: None,
        });
        let answers = answers.collect();
        store.approve(me, job, 1, answers).await.unwrap();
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

    /// Runs the job to its end.
    async fn end(&self, job: Uuid) -> JobStatus {
        self.until_not(job, JobStatus::Running).await
    }

    async fn rerun(&self, job: Uuid) -> JobStatus {
        self.db.store.rerun(self.db.me, job).await.unwrap();
        self.end(job).await
    }

    async fn reconcile(&self, job: Uuid) -> JobStatus {
        self.db.store.reconcile(self.db.me, job).await.unwrap();
        self.end(job).await
    }

    /// Status and code of each row, in the order of the old mailbox.
    async fn rows(&self) -> Vec<(String, Option<String>)> {
        let rows = "select status, error_code from ledger order by id";
        let rows = sqlx::query_as(rows).fetch_all(&self.db.pool).await;
        rows.unwrap()
    }

    /// How many ids of copies there are, and how many different ones.
    async fn ids(&self) -> (i64, i64) {
        let ids = "select count(dest_id), count(distinct dest_id) from ledger";
        let ids = sqlx::query_as(ids).fetch_one(&self.db.pool).await;
        ids.unwrap()
    }

    /// `dest_missing` of a folder of the old mailbox.
    async fn missing(&self, folder: &str) -> Option<i32> {
        let missing = "select dest_missing from folders where source_path = to_jsonb(array[$1])";
        let missing = sqlx::query_scalar(missing).bind(folder);
        missing.fetch_one(&self.db.pool).await.unwrap()
    }

    async fn code(&self, job: Uuid) -> Option<String> {
        let mailboxes = self.db.store.mailboxes(self.db.me, job).await.unwrap();
        let code = mailboxes[0].error_code.as_ref().map(ErrorCode::as_str);
        code.map(str::to_owned)
    }
}

fn migrated(count: usize) -> Vec<(String, Option<String>)> {
    vec![("Migrated".into(), None); count]
}

/// On a server that tells the number of a new message, and on one that does not.
const BOTH: [bool; 2] = [true, false];
/// The same, and whether its search finds a header.
const SERVERS: [(bool, bool); 4] = [(true, true), (true, false), (false, true), (false, false)];

#[tokio::test]
async fn mail_new_9_repeat_after_a_lost_answer_writes_once() {
    for (uidplus, finds_headers) in SERVERS {
        let world = world(uidplus).await;
        if !finds_headers {
            world.new.find_no_headers();
        }
        world.put("INBOX", MID, "one");
        let job = world.job().await;
        world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
        assert_eq!(world.end(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), ["one"]);
        assert_eq!(world.rows().await, migrated(1));
        assert_eq!(world.writes("INBOX"), 1);
    }
}

#[tokio::test]
async fn mail_new_9_second_copy_of_one_message_id_is_still_written() {
    for (uidplus, finds_headers) in SERVERS {
        let world = world(uidplus).await;
        if !finds_headers {
            world.new.find_no_headers();
        }
        world.put_twins();
        let job = world.job().await;
        // The first one arrives, and the second one is lost on its way.
        world.new.fault("APPEND", 1, Fault::Delay(ms(0)));
        world.new.fault("APPEND", 1, Fault::DropConnection);
        assert_eq!(world.end(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), ["one", "two"]);
        assert_eq!(world.writes("INBOX"), 3);
        assert_eq!(world.ids().await, (2, 2));
    }
}

#[tokio::test]
async fn mail_new_9_second_copy_is_still_written_after_the_worker_ended() {
    for uidplus in BOTH {
        let world = world(uidplus).await;
        world.put_twins();
        let job = world.job().await;
        world.new.fault("APPEND", 1, Fault::Delay(ms(0)));
        world.new.fault("APPEND", 1, Fault::Delay(ms(60_000)));
        let (stop, run) = world.start();
        while world.writes("INBOX") < 2 {
            sleep(ms(5)).await;
        }
        stop.cancel();
        run.await.unwrap();
        let states = world.rows().await.into_iter().map(|row| row.0);
        assert_eq!(states.collect::<Vec<_>>(), ["Migrated", "Writing"]);
        assert_eq!(world.end(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), ["one", "two"]);
        assert_eq!(world.ids().await, (2, 2));
    }
}

#[tokio::test]
async fn mail_new_9_a_refused_first_copy_is_written_in_the_next_run() {
    for (uidplus, numbered_anew) in [(true, false), (false, false), (true, true), (false, true)] {
        let world = world(uidplus).await;
        world.put_twins();
        let job = world.job().await;
        world.new.answer("APPEND", 1, TOO_BIG);
        assert_eq!(world.end(job).await, JobStatus::Partial);
        assert_eq!(world.there("INBOX"), ["two"]);
        let too_big = ("Failed".into(), Some("imap:too-big".into()));
        assert_eq!(world.rows().await, [&[too_big], &migrated(1)[..]].concat());

        if numbered_anew {
            world.new.set_uidvalidity(NEW, "INBOX", 77);
        }
        let what = format!("{uidplus} {numbered_anew}");
        assert_eq!(world.rerun(job).await, JobStatus::Completed, "{what}");
        assert_eq!(world.there("INBOX"), ["one", "two"], "{what}");
        assert_eq!(world.ids().await, (2, 2), "{what}");
        assert_eq!(world.missing("INBOX").await, Some(0), "{what}");
    }
}

#[tokio::test]
async fn mail_new_9_a_lost_answer_after_a_refused_twin_writes_once() {
    for (uidplus, finds_headers) in SERVERS {
        let world = world(uidplus).await;
        if !finds_headers {
            world.new.find_no_headers();
        }
        world.put_twins();
        let job = world.job().await;
        world.new.answer("APPEND", 1, TOO_BIG);
        world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
        assert_eq!(world.end(job).await, JobStatus::Partial);
        assert_eq!(world.there("INBOX"), ["two"]);
        assert_eq!(world.rerun(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), ["one", "two"]);
        assert_eq!(world.ids().await, (2, 2));
    }
}

/// The row of the first one says that it failed, but its copy is there. The second one must not take it for its own.
#[tokio::test]
async fn mail_new_9_a_lost_answer_after_a_twin_that_failed_loses_none() {
    for (uidplus, finds_headers) in SERVERS {
        let world = world(uidplus).await;
        if !finds_headers {
            world.new.find_no_headers();
        }
        world.put_twins();
        let job = world.job().await;
        // The first one arrives, and no look for it gets an answer. The second one is lost on its way.
        world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
        world.new.fault("UID SEARCH UID", 3, Fault::DropConnection);
        world.new.fault("APPEND", 1, Fault::DropConnection);
        let what = format!("{uidplus} {finds_headers}");
        assert_eq!(world.end(job).await, JobStatus::Partial, "{what}");
        assert_eq!(world.there("INBOX"), ["one", "two"], "{what}");
        assert_eq!(world.rerun(job).await, JobStatus::Completed, "{what}");
        assert_eq!(world.there("INBOX"), ["one", "two"], "{what}");
        assert_eq!(world.ids().await, (2, 2), "{what}");
    }
}

/// Nor when the connection breaks before the second one was sent at all.
#[tokio::test]
async fn a_break_right_before_the_first_write_loses_no_twin() {
    for (uidplus, finds_headers) in SERVERS {
        let world = world(uidplus).await;
        if !finds_headers {
            world.new.find_no_headers();
        }
        world.put_twins();
        let job = world.job().await;
        world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
        world.new.fault("UID SEARCH UID", 3, Fault::DropConnection);
        let status = "STATUS INBOX (UIDNEXT UIDVALIDITY)";
        world.new.fault(status, 1, Fault::Delay(ms(0)));
        world.new.fault(status, 1, Fault::DropConnection);
        let what = format!("{uidplus} {finds_headers}");
        assert_eq!(world.end(job).await, JobStatus::Partial, "{what}");
        assert_eq!(world.there("INBOX"), ["one", "two"], "{what}");
        assert_eq!(world.rerun(job).await, JobStatus::Completed, "{what}");
        assert_eq!(world.there("INBOX"), ["one", "two"], "{what}");
        assert_eq!(world.ids().await, (2, 2), "{what}");
    }
}

/// Both failed in the first run and did not arrive. In the second one the answers for the first of them are lost, so its row fails again
/// although its copy is there. That copy came after the first try of the second one too.
#[tokio::test]
async fn two_messages_that_failed_do_not_share_a_copy() {
    for (uidplus, finds_headers) in SERVERS {
        let world = world(uidplus).await;
        if !finds_headers {
            world.new.find_no_headers();
        }
        world.put_twins();
        let job = world.job().await;
        let what = format!("{uidplus} {finds_headers}");
        world.new.fault("APPEND", 8, Fault::DropConnection);
        assert_eq!(world.end(job).await, JobStatus::Partial, "{what}");
        world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
        world.new.fault("UID SEARCH UID", 3, Fault::DropConnection);
        assert_eq!(world.rerun(job).await, JobStatus::Partial, "{what}");
        assert_eq!(world.rerun(job).await, JobStatus::Completed, "{what}");
        assert_eq!(world.there("INBOX"), ["one", "two"], "{what}");
        assert_eq!(world.ids().await, (2, 2), "{what}");
    }
}

#[tokio::test]
async fn mail_new_9_a_cancelled_write_keeps_its_own_copy() {
    for uidplus in BOTH {
        let mut world = world(uidplus).await;
        world.engine = slow(&world);
        world.put_twins();
        let job = world.job().await;
        world.new.answer("APPEND", 1, TOO_BIG);
        world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
        let (stop, run) = world.start();
        while world.there("INBOX").is_empty() {
            sleep(ms(5)).await;
        }
        // During the wait before the second try.
        world.db.store.cancel(world.db.me, job).await.unwrap();
        while world.status(job).await == JobStatus::Running {
            sleep(ms(10)).await;
        }
        stop.cancel();
        run.await.unwrap();
        assert_eq!(world.status(job).await, JobStatus::Cancelled);
        let states = world.rows().await.into_iter().map(|row| row.0);
        assert_eq!(states.collect::<Vec<_>>(), ["Failed", "Writing"]);
        assert_eq!(world.there("INBOX"), ["two"]);

        assert_eq!(world.rerun(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), ["one", "two"]);
        assert_eq!(world.ids().await, (2, 2));
    }
}

/// The engine of this world, with a second between two tries of one message.
fn slow(world: &World) -> Arc<Engine> {
    let mut timing = FAST;
    timing.message_waits = [ms(1_000); 3];
    let imap = settings_for(&world.old, &world.new);
    let limits = LimitSettings::default();
    let urls = world.graph.urls();
    Engine::with_timing(
        world.db.store.clone(),
        Connectors::new(imap, GraphSettings::default(), limits, urls).unwrap(),
        None,
        EngineSettings::default(),
        RetentionSettings::default(),
        "http://localhost:8080".into(),
        timing,
    )
}

#[tokio::test]
async fn imap_reconcile_after_a_new_uidvalidity_loses_nothing() {
    // The second pair has the approved fix `MergeFolder`: both are the folder for sent mail.
    for (first, second) in [("INBOX", "INBOX"), ("Sent", "Sent Items")] {
        for uidplus in BOTH {
            let world = world(uidplus).await;
            world.put(first, MID, "one");
            world.put(second, MID, "two");
            let job = world.job().await;
            world.new.answer("APPEND", 1, TOO_BIG);
            assert_eq!(world.end(job).await, JobStatus::Partial);
            assert_eq!(world.there(first), ["two"]);
            world.new.set_uidvalidity(NEW, first, 77);
            let what = format!("{first} {second} {uidplus}");
            assert_eq!(world.reconcile(job).await, JobStatus::Completed, "{what}");
            assert_eq!(world.there(first), ["one", "two"], "{what}");
            assert_eq!(world.ids().await, (2, 2), "{what}");
        }
    }
}

/// The copy of `one` has a new number, and its row, of the folder whose turn comes later, still has the old one. It counts once.
#[tokio::test]
async fn a_lost_answer_beside_a_renumbered_copy_writes_once() {
    let others = [(true, true, false), (false, true, false)];
    let servers = SERVERS.map(|(uidplus, finds_headers)| (uidplus, finds_headers, true));
    for (uidplus, finds_headers, tells_next) in servers.into_iter().chain(others) {
        let world = world(uidplus).await;
        if !finds_headers {
            world.new.find_no_headers();
        }
        // Then the header is all that the connector can look for.
        if !tells_next {
            world.new.answer("STATUS", 999, "NO not now");
        }
        world.old.add_folder(OLD, "Sent", "");
        world.put("Sent Items", MID, "one");
        let job = world.job().await;
        assert_eq!(world.end(job).await, JobStatus::Completed);
        world.new.set_uidvalidity(NEW, "Sent", 77);
        world.put_at("Sent", MID, "two", LATER);
        world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
        assert_eq!(world.rerun(job).await, JobStatus::Completed);
        assert_eq!(world.there("Sent"), ["one", "two"], "{uidplus}");
        assert_eq!(world.ids().await, (2, 2));
    }
}

/// Nobody can know which of the two is left, so nothing is written and both stay open. The job never says that it is complete.
#[tokio::test]
async fn a_deleted_twin_in_a_renumbered_folder_is_never_called_copied() {
    let world = world(true).await;
    // Of another size: else each copy would be right for each of them.
    world.put("INBOX", MID, "one");
    world.put("INBOX", MID, "three");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    let of_one = world.new.messages(NEW, "INBOX")[0].uid;
    world.new.remove(NEW, "INBOX", of_one);
    world.new.set_uidvalidity(NEW, "INBOX", 77);

    assert_eq!(world.rerun(job).await, JobStatus::Partial);
    assert_eq!(world.missing("INBOX").await, Some(2));
    assert_eq!(world.reconcile(job).await, JobStatus::Partial);
    assert_eq!(world.there("INBOX"), ["three"]);
    let unclear = (
        "Failed".to_owned(),
        Some("engine:same-message-id".to_owned()),
    );
    assert_eq!(world.rows().await, vec![unclear; 2]);
}

/// The same for two old folders that become one. The folder that is looked at first must not leave the copy to the message of the other one.
#[tokio::test]
async fn a_deleted_twin_of_two_folders_in_a_renumbered_one_is_never_called_copied() {
    for deleted in [0, 1] {
        let world = world(true).await;
        world.put("Sent", MID, "one");
        world.put("Sent Items", MID, "three");
        let job = world.job().await;
        assert_eq!(world.end(job).await, JobStatus::Completed);
        let uid = world.new.messages(NEW, "Sent")[deleted].uid;
        world.new.remove(NEW, "Sent", uid);
        world.new.set_uidvalidity(NEW, "Sent", 77);
        let left = world.there("Sent");
        for _ in 0..2 {
            assert_eq!(world.reconcile(job).await, JobStatus::Partial);
            assert_eq!(world.there("Sent"), left);
        }
    }
}

/// The check stores the new numbers, so after it everybody knows again whose copy is gone.
#[tokio::test]
async fn the_check_learns_the_new_numbers_of_a_folder() {
    let world = world(true).await;
    world.put("INBOX", MID, "one");
    world.put("INBOX", MID, "three");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    world.new.set_uidvalidity(NEW, "INBOX", 77);
    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    let of_one = world.new.messages(NEW, "INBOX")[0].uid;
    world.new.remove(NEW, "INBOX", of_one);

    assert_eq!(world.rerun(job).await, JobStatus::Partial);
    assert_eq!(world.missing("INBOX").await, Some(1));
    assert_eq!(world.reconcile(job).await, JobStatus::Completed);
    assert_eq!(world.there("INBOX"), ["one", "three"]);
}

/// The server numbers the folder anew right before it takes `three`. So this copy has a new number, and those before it have old ones. The
/// person deletes it before the check, and the check still has to learn the numbers of the others.
#[tokio::test]
async fn one_missing_copy_with_a_new_number_does_not_stop_the_learning() {
    let world = world(true).await;
    world.put("INBOX", MID, "one");
    world.put("INBOX", "<m2@example.com>", "two");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    world.put("INBOX", "<m3@example.com>", "three");
    world.put("Work", "<m4@example.com>", "four");
    let before = world.writes("INBOX");
    world.new.fault("APPEND", 1, Fault::Delay(ms(1_000)));
    // No check before the person has deleted it.
    world.new.answer("APPEND", 1000, "NO [UNAVAILABLE] later");
    world.db.store.rerun(world.db.me, job).await.unwrap();
    let (stop, run) = world.start();
    let wait = async {
        while world.writes("INBOX") == before {
            sleep(ms(10)).await;
        }
        world.new.set_uidvalidity(NEW, "INBOX", 77);
        while world
            .rows()
            .await
            .iter()
            .filter(|row| row.0 == "Migrated")
            .count()
            < 3
        {
            sleep(ms(10)).await;
        }
    };
    timeout(Duration::from_secs(40), wait).await.unwrap();
    stop.cancel();
    run.await.unwrap();
    world.new.heal();
    let three = world.new.messages(NEW, "INBOX").pop().unwrap();
    assert_eq!(subject(&three.mime), "three");
    world.new.remove(NEW, "INBOX", three.uid);

    assert_eq!(world.end(job).await, JobStatus::Partial);
    assert_eq!(world.missing("INBOX").await, Some(1));
}

/// The server marks no folder for sent mail. After the first run a mail program of the person makes one of its own there.
#[tokio::test]
async fn a_new_folder_for_sent_mail_takes_no_mail_from_the_one_in_use() {
    // What was there, what comes, and where the mail goes. A new migration finds its folder only by the name.
    for (before, later, used, has_name) in [
        (None, "Sent", "Sent Items", true),
        (Some("Gesendet"), "Sent Items", "Gesendet", false),
    ] {
        let world = world(true).await;
        if let Some(before) = before {
            world.new.add_folder(NEW, before, "");
        }
        world.put("Sent Items", MID, "one");
        let job = world.job().await;
        assert_eq!(world.end(job).await, JobStatus::Completed);
        assert_eq!(world.there(used), ["one"]);
        world.new.add_folder(NEW, later, "");

        world.put("Sent Items", "<m2@example.com>", "two");
        assert_eq!(world.rerun(job).await, JobStatus::Completed);
        world.new.set_uidvalidity(NEW, used, 77);
        assert_eq!(world.reconcile(job).await, JobStatus::Completed);
        assert_eq!(world.there(used), ["one", "two"]);
        assert_eq!(world.there(later), [""; 0]);
        if has_name {
            let second = world.job().await;
            assert_eq!(world.end(second).await, JobStatus::Completed);
            assert_eq!(world.there(used), ["one", "two"]);
            assert_eq!(world.there(later), [""; 0]);
        }
        // Nothing can lie in it any more, so another one has to do.
        world.new.add_folder(NEW, used, "\\Noselect");
        assert_eq!(world.reconcile(job).await, JobStatus::Completed);
        assert_eq!(world.there(later), ["one", "two"]);
    }
}

/// The server has no such name for a folder, so its copies are found by the name that the ledger has kept.
#[tokio::test]
async fn a_folder_with_another_name_at_the_server_is_found_by_the_check() {
    let world = world_with(true, '.').await;
    world.put("v1.0", MID, "one");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    assert_eq!(world.new.folders(NEW), ["INBOX", "v1_0"]);
    world.new.set_uidvalidity(NEW, "v1_0", 77);
    // Until the connector gives up. The next claim goes on with the check, and asks for no folder any more.
    world.new.answer("EXAMINE", 4, "NO [UNAVAILABLE] later");
    let sign_ins = || {
        let all = world.new.commands();
        all.iter().filter(|line| line.starts_with("AUTH")).count()
    };
    let before = sign_ins();
    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    assert_eq!(sign_ins(), before + 2);
    assert_eq!(world.missing("v1.0").await, Some(0));
}

/// In a new number there is no sign that a copy was moved, so nobody searches the whole mailbox for each of them.
#[tokio::test]
async fn new_numbers_make_nobody_read_the_other_folders() {
    let world = world(true).await;
    world.put("INBOX", MID, "one");
    world.new.add_folder(NEW, "Kept", "");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    world.new.set_uidvalidity(NEW, "INBOX", 77);
    let before = world.new.commands().len();
    assert_eq!(world.reconcile(job).await, JobStatus::Completed);
    let commands = world.new.commands().split_off(before);
    assert!(
        commands.iter().any(|line| line == "EXAMINE INBOX"),
        "{commands:?}"
    );
    assert!(
        !commands.iter().any(|line| line == "EXAMINE Kept"),
        "{commands:?}"
    );
    assert_eq!(world.writes("INBOX"), 1);
}

/// We wrote it whole or not at all, so nobody asks for the files of our copies, however the server shows them.
#[tokio::test]
async fn the_files_of_our_own_copies_are_not_compared() {
    for numbered_anew in [false, true] {
        let world = world(true).await;
        let with_file = message(Some(MID), "one", "b", &[("a.pdf", 5_000)]);
        world.old.append(OLD, "INBOX", "", DATE, &with_file);
        let job = world.job().await;
        assert_eq!(world.end(job).await, JobStatus::Completed);
        if numbered_anew {
            world.new.set_uidvalidity(NEW, "INBOX", 77);
        }
        let before = world.new.commands().len();
        assert_eq!(world.reconcile(job).await, JobStatus::Completed);
        let commands = world.new.commands().split_off(before);
        let asks = |line: &String| line.contains("BODYSTRUCTURE");
        assert!(!commands.iter().any(asks), "{commands:?}");
        assert_eq!(world.there("INBOX"), ["one"]);
    }
}

/// No message of an IMAP server can be changed, so the person has to help. The copy of the other tool stays as it is.
#[tokio::test]
async fn a_copy_of_another_tool_without_its_file_is_told() {
    let world = world(true).await;
    let whole = message(Some(MID), "one", "b", &[("a.pdf", 5_000)]);
    world.old.append(OLD, "INBOX", "", DATE, &whole);
    let without = message(Some(MID), "one", "b", &[]);
    world.new.append(NEW, "INBOX", "", DATE, &without);
    let job = world.job().await;
    // Run compares no files.
    assert_eq!(world.end(job).await, JobStatus::Completed);
    assert_eq!(world.reconcile(job).await, JobStatus::Partial);
    let code = Some("imap:cannot-add-attachment".to_owned());
    assert_eq!(world.rows().await, [("Failed".to_owned(), code)]);
    let there = world.new.messages(NEW, "INBOX");
    assert_eq!(there.len(), 1);
    assert_eq!(there[0].mime, without);
}

/// A message that moved at the source keeps its copy, and that copy still counts for the folder in which it lies: `three` goes there after
/// it, with the same Message-ID, and its lost answer must not find the copy of `one`.
#[tokio::test]
async fn a_copy_stays_that_of_its_message_after_a_move_at_the_source() {
    for (uidplus, numbered_anew) in [(true, false), (false, false), (true, true), (false, true)] {
        let world = world(uidplus).await;
        world.graph.add_mailbox(OLD);
        let put = |name| {
            let (mime, date) = (mail(MID, name), "2026-01-05T10:00:00Z");
            let size = i32::try_from(mime.len()).unwrap();
            (world.graph).add_message(OLD, &["Inbox"], &mime, date, size)
        };
        let one = put("one");
        let job = world.job_from(ProviderId::Graph).await;
        assert_eq!(world.end(job).await, JobStatus::Completed);
        world.graph.move_message(OLD, &one, &["Work"]);
        put("three");
        if numbered_anew {
            world.new.set_uidvalidity(NEW, "INBOX", 77);
        }
        world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
        let what = format!("{uidplus} {numbered_anew}");
        let status = world.rerun(job).await;
        assert_eq!(world.there("INBOX"), ["one", "three"], "{what}");
        assert_eq!(world.writes("INBOX"), 2, "{what}");
        assert_eq!(world.ids().await, (2, 2), "{what}");
        if !numbered_anew {
            assert_eq!(status, JobStatus::Completed, "{what}");
            continue;
        }
        // Known limit: nobody looks in the Inbox for the new number of a message that is in `Work` now.
        assert_eq!(status, JobStatus::Partial, "{what}");
        assert_eq!(world.reconcile(job).await, JobStatus::Completed, "{what}");
        assert_eq!(world.there("INBOX"), ["one", "three"], "{what}");
        assert_eq!(world.there("Work"), ["one"], "{what}");
    }
}

/// The check before the run calls them one folder, and the user agreed. This server keeps both.
#[tokio::test]
async fn folders_that_differ_in_letter_case_stay_apart() {
    let world = world(true).await;
    world.put("Work", MID, "one");
    world.put("work", MID, "two");
    let job = world.job().await;
    world.new.answer("APPEND", 1, TOO_BIG);
    assert_eq!(world.end(job).await, JobStatus::Partial);
    assert_eq!(world.new.folders(NEW), ["INBOX", "Work", "work"]);
    world.new.set_uidvalidity(NEW, "work", 77);
    // Else `two` would be thought to have two places, and `one` could not be told from it.
    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    assert_eq!(
        [world.there("Work"), world.there("work")],
        [["one"], ["two"]]
    );
}

#[tokio::test]
async fn mail_new_9_second_job_copies_nothing_twice() {
    for uidplus in BOTH {
        let world = world(uidplus).await;
        for n in 0..5 {
            world.put("INBOX", &format!("<i{n}@example.com>"), &format!("i{n}"));
        }
        for n in 0..3 {
            world.put("Projects", &format!("<p{n}@example.com>"), &format!("p{n}"));
        }
        let first = world.job().await;
        assert_eq!(world.end(first).await, JobStatus::Completed);
        let written = world.writes("INBOX") + world.writes("Projects");
        assert_eq!(written, 8);

        let second = world.job().await;
        assert_eq!(world.end(second).await, JobStatus::Completed);
        let written = world.writes("INBOX") + world.writes("Projects");
        assert_eq!(written, 8, "the second job wrote");
        assert_eq!(world.rows().await, migrated(16));
        let there = [world.there("INBOX"), world.there("Projects")].concat();
        assert_eq!(there, ["i0", "i1", "i2", "i3", "i4", "p0", "p1", "p2"]);
    }
}

/// The first job copied only one of two messages with one Message-ID. The second job knows nothing of that: it sees one copy, and tells the
/// two apart by their seconds. When these are equal it writes nothing and names both. The first job still knows which one is missing.
#[tokio::test]
async fn a_second_job_loses_no_twin_that_the_first_one_could_not_copy() {
    for (second, is_told_apart) in [(DATE, false), (LATER, true)] {
        let world = world(true).await;
        world.put("INBOX", MID, "one");
        world.put_at("INBOX", MID, "three", second);
        let first = world.job().await;
        world.new.answer("APPEND", 1, TOO_BIG);
        assert_eq!(world.end(first).await, JobStatus::Partial);
        assert_eq!(world.there("INBOX"), ["three"]);

        let other = world.job().await;
        let status = world.end(other).await;
        if is_told_apart {
            assert_eq!(status, JobStatus::Completed);
            assert_eq!(world.there("INBOX"), ["one", "three"]);
            continue;
        }
        assert_eq!(status, JobStatus::Partial);
        assert_eq!(world.there("INBOX"), ["three"]);
        let codes = world.rows().await.into_iter().skip(2).map(|row| row.1);
        let unclear = Some("engine:same-message-id".to_owned());
        assert_eq!(codes.collect::<Vec<_>>(), vec![unclear; 2]);
        assert_eq!(world.rerun(first).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), ["one", "three"]);
    }
}

/// The new mailbox is in use already, and has other mail with the same Message-ID: the copy that a list sent, or another page of a scanner
/// that gives each mail one id. Known limit: a tool that copied the mail there and lost its date looks the same, so that mail is there twice.
#[tokio::test]
async fn mail_of_another_second_in_the_new_mailbox_is_no_copy() {
    for (there, expected) in [(DATE, &["one"][..]), (LATER, &["of the list", "one"])] {
        let world = world(true).await;
        world.put("INBOX", MID, "one");
        let of_list = mail(MID, if there == DATE { "one" } else { "of the list" });
        world.new.append(NEW, "INBOX", "", there, &of_list);
        let job = world.job().await;
        assert_eq!(world.end(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), expected);
        // The next runs know which one is ours.
        assert_eq!(world.rerun(job).await, JobStatus::Completed);
        assert_eq!(world.reconcile(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), expected);
        // And so does a new migration.
        let second = world.job().await;
        assert_eq!(world.end(second).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), expected);
    }
}

/// The same when the write of ours was cut off: the next claim does not know whether it has arrived. It does not take the other mail for it,
/// and finds ours when it is there.
#[tokio::test]
async fn a_write_that_was_cut_off_takes_no_mail_of_another_second() {
    for (uidplus, finds_headers) in SERVERS {
        for cut in ["refused", "arrived", "stopped", "checked"] {
            let what = format!("{cut} {uidplus} {finds_headers}");
            let world = world(uidplus).await;
            if !finds_headers {
                world.new.find_no_headers();
            }
            world.put("INBOX", MID, "one");
            let of_list = mail(MID, "of the list");
            world.new.append(NEW, "INBOX", "", LATER, &of_list);
            let job = world.job().await;
            match cut {
                "refused" => world.new.answer("APPEND", 1, "NO [UNAVAILABLE] later"),
                "arrived" => {
                    world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
                    // No look for it gets an answer in this claim.
                    world.new.answer("EXAMINE", 1, "NO [UNAVAILABLE] later");
                }
                _ => {
                    world.new.fault("APPEND", 1, Fault::Delay(ms(60_000)));
                    let (stop, run) = world.start();
                    while world.writes("INBOX") == 0 {
                        sleep(ms(5)).await;
                    }
                    stop.cancel();
                    run.await.unwrap();
                    assert_eq!(world.rows().await, [("Writing".into(), None)], "{what}");
                }
            }
            let status = if cut == "checked" {
                world.db.store.cancel(world.db.me, job).await.unwrap();
                world.until_not(job, JobStatus::Running).await;
                world.reconcile(job).await
            } else {
                world.end(job).await
            };
            assert_eq!(status, JobStatus::Completed, "{what}");
            let writes = if cut == "arrived" { 1 } else { 2 };
            assert_eq!(world.writes("INBOX"), writes, "{what}");
            assert_eq!(world.there("INBOX"), ["of the list", "one"], "{what}");
            assert_eq!(world.rerun(job).await, JobStatus::Completed, "{what}");
            assert_eq!(world.there("INBOX"), ["of the list", "one"], "{what}");
        }
    }
}

/// Cyrus keeps our folders below `INBOX.` and those of all at the top. No mail of the person goes there, whether we have such a folder or not.
#[tokio::test]
async fn mail_never_goes_into_a_shared_folder_at_the_top() {
    for (folder, mark, has_own) in [
        ("Archive", "", true),
        ("Projects", "", false),
        ("Sent", "", true),
        ("Sent", "", false),
        ("Sent", "\\Sent", true),
    ] {
        let what = format!("{folder} {mark} {has_own}");
        let world = world_with(true, '.').await;
        world.new.set_prefix("INBOX.");
        world.new.share_the_top();
        world.new.add_folder(NEW, folder, mark);
        let own = format!("INBOX.{folder}");
        if has_own {
            world.new.add_folder(NEW, &own, "");
        }
        world.put(folder, MID, "private");
        let job = world.job().await;
        assert_eq!(world.end(job).await, JobStatus::Completed, "{what}");
        assert_eq!(world.there(folder), [""; 0], "{what}");
        assert_eq!(world.there(&own), ["private"], "{what}");
    }
}

/// The old server shows folders of other people too (MAIL-I30). Their mail is not for the new mailbox of this person, and the plan says so.
#[tokio::test]
async fn folders_of_others_are_named_in_the_plan_and_stay_where_they_are() {
    for has_others in [true, false] {
        let world = world(true).await;
        world.put("INBOX", MID, "one");
        world.put("Work", MID, "three");
        if has_others {
            world.put("user/ann", "<ann@example.com>", "of ann");
            world.put("#shared/team", "<team@example.com>", "of all");
            world.old.add_folder(OLD, "#shared/empty", "");
        }
        let job = world.job().await;
        let plan = world.db.store.job(world.db.me, job).await.unwrap().plan;
        let plan = plan.unwrap();
        assert_eq!(
            (plan.estimate.folder_count, plan.estimate.message_count),
            (2, 2)
        );
        let named = plan
            .issues
            .iter()
            .map(|issue| (issue.issue_type, issue.count));
        let expected = [(IssueType::HiddenFolders, Some(2))];
        assert_eq!(
            named.collect::<Vec<_>>(),
            expected[..usize::from(has_others)]
        );
        if has_others {
            let theirs = r##"Folders: "user/ann" and "#shared/team"."##;
            assert!(plan.issues[0].description.contains(theirs), "{plan:?}");
        }

        // The copy, then check and repair. Nobody calls the rest missing.
        assert_eq!(world.end(job).await, JobStatus::Completed);
        assert_eq!(world.reconcile(job).await, JobStatus::Completed);
        assert_eq!(world.new.folders(NEW), ["INBOX", "Work"]);
        assert_eq!(world.there("INBOX"), ["one"]);
        let (_, _, results) = world.db.store.results(world.db.me, job).await.unwrap();
        assert_eq!((results.counts.total, results.matched), (2, Some(true)));
    }
}

/// An unknown command is to be answered with BAD. Some servers end the session instead.
#[tokio::test]
async fn a_server_that_leaves_at_an_unknown_command_is_still_copied() {
    let world = world(true).await;
    world.put("INBOX", MID, "one");
    for server in [&world.old, &world.new] {
        server.without("NAMESPACE");
        server.fault("NAMESPACE", 9999, Fault::DropConnection);
    }
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    assert_eq!(world.there("INBOX"), ["one"]);
    for server in [&world.old, &world.new] {
        assert!(!server.commands().contains(&"NAMESPACE".to_owned()));
    }
}

/// The plan says that the mail of others is not copied. One refusal on the way does not change that.
#[tokio::test]
async fn one_refusal_of_namespace_copies_no_mail_of_others() {
    for (in_scan, new_has_others) in [(false, false), (false, true), (true, false), (true, true)] {
        let world = world(true).await;
        if !new_has_others {
            world.new.without("NAMESPACE");
        }
        world.put("INBOX", MID, "one");
        world.put("Work", MID, "three");
        world.put("user/ann", "<ann@example.com>", "of ann");
        let refuse = || world.old.answer("NAMESPACE", 1, "NO not now");
        let job = world.scanning(ProviderId::Imap).await;
        if in_scan {
            refuse();
        }
        let job = world.approved(job).await;
        let plan = world.db.store.job(world.db.me, job).await.unwrap().plan;
        let issues = plan.unwrap().issues;
        let named: Vec<_> = issues.iter().map(|issue| issue.issue_type).collect();
        assert_eq!(named, [IssueType::HiddenFolders]);
        if !in_scan {
            refuse();
        }
        let status = world.end(job).await;
        let (_, _, results) = world.db.store.results(world.db.me, job).await.unwrap();
        let result = (status, results.counts.total, results.matched);
        assert_eq!(result, (JobStatus::Completed, 2, Some(true)));
        assert_eq!(world.new.folders(NEW), ["INBOX", "Work"]);
    }
}

/// The old server calls a folder shared only after the first run has copied it. Nobody may take its mail for deleted.
#[tokio::test]
async fn a_copied_folder_that_is_shared_now_is_left_out_by_name() {
    let world = world(true).await;
    world.old.answer("NAMESPACE", 9999, "BAD unknown command");
    world.put("INBOX", MID, "one");
    world.put("user", "<large@example.com>", "large");
    world.put("user", "<two@example.com>", "two");
    let job = world.job().await;
    world.new.answer("APPEND user", 1, TOO_BIG);
    assert_eq!(world.end(job).await, JobStatus::Partial);
    assert_eq!(world.there("user"), ["two"]);

    world.old.heal();
    world.put("user", "<new@example.com>", "new");
    // Run again, then check and repair.
    for repairs in [false, true] {
        let status = if repairs {
            world.reconcile(job).await
        } else {
            world.rerun(job).await
        };
        assert_eq!(status, JobStatus::Partial, "{repairs}");
        let (_, _, results) = world.db.store.results(world.db.me, job).await.unwrap();
        let refused = results.folders.iter().filter_map(|folder| {
            let code = folder.error.as_ref()?;
            Some((folder.source.to_string(), code.as_str()))
        });
        let refused: Vec<_> = refused.collect();
        assert_eq!(refused, [("user".to_owned(), "engine:folder-of-others")]);
        assert_eq!(results.counts.total, 3);
        assert_ne!(results.matched, Some(true));
        let rows = world.rows().await;
        let too_big = ("Failed".into(), Some("imap:too-big".into()));
        assert!(rows.contains(&too_big), "{rows:?}");
        assert_eq!(world.there("user"), ["two"]);
    }
}

/// Known limit, at every provider: a new message with the Message-ID and the size of one that left the folder counts as that one come back.
#[tokio::test]
async fn a_new_message_can_count_for_one_that_left() {
    let world = world(true).await;
    world.put("INBOX", MID, "one");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    let uid = world.old.messages(OLD, "INBOX")[0].uid;
    world.old.remove(OLD, "INBOX", uid);
    world.put_at("INBOX", MID, "two", LATER);
    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    assert_eq!(world.reconcile(job).await, JobStatus::Completed);
    assert_eq!(world.there("INBOX"), ["one"]);
}

/// Known limit: `one` arrives and its answer is lost, then `two` is refused or lost. `two` counts as copied when no look for `one` got an
/// answer and the server does not tell its next number, or when `one` moved in the old mailbox before the next run.
#[tokio::test]
async fn a_lost_answer_can_leave_a_copy_to_the_twin() {
    let world = world(true).await;
    world.put_twins();
    let job = world.job().await;
    world.new.answer("STATUS", 100, "NO not told");
    world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
    (world.new).fault("UID SEARCH HEADER", 3, Fault::DropConnection);
    world.new.fault("APPEND", 1, Fault::DropConnection);
    assert_eq!(world.end(job).await, JobStatus::Partial);
    world.new.heal();
    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    assert_eq!(world.there("INBOX"), ["one", "one"]);

    let world = self::world(true).await;
    world.graph.add_mailbox(OLD);
    world.graph.add_folder(OLD, &["Work"]);
    let put = |name| {
        let (mime, date) = (mail(MID, name), "2026-01-05T10:00:00Z");
        let size = i32::try_from(mime.len()).unwrap();
        (world.graph).add_message(OLD, &["Work"], &mime, date, size)
    };
    let one = put("one");
    put("two");
    let job = world.job_from(ProviderId::Graph).await;
    world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
    (world.new).fault("UID SEARCH UID", 3, Fault::DropConnection);
    world.new.answer("APPEND", 1, TOO_BIG);
    assert_eq!(world.end(job).await, JobStatus::Partial);
    world.graph.move_message(OLD, &one, &["Inbox"]);
    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    assert_eq!(world.there("INBOX"), ["one"]);
    assert_eq!(world.there("Work"), ["one"]);
}

/// Known limit: the person deleted the copy, and the server gave the folder new numbers. Then the only mail with the Message-ID counts,
/// whatever its second is.
#[tokio::test]
async fn after_new_numbers_other_mail_can_count_for_a_deleted_copy() {
    let world = world(true).await;
    world.put("INBOX", MID, "one");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    let uid = world.new.messages(NEW, "INBOX")[0].uid;
    world.new.remove(NEW, "INBOX", uid);
    (world.new).append(NEW, "INBOX", "", LATER, &mail(MID, "of the list"));
    assert_eq!(world.rerun(job).await, JobStatus::Partial);
    world.new.set_uidvalidity(NEW, "INBOX", 77);
    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    assert_eq!(world.there("INBOX"), ["of the list"]);
}

/// Two old folders become one, the server refuses one of two twins, and it gives the folder new numbers. Nothing of the refused one can be
/// there, so the copy is that of the other one. When an answer for the refused one was lost before, nobody can say that, and both are told.
#[tokio::test]
async fn a_refused_message_holds_no_copy_back() {
    for was_lost in [false, true] {
        let world = world(true).await;
        world.put("Sent", MID, "one");
        world.put("Sent Items", MID, "three");
        let job = world.job().await;
        if was_lost {
            world.new.fault("APPEND", 1, Fault::DropConnection);
        }
        world.new.answer("APPEND", 1, TOO_BIG);
        assert_eq!(world.end(job).await, JobStatus::Partial);
        world.new.set_uidvalidity(NEW, "Sent", 77);
        let of_three = if was_lost {
            ("Failed", Some("engine:same-message-id"))
        } else {
            ("Migrated", None)
        };
        for _ in 0..2 {
            world.new.answer("APPEND", 1, TOO_BIG);
            assert_eq!(world.reconcile(job).await, JobStatus::Partial);
            let (status, code) = world.rows().await.remove(1);
            assert_eq!((status.as_str(), code.as_deref()), of_three);
            assert_eq!(world.there("Sent"), ["three"]);
        }
        if !was_lost {
            // The server takes larger messages now.
            world.new.heal();
            assert_eq!(world.rerun(job).await, JobStatus::Completed);
            assert_eq!(world.there("Sent"), ["one", "three"]);
        }
    }
}

/// Both got the mail, each in its own second and with its own text.
#[tokio::test]
async fn two_old_mailboxes_with_one_message_id_both_arrive() {
    let world = world(true).await;
    let bob = "b@old.example.com";
    world.old.add_user(bob, &format!("pw-{bob}"));
    world.put("INBOX", MID, "one");
    (world.old).append(bob, "INBOX", "", LATER, &mail(MID, "of the list"));
    let job = world.job_of(&[(OLD, NEW), (bob, NEW)]).await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    assert_eq!(world.there("INBOX"), ["of the list", "one"]);
}

/// What nobody can recognise is written by each new job.
#[tokio::test]
async fn mail_without_a_message_id_is_copied_by_each_job() {
    let world = world(true).await;
    let mime = message(None, "none", "body", &[]);
    world.old.append(OLD, "INBOX", "", DATE, &mime);
    for count in 1..=2 {
        let job = world.job().await;
        assert_eq!(world.end(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), vec!["none"; count]);
        assert_eq!(world.rerun(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), vec!["none"; count]);
    }
}

/// The person moved a copy: it is missed, and written again. Known limit: while a message with its Message-ID and its second still has to
/// arrive in the folder where it is now, it is taken for that one.
#[tokio::test]
async fn mail_that_the_person_moves_is_missed_or_taken_for_another() {
    for (second, is_taken) in [(DATE, true), (LATER, false)] {
        let world = world(true).await;
        world.put("INBOX", MID, "one");
        world.put_at("Work", MID, "three", second);
        let job = world.job().await;
        // The rows of the Inbox come first.
        world.new.fault("APPEND", 1, Fault::Delay(ms(0)));
        world.new.answer("APPEND", 1, TOO_BIG);
        assert_eq!(world.end(job).await, JobStatus::Partial);
        let (uid, copy) = (world.new.messages(NEW, "INBOX")[0].uid, mail(MID, "one"));
        world.new.remove(NEW, "INBOX", uid);
        world.new.append(NEW, "Work", "", DATE, &copy);

        let in_work = if is_taken {
            &["one"][..]
        } else {
            &["one", "three"]
        };
        assert_eq!(world.rerun(job).await, JobStatus::Partial);
        assert_eq!(world.missing("INBOX").await, Some(1));
        assert_eq!(world.there("Work"), in_work);
        assert_eq!(world.reconcile(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), ["one"]);
        assert_eq!(world.there("Work"), in_work);
    }
}

/// The same with a copy of another tool, which we found and did not write: its second says that it is not `three`.
#[tokio::test]
async fn a_found_copy_that_the_person_moves_is_not_taken_for_a_mail_of_another_second() {
    for was_stopped in [false, true] {
        let world = world(true).await;
        world.put("INBOX", MID, "one");
        world.put_at("Work", MID, "three", LATER);
        let copy = mail(MID, "one");
        world.new.append(NEW, "INBOX", "", DATE, &copy);
        let job = world.job().await;
        if was_stopped {
            world.new.fault("APPEND", 1, Fault::Delay(ms(60_000)));
            let (stop, run) = world.start();
            while world.writes("Work") == 0 {
                sleep(ms(5)).await;
            }
            stop.cancel();
            run.await.unwrap();
        } else {
            world.new.answer("APPEND", 1, TOO_BIG);
            assert_eq!(world.end(job).await, JobStatus::Partial);
        }
        let uid = world.new.messages(NEW, "INBOX")[0].uid;
        world.new.remove(NEW, "INBOX", uid);
        world.new.append(NEW, "Work", "", DATE, &copy);

        let status = if was_stopped {
            world.end(job).await
        } else {
            world.rerun(job).await
        };
        assert_eq!(status, JobStatus::Partial, "{was_stopped}");
        assert_eq!(world.there("Work"), ["one", "three"], "{was_stopped}");
        assert_eq!(world.reconcile(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), ["one"]);
        assert_eq!(world.there("Work"), ["one", "three"]);
    }
}

#[tokio::test]
async fn mail_in_another_folder_is_copied_again() {
    let world = world(true).await;
    world.put("INBOX", MID, "one");
    world.new.add_folder(NEW, "Kept", "");
    world.new.append(NEW, "Kept", "", DATE, &mail(MID, "kept"));
    let other = mail("<m9@example.com>", "nine");
    world.new.append(NEW, "INBOX", "", DATE, &other);
    let job = world.job().await;
    let before = world.new.commands().len();
    assert_eq!(world.end(job).await, JobStatus::Completed);
    assert_eq!(world.there("INBOX"), ["nine", "one"]);
    let commands = world.new.commands().split_off(before);
    let reads = |line: &String| line.starts_with("EXAMINE") && line.contains("Kept");
    assert!(!commands.iter().any(reads), "{commands:?}");
}

#[tokio::test]
async fn imap_a_deleted_copy_is_missed_and_repaired() {
    for uidplus in BOTH {
        let world = world(uidplus).await;
        world.put_twins();
        world.put("Projects", "<p1@example.com>", "p1");
        let job = world.job().await;
        assert_eq!(world.end(job).await, JobStatus::Completed);
        // The numbers are the same in both folders.
        let first = |folder| world.new.messages(NEW, folder)[0].uid;
        assert_eq!(first("INBOX"), first("Projects"));
        world.new.remove(NEW, "INBOX", first("INBOX"));

        assert_eq!(world.rerun(job).await, JobStatus::Partial);
        assert_eq!(world.missing("INBOX").await, Some(1));
        assert_eq!(world.missing("Projects").await, Some(0));
        let missing = Some("engine:missing-at-destination".into());
        assert_eq!(world.code(job).await, missing);
        assert_eq!(world.there("INBOX"), ["two"]);

        assert_eq!(world.reconcile(job).await, JobStatus::Completed);
        assert_eq!(world.there("INBOX"), ["one", "two"]);
        assert_eq!(world.there("Projects"), ["p1"]);
    }
}

/// The person deleted it, so only check and repair may bring it back.
#[tokio::test]
async fn a_new_run_does_not_bring_back_what_the_person_deleted() {
    let world = world(true).await;
    world.put("INBOX", MID, "one");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    let of_one = world.new.messages(NEW, "INBOX")[0].uid;
    world.new.remove(NEW, "INBOX", of_one);
    // Something to do in the same folder.
    world.put("INBOX", "<m2@example.com>", "two");
    assert_eq!(world.rerun(job).await, JobStatus::Partial);
    assert_eq!(world.there("INBOX"), ["two"]);
    assert_eq!(world.missing("INBOX").await, Some(1));
}

/// The copy that the person deleted was that of `one`, and what is left is that of `two`, also when nobody knows yet
/// that it is.
#[tokio::test]
async fn a_deleted_copy_does_not_take_that_of_its_twin() {
    let mut world = world(true).await;
    world.engine = slow(&world);
    world.put_twins();
    let job = world.job().await;
    world.new.fault("APPEND", 1, Fault::Delay(ms(0)));
    world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
    let (stop, run) = world.start();
    while world.there("INBOX").len() < 2 {
        sleep(ms(5)).await;
    }
    world.db.store.cancel(world.db.me, job).await.unwrap();
    while world.status(job).await == JobStatus::Running {
        sleep(ms(10)).await;
    }
    stop.cancel();
    run.await.unwrap();
    let states = world.rows().await.into_iter().map(|row| row.0);
    assert_eq!(states.collect::<Vec<_>>(), ["Migrated", "Writing"]);
    let of_one = world.new.messages(NEW, "INBOX")[0].uid;
    world.new.remove(NEW, "INBOX", of_one);
    assert_eq!(world.there("INBOX"), ["two"]);

    assert_eq!(world.reconcile(job).await, JobStatus::Completed);
    assert_eq!(world.there("INBOX"), ["one", "two"]);
}

/// Both servers refuse with the same words, and the person must know which password to type again.
#[tokio::test]
async fn the_scan_names_the_mailbox_that_refused() {
    for (is_old, mailbox) in [(true, "Old mailbox"), (false, "New mailbox")] {
        let world = world(true).await;
        let job = world.scanning(ProviderId::Imap).await;
        let server = if is_old { &world.old } else { &world.new };
        server.answer("AUTHENTICATE", 9, "NO [AUTHENTICATIONFAILED] no");
        server.answer("LOGIN", 9, "NO [AUTHENTICATIONFAILED] no");
        let status = world.until_not(job, JobStatus::PreFlight).await;
        assert_eq!(status, JobStatus::Draft);
        let stored = world.db.store.job(world.db.me, job).await.unwrap();
        let codes = [
            stored.error_code.unwrap(),
            ErrorCode::new(&world.code(job).await.unwrap()),
        ];
        for code in codes {
            let text = output::explained(&code);
            let start = format!("{mailbox}: The mail server refused the sign-in. ");
            assert!(text.starts_with(&start), "{text}");
            let answer = emaigrator_server::wire::explained(&code);
            assert_eq!(answer.code, "IMAP_AUTH_FAILED");
            assert_eq!(format!("{} ", answer.diagnosis), start);
        }
    }
}

/// A server that is away is asked again for a day. A password that it refuses is not: that needs the person.
#[tokio::test]
async fn a_new_server_that_is_away_is_waited_for_and_a_refused_password_is_not() {
    let world = world(true).await;
    world.put("INBOX", MID, "one");
    let job = world.job().await;
    for sign_in in ["AUTHENTICATE", "LOGIN"] {
        world
            .new
            .answer(sign_in, 999, "NO [UNAVAILABLE] later (hunter2)");
    }
    let is_waiting = "select count(*) from work where kind = 'mailbox' and failing_since is not null and last_error = 'imap:unavailable:new-mailbox'";
    let heal = async {
        while sqlx::query_scalar::<_, i64>(is_waiting)
            .fetch_one(&world.db.pool)
            .await
            .unwrap()
            == 0
        {
            sleep(ms(5)).await;
        }
        assert_eq!(world.writes("INBOX"), 0);
        world.new.heal();
    };
    let (status, ()) = tokio::join!(world.end(job), heal);
    assert_eq!(status, JobStatus::Completed);
    assert_eq!(world.there("INBOX"), ["one"]);

    world.put("INBOX", "<m2@example.com>", "two");
    for sign_in in ["AUTHENTICATE", "LOGIN"] {
        world
            .new
            .answer(sign_in, 999, "NO [AUTHENTICATIONFAILED] no (hunter2)");
    }
    assert_eq!(world.rerun(job).await, JobStatus::Failed);
    let code = world.code(job).await;
    assert_eq!(code.as_deref(), Some("imap:auth-failed:new-mailbox"));
    // The message is not lost: its row is open.
    world.new.heal();
    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    assert_eq!(world.there("INBOX"), ["one", "two"]);
}

const NOT_THE_ACCOUNT: &str = "Destination mailbox at row 2 is not the account of the connection.";

/// `PATCH /endpoints` and the profile refuse this destination until it is switched on, so both tests go past that.
#[tokio::test(flavor = "multi_thread")]
async fn imap_destination_takes_one_account() {
    let app = support::TestApp::start().await;
    for account in [NEW, "c@new.example.com"] {
        app.imap.add_user(account, support::SECRET);
    }
    let client = app.admin().await;
    let job = app.draft(&client).await;
    let store = &app.state.store;
    let (imap, system) = (ProviderId::Imap, Access::System);
    store.set_providers(system, job, imap, imap).await.unwrap();
    let put = async |path: &str, body: &Value| {
        let url = format!("{}/api/v1/migrations/{job}/{path}", app.url);
        let answer = client.put(url).json(body).send().await.unwrap();
        (
            answer.status().as_u16(),
            answer.json::<Value>().await.unwrap(),
        )
    };
    for (side, account) in [("from", OLD), ("to", NEW)] {
        let (status, body) = put(&format!("connection/{side}"), &app.imap_side(account)).await;
        assert_eq!(status, 200, "{body}");
    }
    let scope = |second: &str| {
        let pair = |from: &str, to: &str| json!({ "sourceMailbox": from, "destMailbox": to, "sourceSecret": "pw" });
        let source = app.imap_side(OLD);
        json!({
            "isBatch": true,
            "pairs": [pair(OLD, NEW), pair("b@old.example.com", second)],
            "sourceConnection": { "auth": source["auth"], "settings": source["settings"] },
        })
    };
    let (status, body) = put("scope", &scope("b@new.example.com")).await;
    assert_eq!(
        (status, &body["code"]),
        (400, &json!("VALIDATION_FAILED")),
        "{body}"
    );
    assert_eq!(body["fields"]["pairs"], json!([NOT_THE_ACCOUNT]));
    // Two old mailboxes into the one account are fine.
    let (status, body) = put("scope", &scope("A@New.example.com")).await;
    assert_eq!((status, &body["mailboxCount"]), (200, &json!(2)), "{body}");

    // The pairs keep the old account, and no new password helps against that.
    let side = app.imap_side("c@new.example.com");
    let (status, body) = put("connection/to", &side).await;
    assert_eq!(status, 200, "{body}");
    for start in ["preflight", "reconcile"] {
        let url = format!("{}/api/v1/migrations/{job}/{start}", app.url);
        let refused = client.post(url).send().await.unwrap();
        assert_eq!(refused.status().as_u16(), 409, "{start}");
        let body = refused.json::<Value>().await.unwrap();
        // The page leads to the list with this code.
        assert_eq!(body["code"], "NO_MAILBOXES", "{start}");
        let text = body["message"].as_str().unwrap();
        assert!(text.contains("Save the list again"), "{start}: {text}");
    }
}

#[test]
fn imap_destination_takes_one_account_from_a_profile() {
    let side = |side, address| Connection {
        side,
        auth: AuthMethod::ImapBasic,
        spec: ConnectionSpec::Imap {
            host: "imap.example.com".into(),
            port: 993,
            tls: ImapTls::Implicit,
            account: Some(account(address)),
        },
        account: account(address),
    };
    let scope = |second: &str| {
        let pairs = json!([
            { "sourceMailbox": OLD, "destMailbox": NEW },
            { "sourceMailbox": "b@old.example.com", "destMailbox": second },
        ]);
        let profile = json!({ "scope": { "pairs": pairs } }).to_string();
        let profile = Profile::parse(&profile).unwrap();
        profile.scope(&side(Side::From, OLD), &side(Side::To, NEW))
    };
    let refused = scope("b@new.example.com").unwrap_err();
    assert_eq!(refused.exit as u8, 7);
    assert!(refused.text.contains(NOT_THE_ACCOUNT), "{}", refused.text);
    assert_eq!(scope("A@New.example.com").unwrap().pairs.len(), 2);
}

// ---------- many short histories, against the truth ----------

/// The same numbers for the same seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mixed = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        usize::try_from((mixed ^ (mixed >> 27)) >> 33).unwrap() % sides
    }

    fn one_in(&mut self, sides: usize) -> bool {
        self.roll(sides) == 0
    }

    fn pick<T: Copy>(&mut self, all: &[T]) -> Option<T> {
        (!all.is_empty()).then(|| all[self.roll(all.len())])
    }
}

/// The folders of the old mailbox. They become three: `Sent` and `Sent Items` are one.
const FOLDERS: [&str; 4] = ["INBOX", "Sent", "Sent Items", "Work"];
const TIMES: [&str; 2] = [DATE, LATER];

fn place(folder: &str) -> &str {
    if folder == "Sent Items" {
        "Sent"
    } else {
        folder
    }
}

#[derive(Clone, Debug)]
struct Mail {
    folder: &'static str,
    uid: u32,
    /// None: it has no Message-ID.
    id: Option<String>,
    date: &'static str,
}

impl Mail {
    /// Others can have the same Message-ID.
    fn is_twin(&self) -> bool {
        self.id.as_ref().is_some_and(|id| id.contains("twin"))
    }
}

/// What a person knows about both mailboxes.
#[derive(Default)]
struct Truth {
    live: BTreeMap<usize, Mail>,
    /// Every message that ever was in the old mailbox.
    all: BTreeMap<usize, Mail>,
    /// The person moved a copy of it, or it moved from one to the other of the two old folders that become one.
    can_be_twice: BTreeSet<usize>,
    /// Nobody can know any more which copy belongs to which of two equal messages.
    is_unsure: bool,
    /// The person deleted a copy of a twin, and it is not repaired yet.
    twin_is_gone: bool,
}

impl Truth {
    fn arrives(&mut self, world: &World, dice: &mut Dice) -> usize {
        let n = self.all.len();
        let id = match dice.roll(8) {
            0 => None,
            1 | 2 => Some(format!("<n{n}@x.example>")),
            roll => Some(format!("<twin{}@x.example>", roll % 2)),
        };
        let folder = FOLDERS[dice.roll(4)];
        let date = TIMES[usize::from(dice.one_in(3))];
        let mail = Mail {
            uid: 0,
            folder,
            id,
            date,
        };
        self.lies(world, n, mail);
        n
    }

    /// Each has another size: two with one Message-ID, one second and one size count as one text.
    fn mime(&self, n: usize) -> Vec<u8> {
        let id = self.all[&n].id.as_deref();
        message(id, &format!("s{n}."), &"x".repeat(n), &[])
    }

    fn lies(&mut self, world: &World, n: usize, mut mail: Mail) {
        self.all.insert(n, mail.clone());
        let mime = self.mime(n);
        world.old.append(OLD, mail.folder, "", mail.date, &mime);
        mail.uid = world.old.messages(OLD, mail.folder).last().unwrap().uid;
        self.live.insert(n, mail);
    }

    /// One thing that the person does in the old or the new mailbox between two runs.
    fn act(&mut self, world: &World, dice: &mut Dice) {
        let copies = world.copies();
        let has_own_id = |n: &usize| !self.all[n].is_twin() && self.all[n].id.is_some();
        match dice.roll(8) {
            0 | 1 => {
                self.arrives(world, dice);
            }
            // Deletes or moves a message in the old mailbox.
            what @ (2 | 3) => {
                let own: Vec<_> = self.live.keys().copied().filter(has_own_id).collect();
                let Some(n) = dice.pick(&own) else { return };
                let mut mail = self.live.remove(&n).unwrap();
                world.old.remove(OLD, mail.folder, mail.uid);
                if what == 3 {
                    mail.folder = FOLDERS[dice.roll(4)];
                    if place(mail.folder) == "Sent" {
                        self.can_be_twice.insert(n);
                    }
                    self.lies(world, n, mail);
                }
            }
            // Deletes a copy.
            4 | 5 => {
                let unsure = self.is_unsure;
                let known = |copy: &&(String, usize, u32)| !unsure || !self.all[&copy.1].is_twin();
                let known: Vec<_> = copies.iter().filter(known).collect();
                let Some((folder, n, uid)) = dice.pick(&known) else {
                    return;
                };
                world.new.remove(NEW, folder, *uid);
                self.twin_is_gone |= self.all[n].is_twin();
            }
            // Moves a copy.
            6 => {
                let own: Vec<_> = copies.iter().filter(|copy| has_own_id(&copy.1)).collect();
                let Some((folder, n, uid)) = dice.pick(&own) else {
                    return;
                };
                world.new.remove(NEW, folder, *uid);
                world.new.add_folder(NEW, "Kept", "");
                let to = ["Kept", "INBOX"][dice.roll(2)];
                let (mime, date) = (self.mime(*n), self.all[n].date);
                world.new.append(NEW, to, "", date, &mime);
                self.can_be_twice.insert(*n);
            }
            _ => self.numbers_anew(world, dice),
        }
    }

    /// The server gives a folder new numbers.
    fn numbers_anew(&mut self, world: &World, dice: &mut Dice) {
        let folders = world.new.folders(NEW);
        let folder = &folders[dice.roll(folders.len())];
        if self.twin_is_gone {
            return;
        }
        let new = u32::try_from(1_000 + dice.roll(1_000_000)).unwrap();
        world.new.set_uidvalidity(NEW, folder, new);
        self.is_unsure = true;
        if dice.one_in(2) {
            for (_, n, uid) in world.copies().iter().filter(|copy| copy.0 == *folder) {
                world.new.remove(NEW, folder, *uid);
                let (mime, date) = (self.mime(*n), self.all[n].date);
                world.new.append(NEW, folder, "", date, &mime);
            }
        }
    }
}

/// Status, code and source of a row.
type Told = (String, Option<String>, String, String);

impl World {
    /// Folder, number and UID of each message of the new mailbox.
    fn copies(&self) -> Vec<(String, usize, u32)> {
        let mut all = Vec::new();
        for folder in self.new.folders(NEW) {
            for copy in self.new.messages(NEW, &folder) {
                let subject = subject(&copy.mime);
                let n = subject[1..].strip_suffix('.').unwrap().parse().unwrap();
                all.push((folder.clone(), n, copy.uid));
            }
        }
        all
    }

    async fn told(&self, job: Uuid) -> (Vec<Told>, BTreeMap<String, usize>) {
        let rows = "select l.status, l.error_code, f.native, l.source_ref from ledger l
            join folders f on f.id = l.folder_id join mailboxes m on m.id = l.mailbox_id where m.job_id = $1";
        let rows = sqlx::query_as(rows).bind(job).fetch_all(&self.db.pool);
        let missing = "select f.native, coalesce(f.dest_missing, 0) from folders f
            join mailboxes m on m.id = f.mailbox_id where m.job_id = $1";
        let missing = sqlx::query_as(missing).bind(job).fetch_all(&self.db.pool);
        let missing: Vec<(String, i32)> = missing.await.unwrap();
        let missing = missing.into_iter();
        let missing = missing.map(|(at, n)| (at, usize::try_from(n).unwrap()));
        (rows.await.unwrap(), missing.collect())
    }

    /// Runs the job to its end. After `stop_at` commands of the new server the engine ends, or the person cancels
    /// the job, and it goes on.
    async fn end_with(&self, job: Uuid, stop_at: Option<(usize, bool)>) -> JobStatus {
        if let Some((commands, cancels)) = stop_at {
            let until = self.new.commands().len() + commands;
            let (stop, run) = self.start();
            let wait = async {
                while self.new.commands().len() < until
                    && self.status(job).await == JobStatus::Running
                {
                    tokio::task::yield_now().await;
                }
            };
            timeout(Duration::from_secs(40), wait).await.unwrap();
            if cancels {
                self.db.store.cancel(self.db.me, job).await.ok();
                while self.status(job).await == JobStatus::Running {
                    sleep(ms(5)).await;
                }
            }
            stop.cancel();
            run.await.unwrap();
        }
        self.end(job).await
    }

    /// A message without a copy is never called copied, and no message is there twice.
    async fn is_true(&self, truth: &Truth, job: Uuid, status: JobStatus, what: &str) -> usize {
        let copies = self.copies();
        let (rows, missing) = self.told(job).await;
        let has = |n: usize, mail: &Mail| {
            let is_its = |copy: &&(String, usize, u32)| copy.1 == n && copy.0 == place(mail.folder);
            copies.iter().filter(is_its).count()
        };
        let mut without = BTreeMap::<_, Vec<_>>::new();
        for (n, mail) in &truth.live {
            let count = has(*n, mail);
            if count == 0 {
                without.entry(place(mail.folder)).or_default().push(*n);
            }
            let can_be_twice = mail.id.is_none() || truth.can_be_twice.contains(n);
            assert!(
                count < 2 || can_be_twice,
                "{what}: {n} is there {count} times\n{copies:?}\n{:?}\n{rows:?}",
                truth.live
            );
        }
        for (at, gone) in &without {
            let told = rows
                .iter()
                .filter(|row| place(&row.2) == *at && row.0 != "Migrated");
            let missing = missing.iter().filter(|(folder, _)| place(folder) == *at);
            let told = told.count() + missing.map(|(_, n)| n).sum::<usize>();
            assert!(
                status == JobStatus::Cancelled
                    || status != JobStatus::Completed && gone.len() <= told,
                "{what}: {status:?}, {gone:?} are not in {at}, and {told} are told\n{copies:?}\n{:?}\n{rows:?}",
                truth.live
            );
        }
        without.values().map(Vec::len).sum()
    }
}

/// What the new server does with the messages that it gets. At most three answers are lost, because the fifth try of a
/// message is that of another run.
fn trouble(world: &World, dice: &mut Dice) {
    let mut lost = 0;
    for _ in 0..dice.roll(8) {
        match dice.roll(6) {
            0 | 1 if lost < 3 => {
                lost += 1;
                world.new.fault("APPEND", 1, Fault::ApplyThenDrop);
            }
            2 if lost < 3 => {
                lost += 1;
                world.new.fault("APPEND", 1, Fault::DropConnection);
            }
            3 => world.new.answer("APPEND", 1, TOO_BIG),
            4 => world.new.answer("APPEND", 1, "NO not now"),
            _ => world.new.fault("APPEND", 1, Fault::Delay(ms(0))),
        }
    }
    if dice.one_in(4) {
        let command = ["UID SEARCH", "UID FETCH", "EXAMINE", "STATUS"][dice.roll(4)];
        world.new.fault(command, 1, Fault::DropConnection);
    }
}

async fn history(seed: u64) -> [usize; 3] {
    let mut dice = Dice(seed);
    let world = world(dice.one_in(2)).await;
    if dice.one_in(2) {
        world.new.find_no_headers();
    }
    for folder in &FOLDERS[1..] {
        world.old.add_folder(OLD, folder, "");
    }
    let mut truth = Truth::default();
    for _ in 0..3 + dice.roll(6) {
        let n = truth.arrives(&world, &mut dice);
        // Another tool copied it before.
        if dice.one_in(6) {
            let (mime, mail) = (truth.mime(n), &truth.live[&n]);
            world.new.add_folder(NEW, place(mail.folder), "");
            let to = place(mail.folder);
            world.new.append(NEW, to, "", mail.date, &mime);
            truth.is_unsure = true;
        }
    }
    let mut job = world.job().await;
    let mut told = 0;
    let rounds = 2 + dice.roll(3);
    for round in 0..rounds {
        let mut kind = "first run";
        if round > 0 {
            for _ in 0..dice.roll(4) {
                truth.act(&world, &mut dice);
            }
            match dice.roll(5) {
                0 if !truth.twin_is_gone => {
                    kind = "second job";
                    truth.is_unsure = true;
                    job = world.job().await;
                }
                1 | 2 => {
                    kind = "rerun";
                    world.db.store.rerun(world.db.me, job).await.unwrap();
                }
                _ => {
                    kind = "reconcile";
                    world.db.store.reconcile(world.db.me, job).await.unwrap();
                }
            }
        }
        trouble(&world, &mut dice);
        let stop_at = dice.one_in(3).then(|| (1 + dice.roll(40), dice.one_in(2)));
        let before: BTreeSet<_> = world.copies().into_iter().collect();
        let mut status = world.end_with(job, stop_at).await;
        world.new.heal();
        let what = format!("seed {seed}, round {round}, {kind}, stop {stop_at:?}");
        let after: BTreeSet<_> = world.copies().into_iter().collect();
        assert!(before.is_subset(&after), "{what}: a message is gone");
        told += world.is_true(&truth, job, status, &what).await;
        if round + 1 == rounds {
            // Nothing goes wrong any more.
            for _ in 0..2 {
                status = world.reconcile(job).await;
            }
            let without = world.is_true(&truth, job, status, &what).await;
            let (rows, _) = world.told(job).await;
            let is_unclear = |row: &&Told| row.1.as_deref() == Some("engine:same-message-id");
            let unclear = rows.iter().filter(is_unclear).count();
            assert!(
                without <= unclear && (unclear > 0 || status == JobStatus::Completed),
                "{what}: {status:?}, {without} without a copy, {unclear} unclear\n{:?}\n{:?}\n{rows:?}",
                world.copies(),
                truth.live
            );
            return [rounds, told, unclear];
        }
        if status == JobStatus::Completed {
            truth.twin_is_gone = false;
        }
    }
    unreachable!()
}

/// `HISTORIES=0..5000` for more of them.
#[tokio::test]
async fn mail_new_9_many_histories_lose_nothing_in_silence() {
    let seeds = std::env::var("HISTORIES").unwrap_or("0..24".into());
    let (from, to) = seeds.split_once("..").unwrap();
    let mut sum = [0; 3];
    for seed in from.parse().unwrap()..to.parse().unwrap() {
        let one = history(seed).await;
        sum = [0, 1, 2].map(|at| sum[at] + one[at]);
    }
    println!("runs, messages that were told to be missing, unclear at the end: {sum:?}");
}
