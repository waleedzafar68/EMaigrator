//! Whole jobs into Gmail, which has no place for the key of a message and changes none: every message arrives once,
//! whatever happens on the way, and the person is told what changed.
#![allow(clippy::unwrap_used)]

#[path = "../../engine/tests/common/mod.rs"]
mod engine;

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use emaigrator_connectors::{
    ConnectionSpec, ConnectorFactory, Connectors, Endpoint, ImapTls, Waits,
};
use emaigrator_core::{
    AuthMethod, EngineSettings, ErrorCode, GraphSettings, ImapSettings, JobStatus, LimitSettings,
    MailDestination, MailError, MailSource, Probe, ProviderId, RemediationAction,
    RetentionSettings, Side,
};
use emaigrator_engine::{Engine, NewConnection, Resolution, Scope};
use emaigrator_testkit::{FakeGmail, FakeImap, Fault, GmailMessage, message};
use engine::{Db, FAST, account, db, scope};
use tokio::{
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const OLD: &str = "a@old.example.com";
const NEW: &str = "a@new.example.com";
/// The time in the `Date` header of `message`, and the same for Gmail.
const DATE: &str = "01-Jan-2024 00:00:00 +0000";
const DATE_MS: i64 = 1_704_067_200_000;
const MID: &str = "<m1@example.com>";
const IMPORT: &str = "POST /messages/import";

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A fake Gmail has one mailbox, so each side has connectors of its own.
struct Both {
    from: Arc<Connectors>,
    to: Arc<Connectors>,
}

#[async_trait]
impl ConnectorFactory for Both {
    async fn source(&self, at: &Endpoint) -> Result<Box<dyn MailSource>, MailError> {
        self.from.source(at).await
    }

    async fn destination(&self, at: &Endpoint) -> Result<Box<dyn MailDestination>, MailError> {
        self.to.destination(at).await
    }

    async fn probe(&self, side: Side, at: &Endpoint) -> Result<Probe, MailError> {
        match side {
            Side::From => self.from.probe(side, at).await,
            Side::To => self.to.probe(side, at).await,
        }
    }
}

struct World {
    db: Db,
    imap: FakeImap,
    /// The old mailbox of a job from Gmail.
    old: FakeGmail,
    new: FakeGmail,
    engine: Arc<Engine>,
}

async fn world() -> World {
    let (db, imap, old, new) = (
        db().await,
        FakeImap::start('/').await,
        FakeGmail::start(OLD).await,
        FakeGmail::start(NEW).await,
    );
    imap.add_user(OLD, "old-pw");
    let connectors = |google: &FakeGmail| {
        let settings = ImapSettings {
            allowed_private_hosts: vec!["localhost".into()],
            allowed_ports: vec![imap.port()],
            extra_ca_file: Some(imap.ca_file()),
        };
        // No test waits for a budget.
        let limits = LimitSettings {
            gmail_imports_per_second: 1_000_000,
            ..LimitSettings::default()
        };
        let waits = Waits {
            again: [ms(5), ms(10), ms(20)],
            last: [ms(5), ms(10)],
            away: ms(100),
        };
        let graph = GraphSettings::default();
        Connectors::with_waits(settings, graph, limits, google.urls(), waits).unwrap()
    };
    let both = Both {
        from: connectors(&old),
        to: connectors(&new),
    };
    let engine = Engine::with_timing(
        db.store.clone(),
        Arc::new(both),
        None,
        EngineSettings::default(),
        RetentionSettings::default(),
        "http://localhost:8080".into(),
        FAST,
    );
    World {
        db,
        imap,
        old,
        new,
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
        self.put_mime(folder, DATE, &mail(id, name));
    }

    /// Seen, so that the copy has no label `UNREAD`.
    fn put_mime(&self, folder: &str, date: &str, mime: &[u8]) {
        if !self.imap.folders(OLD).iter().any(|known| known == folder) {
            self.imap.add_folder(OLD, folder, "");
        }
        self.imap.append(OLD, folder, "\\Seen", date, mime);
    }

    /// `one` and `two` with one Message-ID in the Inbox.
    fn put_twins(&self) {
        self.put("INBOX", MID, "one");
        self.put("INBOX", MID, "two");
    }

    /// The subject and the labels of each message in the new mailbox, sorted. Labels of the user by their name.
    fn there(&self) -> Vec<(String, Vec<String>)> {
        let names: BTreeMap<_, _> = self.new.labels().into_iter().collect();
        let labels = |message: &GmailMessage| {
            let of = message.labels.iter();
            let mut of: Vec<_> = of.map(|id| names.get(id).unwrap_or(id).clone()).collect();
            of.sort();
            of
        };
        let all = self.new.messages();
        let all = all
            .iter()
            .map(|message| (subject(&message.raw), labels(message)));
        let mut all: Vec<_> = all.collect();
        all.sort();
        all
    }

    fn subjects(&self) -> Vec<String> {
        self.there().into_iter().map(|(name, _)| name).collect()
    }

    fn id_of(&self, name: &str) -> String {
        let all = self.new.messages();
        let one = all.iter().find(|message| subject(&message.raw) == name);
        one.unwrap().id.clone()
    }

    /// The requests to import a message, also those that failed.
    fn imports(&self) -> usize {
        let all = self.new.requests();
        all.iter().filter(|line| line.contains("/import")).count()
    }

    fn connection(&self, side: Side, provider: ProviderId) -> NewConnection {
        let (google, secret) = match side {
            Side::From => (&self.old, "old-pw"),
            Side::To => (&self.new, ""),
        };
        if provider == ProviderId::Gmail {
            return NewConnection {
                side,
                auth: AuthMethod::GmailServiceAccountDwd,
                spec: ConnectionSpec::Gmail { account: None },
                secret: Some(google.key_file().to_string().into()),
            };
        }
        NewConnection {
            side,
            auth: AuthMethod::ImapBasic,
            spec: ConnectionSpec::Imap {
                host: "localhost".into(),
                port: self.imap.port(),
                tls: ImapTls::Implicit,
                account: Some(account(OLD)),
            },
            secret: Some(secret.into()),
        }
    }

    async fn job(&self) -> Uuid {
        self.job_from(ProviderId::Imap).await
    }

    /// A job for the one mailbox, tested, scanned and approved. The store takes the destination, `PATCH /endpoints` does not
    /// offer it yet.
    async fn job_from(&self, from: ProviderId) -> Uuid {
        let (store, me) = (&self.db.store, self.db.me);
        let job = store.create_job(self.db.tenant, None).await.unwrap().id;
        let to = ProviderId::Gmail;
        store.set_providers(me, job, from, to).await.unwrap();
        let source = self.connection(Side::From, from);
        let wanted = Scope {
            typed_for: Some((source.spec.clone(), source.auth)),
            ..scope(&[(OLD, NEW)])
        };
        for connection in [source, self.connection(Side::To, to)] {
            store.set_connection(me, job, connection).await.unwrap();
        }
        store.set_scope(me, job, wanted).await.unwrap();
        for side in [Side::From, Side::To] {
            let tested = self.engine.test_connection(me, job, side).await;
            tested.unwrap().unwrap();
        }
        store.start_preflight(me, job).await.unwrap();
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

    /// The answer to "is every message there?", the notes and the failures.
    async fn results(&self, job: Uuid) -> (Option<bool>, Vec<(String, i64)>, Vec<(String, i64)>) {
        let (_, _, results) = self.db.store.results(self.db.me, job).await.unwrap();
        let plain = |all: Vec<(ErrorCode, i64)>| {
            let all = all.into_iter();
            all.map(|(code, count)| (code.as_str().to_owned(), count))
                .collect()
        };
        (
            results.matched,
            plain(results.notes),
            plain(results.failures),
        )
    }
}

fn migrated(count: usize) -> Vec<(String, Option<String>)> {
    vec![("Migrated".into(), None); count]
}

fn said(code: &str, count: i64) -> Vec<(String, i64)> {
    vec![(code.to_owned(), count)]
}

fn labelled(all: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    let labels = |labels: &[&str]| labels.iter().map(|label| (*label).to_owned()).collect();
    let all = all.iter();
    all.map(|(name, of)| ((*name).to_owned(), labels(of)))
        .collect()
}

/// Gmail shows the time of the `Date` header, up to a day away from the time that the old mailbox has. The last message
/// has no Message-ID either, so nothing is saved before its import.
#[tokio::test]
async fn mail_new_16_messages_that_change_their_date_are_counted() {
    let world = world().await;
    let own = "Date: Mon, 1 Jan 2024 00:00:00 +0000\r\n";
    let headers = [
        "Date: Fri, 01 May 2026 08:30:00 +0000\r\n",
        "Date: Wed, 29 Apr 2026 08:00:00 +0000\r\n",
        "",
    ];
    for (n, header) in headers.iter().enumerate() {
        let mime = mail(&format!("<d{n}@example.com>"), &format!("d{n}"));
        let mut mime = String::from_utf8(mime).unwrap().replacen(own, header, 1);
        if header.is_empty() {
            mime = mime.replacen(&format!("Message-ID: <d{n}@example.com>\r\n"), "", 1);
            assert!(!mime.contains("Message-ID"));
        }
        world.put_mime("INBOX", "01-May-2026 09:30:00 +0000", mime.as_bytes());
    }
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    let states = world.rows().await.into_iter().map(|row| row.0);
    assert_eq!(states.collect::<Vec<_>>(), ["Migrated"; 3]);
    let expected = (Some(true), said("gmail:date-from-header", 2), vec![]);
    assert_eq!(world.results(job).await, expected);

    // They stay when nothing is copied any more.
    assert_eq!(world.reconcile(job).await, JobStatus::Completed);
    assert_eq!(world.results(job).await, expected);
    assert_eq!(world.imports(), 3);
}

#[tokio::test]
async fn gmail_a_refused_first_copy_is_written_in_the_next_run() {
    let world = world().await;
    world.put_twins();
    let job = world.job().await;
    world.new.refuse(IMPORT, 400, "invalidArgument");
    assert_eq!(world.end(job).await, JobStatus::Partial);
    assert_eq!(world.subjects(), ["two"]);

    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    assert_eq!(world.subjects(), ["one", "two"]);
    assert_eq!(world.ids().await, (2, 2));
    assert_eq!(world.rows().await, migrated(2));
}

#[tokio::test]
async fn gmail_a_lost_answer_after_a_refused_twin_writes_once() {
    for is_late in [false, true] {
        let world = world().await;
        world.put_twins();
        let job = world.job().await;
        if is_late {
            world.new.delay_search();
        }
        world.new.refuse(IMPORT, 400, "invalidArgument");
        world.new.fault(IMPORT, 1, Fault::ApplyThenDrop);
        assert_eq!(world.end(job).await, JobStatus::Partial);
        assert_eq!(world.subjects(), ["two"]);

        assert_eq!(world.rerun(job).await, JobStatus::Completed);
        assert_eq!(world.subjects(), ["one", "two"]);
        assert_eq!(world.ids().await, (2, 2));
    }
}

#[tokio::test]
async fn gmail_a_copy_with_a_second_label_answers_for_one_message() {
    let world = world().await;
    world.put("Work", MID, "one");
    world.put("alpha", MID, "two");
    let job = world.job().await;
    world.new.fault(IMPORT, 1, Fault::Delay(ms(0)));
    world.new.refuse(IMPORT, 400, "invalidArgument");
    assert_eq!(world.end(job).await, JobStatus::Partial);
    let [copy] = &world.new.messages()[..] else {
        panic!("{:?}", world.there());
    };

    let both = world.new.labels();
    let both: Vec<_> = both.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(both.len(), 2);
    world.new.set_labels(&copy.id, &both);
    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    assert_eq!(world.subjects(), ["one", "two"]);
    assert_eq!(world.ids().await, (2, 2));
}

#[tokio::test]
async fn gmail_a_message_the_user_moved_is_not_copied_again() {
    let world = world().await;
    world.new.add_label("Label_1", "Projects");
    world.put("INBOX", "<m1@example.com>", "one");
    world.put("INBOX", "<m2@example.com>", "two");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);

    world.new.set_labels(&world.id_of("one"), &["Label_1"]);
    assert_eq!(world.reconcile(job).await, JobStatus::Completed);
    assert_eq!(world.imports(), 2);
    let expected = labelled(&[("one", &["Projects"]), ("two", &["INBOX"])]);
    assert_eq!(world.there(), expected);
    // Archived, and with a second label.
    world.new.set_labels(&world.id_of("one"), &[]);
    let two = ["INBOX", "Label_1"];
    world.new.set_labels(&world.id_of("two"), &two);
    assert_eq!(world.reconcile(job).await, JobStatus::Completed);
    assert_eq!(world.imports(), 2);
    assert_eq!(world.results(job).await.0, Some(true));
}

/// The copy of the other message with this Message-ID came after our first try and lies in another folder now, as ours could.
#[tokio::test]
async fn gmail_a_moved_copy_does_not_answer_for_the_refused_twin() {
    for (is_repair, others) in [(false, false), (false, true), (true, false), (true, true)] {
        let world = world().await;
        world.put_twins();
        if others {
            world.put("INBOX", "<m3@example.com>", "zzz");
        }
        let job = world.job().await;
        world.new.refuse(IMPORT, 400, "invalidArgument");
        assert_eq!(world.end(job).await, JobStatus::Partial);
        world.new.set_labels(&world.id_of("two"), &["SPAM"]);
        let status = if is_repair {
            world.reconcile(job).await
        } else {
            world.rerun(job).await
        };
        let mut there = vec!["one", "two"];
        if others {
            there.push("zzz");
        }
        assert_eq!(world.subjects(), there, "{is_repair} {others}");
        assert_eq!(status, JobStatus::Completed);
        assert_eq!(world.rows().await, migrated(there.len()));
    }
}

/// The row of the first one says that it failed, but its copy is there. The second one must not take it for its own.
#[tokio::test]
async fn gmail_a_lost_answer_after_a_twin_that_failed_loses_none() {
    for is_late in [false, true] {
        let world = world().await;
        world.put_twins();
        let job = world.job().await;
        // The first one arrives, and no look for it gets an answer. The second one is lost on its way.
        world.new.fault("GET /messages", 1, Fault::Delay(ms(0)));
        world.new.fault(IMPORT, 1, Fault::ApplyThenDrop);
        world.new.fault("GET /messages", 3, Fault::DropConnection);
        world.new.fault(IMPORT, 1, Fault::DropConnection);
        if is_late {
            world.new.delay_search();
        }
        assert_eq!(world.end(job).await, JobStatus::Partial, "{is_late}");
        assert_eq!(world.subjects(), ["one", "two"], "{is_late}");
        assert_eq!(world.rerun(job).await, JobStatus::Completed, "{is_late}");
        assert_eq!(world.subjects(), ["one", "two"], "{is_late}");
        assert_eq!(world.ids().await, (2, 2), "{is_late}");
    }
}

/// Both failed in the first run and did not arrive. In the second one the answers for one of them are lost, so its row fails again
/// although its copy is there. That copy came after the first try of the other one too.
#[tokio::test]
async fn gmail_two_messages_that_failed_do_not_share_a_copy() {
    for (folder, other_fails, looks) in [("INBOX", 0, 2), ("Work", 4, 7)] {
        let world = world().await;
        world.put("INBOX", MID, "one");
        world.put(folder, MID, "two");
        let job = world.job().await;
        world.new.fault(IMPORT, 8, Fault::DropConnection);
        assert_eq!(world.end(job).await, JobStatus::Partial, "{folder}");
        world.new.fault(IMPORT, other_fails, Fault::DropConnection);
        world.new.fault(IMPORT, 1, Fault::ApplyThenDrop);
        world.new.fault("GET /messages", looks, Fault::Delay(ms(0)));
        world.new.fault("GET /messages", 3, Fault::DropConnection);
        assert_eq!(world.rerun(job).await, JobStatus::Partial, "{folder}");
        assert_eq!(world.subjects().len(), 1, "{folder}");
        world.rerun(job).await;
        let status = world.rerun(job).await;
        assert_eq!(world.subjects(), ["one", "two"], "{folder}");
        assert_eq!(status, JobStatus::Completed, "{folder}");
        assert_eq!(world.ids().await, (2, 2), "{folder}");
    }
}

/// Google answers the import of the second one with the id of the first one, whose copy an earlier run wrote. Only one of the two is there.
#[tokio::test]
async fn an_import_that_google_merges_with_a_copy_of_an_earlier_run_is_told() {
    let world = world().await;
    world.new.merge_imports();
    world.put("INBOX", MID, "one");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    world.put("Sent", MID, "two");
    assert_eq!(world.rerun(job).await, JobStatus::Partial);
    assert_eq!(world.subjects(), ["one"]);
    let unclear = said("engine:same-message-id", 1);
    assert_eq!(world.results(job).await.2, unclear);
}

/// The first one is refused in both runs. The second one never arrives in the first run, and loses its answer in the next one. Nothing of
/// the first one can be there, so the copy is that of the second one. When an answer for the first one was lost before, nobody can say
/// that, and the second one is told until a run looks into its folder again.
#[tokio::test]
async fn gmail_a_refused_message_holds_no_copy_back() {
    for was_lost in [false, true] {
        let world = world().await;
        world.put("INBOX", MID, "one");
        world.put("Work", MID, "three");
        let job = world.job().await;
        if was_lost {
            world.new.fault(IMPORT, 1, Fault::DropConnection);
        }
        world.new.refuse(IMPORT, 400, "invalidArgument");
        world.new.fault(IMPORT, 4, Fault::DropConnection);
        assert_eq!(world.end(job).await, JobStatus::Partial);
        assert_eq!(world.subjects(), [""; 0], "{was_lost}");

        world.new.refuse(IMPORT, 400, "invalidArgument");
        world.new.fault(IMPORT, 1, Fault::ApplyThenDrop);
        assert_eq!(world.rerun(job).await, JobStatus::Partial);
        assert_eq!(world.subjects(), ["three"], "{was_lost}");
        let (status, code) = world.rows().await.remove(1);
        let of_three = if was_lost {
            ("Failed", Some("engine:same-message-id"))
        } else {
            ("Migrated", None)
        };
        assert_eq!((&*status, code.as_deref()), of_three, "{was_lost}");

        assert_eq!(world.rerun(job).await, JobStatus::Completed, "{was_lost}");
        assert_eq!(world.subjects(), ["one", "three"], "{was_lost}");
        assert_eq!(world.ids().await, (2, 2), "{was_lost}");
    }
}

/// It came after our first try, but nothing of ours is there after a refusal.
#[tokio::test]
async fn mail_of_somebody_else_does_not_answer_for_a_refused_message() {
    for is_repair in [false, true] {
        let world = world().await;
        world.new.add_label("Label_1", "List");
        world.put("INBOX", MID, "ours");
        let job = world.job().await;
        world.new.refuse(IMPORT, 400, "invalidArgument");
        assert_eq!(world.end(job).await, JobStatus::Partial);
        world
            .new
            .add_message(&["Label_1"], DATE_MS, &mail(MID, "theirs"));
        let status = if is_repair {
            world.reconcile(job).await
        } else {
            world.rerun(job).await
        };
        assert_eq!(world.subjects(), ["ours", "theirs"], "{is_repair}");
        assert_eq!(status, JobStatus::Completed);
    }
}

/// It stands in the lists of both labels, and each of the two rows could take it.
#[tokio::test]
async fn a_copy_with_both_labels_of_a_folder_answers_for_one_message() {
    let world = world().await;
    world.new.add_label("Label_1", "Sent Mail (imported)");
    let labels = ["SENT", "Label_1"];
    world.new.add_message(&labels, DATE_MS, &mail(MID, "one"));
    world.put("Sent", MID, "one");
    world.put("Sent", MID, "two");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    assert_eq!(world.subjects(), ["one", "two"]);
    assert_eq!(world.ids().await, (2, 2));
}

/// The list of a folder can show a new message late. That is no missing message.
#[tokio::test]
async fn a_folder_that_shows_its_new_mail_late_gets_it_once() {
    let world = world().await;
    world.new.delay_lists();
    world.put("INBOX", MID, "one");
    world.put("Work", "<m2@example.com>", "two");
    world.put("Archive", "<m3@example.com>", "three");
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    assert_eq!(world.reconcile(job).await, JobStatus::Completed);
    assert_eq!(world.results(job).await, (Some(true), vec![], vec![]));
    assert_eq!(world.imports(), 3);
}

#[tokio::test]
async fn gmail_second_job_copies_nothing_twice() {
    let world = world().await;
    for n in 0..5 {
        world.put("INBOX", &format!("<i{n}@example.com>"), &format!("i{n}"));
    }
    for n in 0..3 {
        world.put("Projects", &format!("<p{n}@example.com>"), &format!("p{n}"));
    }
    let first = world.job().await;
    assert_eq!(world.end(first).await, JobStatus::Completed);
    assert_eq!(world.imports(), 8);

    let second = world.job().await;
    assert_eq!(world.end(second).await, JobStatus::Completed);
    assert_eq!(world.imports(), 8, "the second job wrote");
    assert_eq!(world.rows().await, migrated(16));
    let there = ["i0", "i1", "i2", "i3", "i4", "p0", "p1", "p2"];
    assert_eq!(world.subjects(), there);
}

/// The first job copied only one of two messages with one Message-ID, and Gmail has no time that could tell them apart. So a second
/// job writes nothing and names both. The first job still knows which one is missing.
#[tokio::test]
async fn a_second_job_loses_no_twin_that_the_first_one_could_not_copy() {
    let world = world().await;
    world.put("INBOX", MID, "one");
    // Of another size: two of one size and one second count as one text.
    world.put("INBOX", MID, "three");
    let first = world.job().await;
    world.new.refuse(IMPORT, 400, "invalidArgument");
    assert_eq!(world.end(first).await, JobStatus::Partial);

    let second = world.job().await;
    let status = world.end(second).await;
    assert_eq!(world.subjects(), ["three"], "{:?}", world.rows().await);
    assert_eq!(status, JobStatus::Partial);
    let unclear = said("engine:same-message-id", 2);
    assert_eq!(world.results(second).await.2, unclear);
    assert_eq!(world.rerun(first).await, JobStatus::Completed);
    assert_eq!(world.subjects(), ["one", "three"]);
}

/// Google lets no program set the label of sent mail, as it may turn out.
#[tokio::test]
async fn a_refused_label_of_google_is_a_note_and_the_mail_is_whole() {
    let world = world().await;
    world.new.refuse_label("SENT");
    for n in 0..3 {
        world.put("Sent", &format!("<s{n}@example.com>"), &format!("s{n}"));
    }
    world.put("INBOX", MID, "one");
    let first = world.job().await;
    assert_eq!(world.end(first).await, JobStatus::Completed);
    let sent: &[&str] = &["Sent Mail (imported)"];
    let expected = labelled(&[
        ("one", &["INBOX"]),
        ("s0", sent),
        ("s1", sent),
        ("s2", sent),
    ]);
    assert_eq!(world.there(), expected);
    let notes = said("gmail:label-replaced", 3);
    assert_eq!(world.results(first).await, (Some(true), notes, vec![]));

    let tries = world.imports();
    assert_eq!(world.reconcile(first).await, JobStatus::Completed);
    let second = world.job().await;
    assert_eq!(world.end(second).await, JobStatus::Completed);
    assert_eq!(world.results(second).await.0, Some(true));
    assert_eq!(world.imports(), tries, "it wrote again");
    assert_eq!(world.there(), expected);
}

/// The person archives one copy during the run. The check looks for it in every folder, and needs only the ids of what is there.
#[tokio::test]
async fn a_moved_copy_does_not_make_the_check_read_the_mailbox() {
    let world = world().await;
    world.new.add_label("Label_1", "Private");
    for n in 0..20 {
        let private = mail(&format!("<p{n}@example.com>"), "private");
        world.new.add_message(&["Label_1"], DATE_MS, &private);
    }
    for n in 0..3 {
        world.put("INBOX", &format!("<m{n}@example.com>"), &format!("m{n}"));
    }
    let job = world.job().await;
    world.new.before(IMPORT, 2, |google| {
        let all = google.messages();
        let copy = all.iter().find(|message| message.labels == ["INBOX"]);
        google.set_labels(&copy.unwrap().id, &[]);
    });
    assert_eq!(world.end(job).await, JobStatus::Completed);
    assert_eq!(world.results(job).await, (Some(true), vec![], vec![]));
    let requests = world.new.requests();
    let reads = requests.iter().filter(|line| line.contains("/messages/1"));
    assert_eq!(reads.count(), 0);
}

/// The person threw one copy away and called another one spam. Both stay where they are, and the program makes no new one.
#[tokio::test]
async fn a_copy_in_the_bin_is_not_copied_again() {
    let world = world().await;
    for n in 0..3 {
        world.put("INBOX", &format!("<m{n}@example.com>"), &format!("m{n}"));
    }
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    // Google leaves the other labels on it.
    let ids = ["m0", "m1"].map(|name| world.id_of(name));
    world.new.set_labels(&ids[0], &["TRASH", "INBOX"]);
    world.new.set_labels(&ids[1], &["SPAM"]);
    for _ in 0..2 {
        assert_eq!(world.reconcile(job).await, JobStatus::Completed);
        assert_eq!(world.results(job).await, (Some(true), vec![], vec![]));
        assert_eq!(world.imports(), 3);
    }

    // One that is gone for ever comes back.
    world.new.remove_message(&ids[0]);
    assert_eq!(world.reconcile(job).await, JobStatus::Completed);
    assert_eq!(world.imports(), 4);
    assert_eq!(world.subjects(), ["m0", "m1", "m2"]);
}

/// Another program copied them. Nobody can compare the files at Gmail, so the copy counts and the person is asked to look.
#[tokio::test]
async fn a_copy_whose_files_nobody_can_compare_gets_no_second_one() {
    let world = world().await;
    let file: &[(&str, usize)] = &[("a.pdf", 100)];
    for (name, files) in [("none", &[][..]), ("whole", file), ("lacks", file)] {
        let id = format!("<{name}@example.com>");
        let mime = message(Some(&id), name, "body", files);
        world.put_mime("INBOX", DATE, &mime);
        let copy = message(
            Some(&id),
            name,
            "body",
            if name == "lacks" { &[] } else { files },
        );
        world.new.add_message(&["INBOX"], DATE_MS, &copy);
    }
    let job = world.job().await;
    world.end(job).await;
    for _ in 0..2 {
        assert_eq!(world.reconcile(job).await, JobStatus::Partial);
        assert_eq!(world.imports(), 0);
        let differ = said("engine:attachments-differ", 2);
        assert_eq!(world.results(job).await, (Some(false), vec![], differ));
    }
}

/// One message with several labels is one message, in both mailboxes.
#[tokio::test]
async fn from_gmail_a_message_with_several_labels_has_one_copy_with_all_of_them() {
    let world = world().await;
    world.old.add_label("Label_7", "Work");
    world.old.add_label("Label_8", "alpha/beta");
    let put = |labels: &[&str], name: &str| {
        let mime = mail(&format!("<{name}@example.com>"), name);
        world.old.add_message(labels, DATE_MS, &mime)
    };
    let all = put(&["INBOX", "Label_7", "Label_8", "STARRED"], "all");
    put(&["Label_7", "UNREAD"], "archived");
    let bare = put(&[], "bare");
    put(&["SENT", "Label_8"], "sent");
    let from = ProviderId::Gmail;
    let first = world.job_from(from).await;
    assert_eq!(world.end(first).await, JobStatus::Completed);
    let expected = labelled(&[
        ("all", &["INBOX", "STARRED", "Work", "alpha/beta"]),
        ("archived", &["UNREAD", "Work"]),
        ("bare", &[]),
        ("sent", &["SENT", "alpha/beta"]),
    ]);
    assert_eq!(world.there(), expected);

    // The person renames a label, takes one away and sorts at the source, and does the same at the destination.
    world.old.rename_label("Label_7", "Work 2026");
    world.old.set_labels(&all, &["Label_8"]);
    world.old.set_labels(&bare, &["INBOX"]);
    let labels = world.new.labels();
    let id = |name: &str| labels.iter().find(|(_, known)| known == name).unwrap();
    world.new.remove_label(&id("Work").0);
    world.new.rename_label(&id("alpha/beta").0, "gamma");
    for _ in 0..2 {
        assert_eq!(world.rerun(first).await, JobStatus::Completed);
        assert_eq!(world.reconcile(first).await, JobStatus::Completed);
        assert_eq!(world.results(first).await.0, Some(true));
    }
    assert_eq!(world.imports(), 4);
    assert_eq!(world.subjects(), ["all", "archived", "bare", "sent"]);
}

/// A new job knows an archived message with labels again, because its copy has the label `Archive`.
#[tokio::test]
async fn from_gmail_a_second_job_knows_archived_mail_with_labels_again() {
    let world = world().await;
    world.old.add_label("Label_7", "Work");
    world.old.add_label("Label_8", "alpha");
    for (labels, name) in [
        (&["Label_7", "Label_8"][..], "both"),
        (&["Label_7"], "work"),
        (&[], "bare"),
        (&["INBOX", "Label_8"], "inbox"),
    ] {
        let mime = mail(&format!("<{name}@example.com>"), name);
        world.old.add_message(labels, DATE_MS, &mime);
    }
    let from = ProviderId::Gmail;
    let first = world.job_from(from).await;
    assert_eq!(world.end(first).await, JobStatus::Completed);
    let there = world.there();
    let second = world.job_from(from).await;
    assert_eq!(world.end(second).await, JobStatus::Completed);
    assert_eq!(world.imports(), 4);
    assert_eq!(world.there(), there);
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
/// The last one is more than a day away from the `Date` header.
const TIMES: [&str; 3] = [
    DATE,
    "01-Jan-2024 00:00:01 +0000",
    "05-Jan-2026 10:00:00 +0000",
];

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

/// Number, id and labels of a message in the new mailbox.
type Copied = (usize, String, Vec<String>);

/// What a person knows about both mailboxes.
#[derive(Default)]
struct Truth {
    /// Some messages have one Message-ID.
    has_twins: bool,
    live: BTreeMap<usize, Mail>,
    /// Every message that ever was in the old mailbox.
    all: BTreeMap<usize, Mail>,
    /// The folders at the destination that each one ever belonged to: a message that moves at an IMAP server is a new one.
    places: BTreeMap<usize, BTreeSet<&'static str>>,
    /// The person took the label of its folder from its copy.
    moved: BTreeSet<usize>,
    /// The person moved its copy before the job knew whose it was, or it went from one to the other of the two old folders that become one.
    can_be_twice: BTreeSet<usize>,
    /// The person deleted or moved a copy of a twin. Only the job that wrote it can tell which one is missing.
    twin_was_touched: bool,
    /// A new job had only the Message-IDs to tell the copies of twins apart.
    is_unsure: bool,
}

impl Truth {
    fn arrives(&mut self, world: &World, dice: &mut Dice) -> usize {
        let n = self.all.len();
        let id = match dice.roll(8) {
            0 => None,
            roll if roll < 3 || !self.has_twins => Some(format!("<n{n}@x.example>")),
            roll => Some(format!("<twin{}@x.example>", roll % 2)),
        };
        let folder = FOLDERS[dice.roll(4)];
        let date = TIMES[[0, 0, 1, 2][dice.roll(4)]];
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
        self.places.entry(n).or_default().insert(place(mail.folder));
        let mime = self.mime(n);
        world.imap.append(OLD, mail.folder, "", mail.date, &mime);
        mail.uid = world.imap.messages(OLD, mail.folder).last().unwrap().uid;
        self.live.insert(n, mail);
    }

    /// The copy is not in its folder any more. `is_held`: the job knows its id.
    fn moves(&mut self, n: usize, is_held: bool) {
        self.moved.insert(n);
        self.twin_was_touched |= self.all[&n].is_twin();
        if self.is_unsure && !is_held {
            self.can_be_twice.insert(n);
        }
    }

    /// One thing that the person does in the old or the new mailbox between two runs. `held`: the copies that the job knows.
    fn act(&mut self, world: &World, dice: &mut Dice, held: &BTreeSet<String>) {
        let has_own_id = |n: &usize| !self.all[n].is_twin() && self.all[n].id.is_some();
        let known =
            |copy: &Copied| has_own_id(&copy.0) || !self.is_unsure && held.contains(&copy.1);
        let copies = world.copies().into_iter().filter(known);
        let copies: Vec<_> = copies.collect();
        let copies: Vec<_> = copies.iter().collect();
        match dice.roll(8) {
            0 | 1 => {
                self.arrives(world, dice);
            }
            // Deletes or moves a message in the old mailbox.
            what @ (2 | 3) => {
                let own: Vec<_> = self.live.keys().copied().filter(has_own_id).collect();
                let Some(n) = dice.pick(&own) else { return };
                let mut mail = self.live.remove(&n).unwrap();
                world.imap.remove(OLD, mail.folder, mail.uid);
                if what == 3 {
                    mail.folder = FOLDERS[dice.roll(4)];
                    if self.places[&n].contains(place(mail.folder)) {
                        self.can_be_twice.insert(n);
                    }
                    self.lies(world, n, mail);
                }
            }
            // Deletes a copy for ever.
            4 => {
                let Some((n, id, _)) = dice.pick(&copies) else {
                    return;
                };
                world.new.remove_message(id);
                self.twin_was_touched |= self.all[n].is_twin();
            }
            // Gives a copy other labels.
            5 | 6 => {
                let Some((n, id, _)) = dice.pick(&copies) else {
                    return;
                };
                let work = world.label("Work");
                let labels: &[&str] = match dice.roll(6) {
                    0 => &[],
                    1 => &["INBOX"],
                    2 => &["Kept", "INBOX"],
                    3 => &["TRASH", "INBOX"],
                    4 => &["SPAM"],
                    _ => &["Kept", work.as_deref().unwrap_or("INBOX")],
                };
                world.new.set_labels(id, labels);
                self.moves(*n, held.contains(id));
            }
            // Renames or deletes a label.
            _ => {
                let Some(work) = world.label("Work") else {
                    return;
                };
                for (n, id, labels) in world.copies() {
                    if labels.contains(&work) {
                        self.moves(n, held.contains(&id));
                    }
                }
                if dice.one_in(2) {
                    world.new.remove_label(&work);
                } else {
                    let name = format!("Work {}", world.new.labels().len());
                    world.new.rename_label(&work, &name);
                }
            }
        }
    }
}

/// Status, code and source of a row.
type Told = (String, Option<String>, String, String);

impl World {
    fn copies(&self) -> Vec<Copied> {
        let all = self.new.messages().into_iter().map(|copy| {
            let subject = subject(&copy.raw);
            let n = subject[1..].strip_suffix('.').unwrap().parse().unwrap();
            (n, copy.id, copy.labels)
        });
        all.collect()
    }

    /// The id of a label in the new mailbox.
    fn label(&self, name: &str) -> Option<String> {
        let labels = self.new.labels().into_iter();
        let mut labels = labels.filter(|(_, known)| known == name);
        labels.next().map(|(id, _)| id)
    }

    /// The copies that the job knows.
    async fn held(&self, job: Uuid) -> BTreeSet<String> {
        let held = "select l.dest_id from ledger l join mailboxes m on m.id = l.mailbox_id
            where m.job_id = $1 and l.status = 'Migrated' and l.dest_id is not null";
        let held = sqlx::query_scalar(held).bind(job).fetch_all(&self.db.pool);
        held.await.unwrap().into_iter().collect()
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

    /// Runs the job to its end. After `stop_at` requests to Gmail the engine ends, or the person cancels the job, and it goes on.
    async fn end_with(&self, job: Uuid, stop_at: Option<(usize, bool)>) -> JobStatus {
        if let Some((requests, cancels)) = stop_at {
            let until = self.new.requests().len() + requests;
            let (stop, run) = self.start();
            let wait = async {
                while self.new.requests().len() < until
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
        let mut without = BTreeMap::<_, Vec<_>>::new();
        for (n, mail) in &truth.live {
            let count = copies.iter().filter(|copy| copy.0 == *n).count();
            if count == 0 {
                without.entry(place(mail.folder)).or_default().push(*n);
            }
            let can_be_twice = mail.id.is_none() || truth.can_be_twice.contains(n);
            assert!(
                count <= truth.places[n].len() || can_be_twice,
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

/// What Google does with the messages that it gets. A message has four tries in one run, so all its answers can be lost.
fn trouble(world: &World, dice: &mut Dice) {
    let import = |fault: Fault| world.new.fault(IMPORT, 1, fault);
    for _ in 0..dice.roll(8) {
        match dice.roll(7) {
            0 | 1 => import(Fault::ApplyThenDrop),
            2 => import(Fault::DropConnection),
            3 => import(Fault::Status(503)),
            4 => world.new.refuse(IMPORT, 400, "invalidArgument"),
            5 => {
                let now = Fault::StatusWithRetryAfter(429, "0".into());
                world.new.fault(IMPORT, 1, now);
            }
            _ => world.new.fault(IMPORT, 1, Fault::Delay(ms(0))),
        }
    }
    if dice.one_in(3) {
        let request = ["GET /messages", "GET /messages/*", "GET /history"][dice.roll(3)];
        world.new.fault(request, 1, Fault::DropConnection);
    }
    // Right before the first import of a message, or before the choice of its labels.
    if dice.one_in(2) {
        let request = ["GET /profile", "GET /labels"][dice.roll(2)];
        world.new.fault(request, dice.roll(4), Fault::Delay(ms(0)));
        world.new.fault(request, 1, Fault::DropConnection);
    }
}

async fn history(seed: u64) -> [usize; 3] {
    let mut dice = Dice(seed);
    let world = world().await;
    if dice.one_in(4) {
        world.new.refuse_label("SENT");
    }
    world.new.add_label("Kept", "Kept");
    for folder in &FOLDERS[1..] {
        world.imap.add_folder(OLD, folder, "");
    }
    let has_twins = dice.roll(3) < 2;
    let mut truth = Truth {
        has_twins,
        ..Truth::default()
    };
    for _ in 0..3 + dice.roll(6) {
        let n = truth.arrives(&world, &mut dice);
        // Another tool copied it before.
        if dice.one_in(6) && truth.live[&n].folder == "INBOX" {
            let mime = truth.mime(n);
            world.new.add_message(&["INBOX"], DATE_MS, &mime);
            truth.is_unsure = true;
        }
    }
    let mut job = world.job().await;
    let mut told = 0;
    let rounds = 2 + dice.roll(3);
    for round in 0..rounds {
        let mut kind = "first run";
        if round > 0 {
            let held = world.held(job).await;
            for _ in 0..dice.roll(4) {
                truth.act(&world, &mut dice, &held);
            }
            match dice.roll(5) {
                0 if !truth.twin_was_touched => {
                    kind = "second job";
                    truth.is_unsure = true;
                    truth.can_be_twice.extend(&truth.moved);
                    // The first job goes on with a label that got another name, and the second one does not know it.
                    let labels = world.new.labels();
                    if labels.iter().any(|(_, name)| name.starts_with("Work ")) {
                        let places = truth.places.iter();
                        let work = places.filter(|(_, at)| at.contains("Work"));
                        truth.can_be_twice.extend(work.map(|(n, _)| n));
                    }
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
        // Google knows its history for some days, and the search is late for some minutes. Not both at once.
        match dice.roll(4) {
            0 => world.new.delay_search(),
            1 => {
                world.new.catch_up();
                world.new.forget_history();
            }
            2 => world.new.catch_up(),
            _ => {}
        }
        trouble(&world, &mut dice);
        let stop_at = dice.one_in(3).then(|| (1 + dice.roll(60), dice.one_in(2)));
        let before: BTreeSet<_> = world.copies().into_iter().collect();
        let mut status = world.end_with(job, stop_at).await;
        world.new.heal();
        assert_ne!(status, JobStatus::Running, "seed {seed}, round {round}");
        let what = format!("seed {seed}, round {round}, {kind}, stop {stop_at:?}");
        let after: BTreeSet<_> = world.copies().into_iter().collect();
        assert!(before.is_subset(&after), "{what}: a message changed");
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
    }
    unreachable!()
}

/// `HISTORIES=0..5000` for more of them.
#[tokio::test]
async fn gmail_many_histories_lose_nothing_in_silence() {
    let seeds = std::env::var("HISTORIES").unwrap_or("0..24".into());
    let (from, to) = seeds.split_once("..").unwrap();
    let mut sum = [0; 3];
    for seed in from.parse().unwrap()..to.parse().unwrap() {
        let one = history(seed).await;
        sum = [0, 1, 2].map(|at| sum[at] + one[at]);
    }
    println!("runs, messages that were told to be missing, unclear at the end: {sum:?}");
}

/// The request right before the first import of the second one failed, so nothing of it was sent. The copy that is there is that of the
/// first one, whose row says that it failed.
#[tokio::test]
async fn gmail_a_fault_right_before_the_first_import_loses_no_twin() {
    let later = Fault::StatusWithRetryAfter(429, "0".into());
    for fault in [Fault::Status(503), later, Fault::DropConnection] {
        let what = format!("{fault:?}");
        let world = world().await;
        world.put("INBOX", MID, "one");
        world.put("INBOX", MID, "three");
        let job = world.job().await;
        world.new.fault("GET /messages", 1, Fault::Delay(ms(0)));
        world.new.fault(IMPORT, 1, Fault::ApplyThenDrop);
        world.new.fault("GET /messages", 3, Fault::DropConnection);
        world.new.fault("GET /profile", 1, Fault::Delay(ms(0)));
        world.new.fault("GET /profile", 1, fault);
        assert_eq!(world.end(job).await, JobStatus::Partial, "{what}");
        let first = (world.subjects(), world.rows().await);
        let status = world.rerun(job).await;
        let after = (status, world.results(job).await, world.rows().await);
        assert_eq!(
            world.subjects(),
            ["one", "three"],
            "{what} {first:?} {after:?}"
        );
        assert_eq!(status, JobStatus::Completed, "{what}");
        assert_eq!(world.ids().await, (2, 2), "{what}");
    }
}

/// Of these messages the person archived one, and nothing is left to do. The next check needs no message, only the ids.
#[tokio::test]
async fn one_archived_copy_does_not_make_a_later_check_read_the_folder() {
    let world = world().await;
    for n in 0..20 {
        world.put("INBOX", &format!("<m{n}@example.com>"), &format!("m{n}"));
    }
    let job = world.job().await;
    assert_eq!(world.end(job).await, JobStatus::Completed);
    let reads = || {
        let all = world.new.requests();
        all.iter()
            .filter(|line| line.contains("/messages/1"))
            .count()
    };
    world.new.set_labels(&world.id_of("m3"), &[]);
    let before = reads();
    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    assert_eq!(world.results(job).await, (Some(true), vec![], vec![]));
    assert_eq!(reads() - before, 0);
}

/// The copy that is there is that of a message which the old mailbox does not have any more. Its row failed after it was sent.
#[tokio::test]
async fn gmail_the_copy_of_a_twin_that_left_the_old_mailbox_answers_for_no_other() {
    let world = world().await;
    world.put("INBOX", MID, "one");
    world.put("Work", MID, "three");
    let job = world.job().await;
    world.new.fault(IMPORT, 8, Fault::DropConnection);
    assert_eq!(world.end(job).await, JobStatus::Partial);
    world.new.fault(IMPORT, 4, Fault::DropConnection);
    world.new.fault(IMPORT, 1, Fault::ApplyThenDrop);
    world.new.fault("GET /messages", 7, Fault::Delay(ms(0)));
    world.new.fault("GET /messages", 3, Fault::DropConnection);
    assert_eq!(world.rerun(job).await, JobStatus::Partial);
    assert_eq!(world.subjects(), ["three"]);
    let uid = world.imap.messages(OLD, "Work")[0].uid;
    world.imap.remove(OLD, "Work", uid);
    for _ in 0..2 {
        let status = world.rerun(job).await;
        let told = world.results(job).await;
        assert_eq!(status, JobStatus::Partial);
        assert_eq!(told.2, said("engine:same-message-id", 1));
    }
}

/// Known limit: the answers for `one` are lost and `three` never arrives. Then `one` moves in the old mailbox, which keeps its id, and is
/// written again in its new folder. The second run after that counts the first copy of `one` for `three`.
#[tokio::test]
async fn gmail_a_lost_answer_can_leave_a_copy_to_the_twin() {
    let world = world().await;
    world.old.add_label("Label_7", "Work");
    let put = |name| (world.old).add_message(&["Label_7"], DATE_MS, &mail(MID, name));
    let one = put("one");
    put("three");
    let job = world.job_from(ProviderId::Gmail).await;
    world.new.fault("GET /messages", 1, Fault::Delay(ms(0)));
    world.new.fault(IMPORT, 1, Fault::ApplyThenDrop);
    world.new.fault("GET /messages", 3, Fault::DropConnection);
    world.new.fault(IMPORT, 4, Fault::DropConnection);
    assert_eq!(world.end(job).await, JobStatus::Partial);
    assert_eq!(world.subjects(), ["one"]);
    world.old.set_labels(&one, &["INBOX"]);
    assert_eq!(world.rerun(job).await, JobStatus::Partial);
    let told = said("engine:same-message-id", 2);
    assert_eq!(world.results(job).await.2, told);
    assert_eq!(world.rerun(job).await, JobStatus::Completed);
    let expected = labelled(&[("one", &["INBOX"]), ("one", &["Work"])]);
    assert_eq!(world.there(), expected);
}
