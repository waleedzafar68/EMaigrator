#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{sync::Arc, time::Duration};

use common::{
    Db, FAST, Fake, Log, Msg, approved, awaiting, db, engine, engine_on, engine_with, finished,
    msg, ready, ready_imap, run_to_end, scope,
};
use emaigrator_core::{
    EngineSettings, ErrorClass, ErrorCode, Flags, FolderPath, Issue, IssueType, ItemKind,
    JobStatus, MailError, MailboxStatus, RemediationAction, Severity,
};
use emaigrator_engine::{Counts, Engine, Mailbox, Rate, Resolution, StoreError, Timing, queue};
use sqlx::AssertSqlSafe;
use time::OffsetDateTime;
use tokio::{
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const B: (&str, &str) = ("b@old.example.com", "y@new.example.com");
const OLD: &str = A.0;
const NEW: &str = A.1;
const INBOX: &[&str] = &["Inbox"];
const FOREVER: usize = usize::MAX;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn error(class: ErrorClass, code: &str) -> MailError {
    MailError {
        class,
        code: ErrorCode::new(code),
    }
}

fn throttled() -> MailError {
    error(ErrorClass::Throttled { retry_after: None }, "graph:429")
}

fn transient() -> MailError {
    let class = ErrorClass::Transient { retry_after: None };
    error(class, "graph:503:serviceUnavailable")
}

fn msgs(numbers: impl IntoIterator<Item = u32>) -> Vec<Msg> {
    numbers.into_iter().map(msg).collect()
}

/// The Message-IDs of these messages.
fn ids(numbers: impl IntoIterator<Item = u32>) -> Vec<String> {
    let id = |n| format!("m{n}@example.com");
    numbers.into_iter().map(id).collect()
}

fn sorted(mut list: Vec<String>) -> Vec<String> {
    list.sort();
    list
}

fn counts(total: i32, migrated: i32, skipped: i32, failed: i32) -> Counts {
    Counts {
        total,
        migrated,
        skipped,
        failed,
    }
}

/// One mailbox `a` to `x` with these messages in `Inbox`, and the job that copies them.
async fn one_job(numbers: impl IntoIterator<Item = u32>) -> (Db, Arc<Fake>, Uuid) {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, INBOX, msgs(numbers));
    let job = approved(&db, &[A]).await;
    (db, fake, job)
}

/// An engine at work until `stop`.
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

    /// Waits for a finished status, then stops.
    async fn end(self, db: &Db, job: Uuid) -> JobStatus {
        let status = finished(db, job).await;
        self.stop().await;
        status
    }
}

/// Asks every 10 ms. Fails after 10 s.
async fn until(what: &str, check: impl AsyncFn() -> bool) {
    let wait = async {
        while !check().await {
            sleep(ms(10)).await;
        }
    };
    let came = timeout(ms(10_000), wait).await;
    assert!(came.is_ok(), "never came: {what}");
}

/// One text about the job: `$1` is its id.
async fn ask(db: &Db, job: Uuid, query: &str) -> String {
    let query = AssertSqlSafe(query.to_owned());
    let text = sqlx::query_scalar::<_, Option<String>>(query)
        .bind(job)
        .fetch_one(&db.pool);
    text.await.unwrap().unwrap_or_default()
}

/// The state of the only work item of kind `mailbox` of a job.
async fn item(db: &Db, job: Uuid) -> String {
    ask(
        db,
        job,
        "select state from work where job_id = $1 and kind = 'mailbox'",
    )
    .await
}

async fn status(db: &Db, job: Uuid) -> JobStatus {
    db.store.job(db.me, job).await.unwrap().status
}

async fn mailboxes(db: &Db, job: Uuid) -> Vec<Mailbox> {
    db.store.mailboxes(db.me, job).await.unwrap()
}

async fn first(db: &Db, job: Uuid) -> Mailbox {
    mailboxes(db, job).await.remove(0)
}

/// Status and code of the row with this source reference, for example `Failed imap:bad-body`.
async fn row(db: &Db, job: Uuid, n: u32) -> String {
    let query = format!(
        "select concat_ws(' ', l.status, l.error_code) from ledger l
         join mailboxes m on m.id = l.mailbox_id where m.job_id = $1 and l.source_ref = '{n}'"
    );
    ask(db, job, &query).await
}

fn code(mailbox: &Mailbox) -> Option<&str> {
    mailbox.error_code.as_ref().map(ErrorCode::as_str)
}

/// The calls whose name begins with this.
fn calls(fake: &Fake, start: &str) -> Vec<String> {
    let journal = fake.journal().into_iter();
    journal.filter(|call| call.starts_with(start)).collect()
}

/// How often this one call was made.
fn times(fake: &Fake, name: &str) -> usize {
    fake.journal().iter().filter(|call| *call == name).count()
}

#[tokio::test]
async fn g15_each_pair_opens_its_own_mailboxes() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, msgs(1..=3));
    fake.put(B.0, INBOX, msgs(4..=5));
    let job = approved(&db, &[A, B]).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(fake.mail_in(A.1, INBOX), ids(1..=3));
    assert_eq!(fake.mail_in(B.1, INBOX), ids(4..=5));
    let mut sign_ins = fake.sign_ins();
    sign_ins.sort();
    let own = |address: &str| (address.to_owned(), format!("pw-{address}"));
    assert_eq!(sign_ins, [own(A.0), own(B.0)]);
}

#[tokio::test]
async fn g18_approved_folder_fixes_change_the_destination() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["A:B"], msgs([1]));
    fake.put(OLD, &["Old"], msgs([2]));
    let job = ready(&db, &[A]).await;
    let mailbox_id = first(&db, job).await.id;
    let issue = |id: &str, folder: &str, action| Issue {
        id: id.to_owned(),
        issue_type: IssueType::IllegalFolderName,
        severity: Severity::Warning,
        path: FolderPath(vec![folder.to_owned()]),
        mailbox_id,
        count: Some(1),
        description: String::new(),
        recommended_action: action,
        options: vec![action],
    };
    let (sanitize, rename) = (
        RemediationAction::SanitizeFolderName,
        RemediationAction::RenameFolder,
    );
    let issues = vec![issue("1", "A:B", sanitize), issue("2", "Old", rename)];
    awaiting(&db, job, issues).await;
    let answer = |id: &str, action, new_name: Option<&str>| Resolution {
        issue_id: id.to_owned(),
        action,
        new_name: new_name.map(str::to_owned),
    };
    let answers = vec![
        answer("1", sanitize, None),
        answer("2", rename, Some("New")),
    ];
    db.store.approve(db.me, job, 1, answers).await.unwrap();

    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(fake.mail_in(NEW, &["A_B"]), ids([1]));
    assert_eq!(fake.mail_in(NEW, &["New"]), ids([2]));
    assert_eq!(times(&fake, "ensure_folder A:B"), 0);
    assert_eq!(times(&fake, "ensure_folder Old"), 0);
}

#[tokio::test]
async fn g20_only_messages_inside_the_window_are_copied() {
    let (db, fake) = (db().await, Fake::new());
    let start = msg(0).received;
    let end = start + time::Duration::days(10);
    let second = time::Duration::SECOND;
    let received = [start - second, start, end - second, end];
    let dated = (1..).zip(received);
    let dated = dated.map(|(n, received)| Msg { received, ..msg(n) });
    fake.put(OLD, INBOX, dated.collect());
    let job = ready(&db, &[A]).await;
    let mut window = scope(&[A]);
    (window.since, window.before) = (Some(start), Some(end));
    db.store.set_scope(db.me, job, window).await.unwrap();
    awaiting(&db, job, vec![]).await;
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();

    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(fake.mail_in(NEW, INBOX), ids(2..=3));
    assert_eq!(first(&db, job).await.counts, counts(2, 2, 0, 0));
    let queries = fake.queries();
    // The listing, and the check at the end.
    assert_eq!(queries.len(), 2);
    for query in queries {
        assert_eq!(query.window.since, Some(start));
        assert_eq!(query.window.before, Some(end));
    }
}

#[tokio::test]
async fn g21_excluded_folder_is_neither_created_nor_copied() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["Archive"], msgs(1..=2));
    fake.put(OLD, &["Projects", "Archive"], msgs([3]));
    let job = ready(&db, &[A]).await;
    let mut filter = scope(&[A]);
    filter.exclude = vec![FolderPath(vec!["archive".to_owned()])];
    db.store.set_scope(db.me, job, filter).await.unwrap();
    awaiting(&db, job, vec![]).await;
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();

    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(times(&fake, "ensure_folder Archive"), 0);
    assert_eq!(times(&fake, "list_messages Archive"), 0);
    assert_eq!(fake.mail_in(NEW, &["Projects", "Archive"]), ids([3]));
    assert_eq!(first(&db, job).await.counts, counts(1, 1, 0, 0));
}

#[tokio::test]
async fn g33_one_unreadable_message_fails_alone() {
    for call in ["open Inbox 7", "list_messages Inbox 7"] {
        let (db, fake, job) = one_job(1..=20).await;
        fake.fail(call, 1, error(ErrorClass::Rejected, "imap:bad-body"));
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
        let mailbox = first(&db, job).await;
        assert_eq!(mailbox.status, MailboxStatus::Partial, "{call}");
        assert_eq!(mailbox.counts, counts(20, 19, 0, 1), "{call}");
        assert_eq!(row(&db, job, 7).await, "Failed imap:bad-body", "{call}");
        assert_eq!(fake.mail_in(NEW, INBOX), ids((1..=20).filter(|n| *n != 7)));
    }
}

#[tokio::test]
async fn g34_refused_sign_in_ends_the_job() {
    let (db, fake, job) = one_job([1]).await;
    let refused = error(ErrorClass::Fatal, "imap:auth-failed");
    fake.fail(&format!("source {OLD}"), FOREVER, refused);
    let end = timeout(ms(15_000), run_to_end(&db, &fake, job)).await;
    assert_eq!(end.unwrap(), JobStatus::Failed);
    let mailbox = first(&db, job).await;
    assert_eq!(mailbox.status, MailboxStatus::Failed);
    assert_eq!(code(&mailbox), Some("imap:auth-failed"));
    let ended = db.store.job(db.me, job).await.unwrap().finished_at;
    assert!(ended.is_some());
    assert_eq!(item(&db, job).await, "done");
}

/// All pairs of an IMAP destination go into one account, and some servers lock it after a few wrong
/// passwords.
#[tokio::test]
async fn a_refused_password_of_the_one_new_account_is_sent_once_in_each_run() {
    let (db, fake) = (db().await, Fake::new());
    let sources: Vec<_> = (0..5).map(|n| format!("u{n}@old.example.com")).collect();
    // One account in any letter case.
    let dests = [NEW, "X@new.example.com"].into_iter().cycle();
    let pairs: Vec<_> = sources.iter().map(String::as_str).zip(dests).collect();
    let refused = error(ErrorClass::Fatal, "imap:auth-failed");
    for dest in [NEW, "X@new.example.com"] {
        fake.fail(&format!("destination {dest}"), FOREVER, refused.clone());
    }
    let job = ready_imap(&db, &pairs).await;
    awaiting(&db, job, vec![]).await;
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    let running = start(engine(&db, &fake));
    // A new run asks again: the password may be a new one.
    for runs in 1..=2 {
        assert_eq!(finished(&db, job).await, JobStatus::Failed);
        assert_eq!(calls(&fake, "destination ").len(), runs);
        let mailboxes = mailboxes(&db, job).await;
        let is_refused = |mailbox| code(mailbox) == Some("imap:auth-failed:new-mailbox");
        assert!(mailboxes.iter().all(is_refused));
        if runs == 1 {
            db.store.rerun(db.me, job).await.unwrap();
        }
    }
    running.stop().await;
}

/// An account that has opened in this run has a good password, so what the server says to a later sign-in is not about that.
#[tokio::test]
async fn an_account_that_has_opened_is_asked_again_after_a_refusal() {
    let (db, fake) = (db().await, Fake::new());
    // One account in two spellings: the server refuses the second one.
    let other = "X@new.example.com";
    let pairs = [
        (OLD, NEW),
        ("b@old.example.com", other),
        ("c@old.example.com", NEW),
    ];
    let refused = error(ErrorClass::Fatal, "imap:auth-failed");
    fake.fail(&format!("destination {other}"), FOREVER, refused);
    let job = ready_imap(&db, &pairs).await;
    awaiting(&db, job, vec![]).await;
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    let mailboxes = mailboxes(&db, job).await;
    let codes: Vec<_> = mailboxes.iter().map(code).collect();
    assert_eq!(codes, [None, Some("imap:auth-failed:new-mailbox"), None]);
}

/// The password is changed in the middle of a run. One refusal after the account has opened ends one pair,
/// the next one is remembered.
#[tokio::test]
async fn a_password_that_changes_in_a_run_is_not_sent_by_every_pair() {
    for (at_once, most) in [(1, 2), (8, 9)] {
        let (db, fake) = (db().await, Fake::new());
        let sources: Vec<_> = (0..24).map(|n| format!("u{n}@old.example.com")).collect();
        for source in &sources {
            fake.put(source, INBOX, msgs([1]));
        }
        let pairs: Vec<_> = sources
            .iter()
            .map(|source| (source.as_str(), NEW))
            .collect();
        fake.after_writes(1, |fake| {
            let refused = error(ErrorClass::Fatal, "imap:auth-failed");
            fake.fail(&format!("destination {NEW}"), FOREVER, refused);
        });
        let job = ready_imap(&db, &pairs).await;
        awaiting(&db, job, vec![]).await;
        db.store.approve(db.me, job, 1, vec![]).await.unwrap();
        let settings = EngineSettings {
            max_mailboxes: at_once,
            ..EngineSettings::default()
        };
        let running = start(engine_with(&db, &fake, settings));
        assert_eq!(running.end(&db, job).await, JobStatus::Partial);
        let mailboxes = mailboxes(&db, job).await;
        let opened = mailboxes.iter().filter(|one| code(one).is_none()).count();
        let refused = calls(&fake, "destination ").len() - opened;
        assert!(refused <= most, "{refused}");
    }
}

/// Another job into the same account can have another password.
#[tokio::test]
async fn the_refusal_of_one_job_is_not_that_of_another() {
    let (db, fake) = (db().await, Fake::new());
    let refused = error(ErrorClass::Fatal, "imap:auth-failed");
    fake.fail(&format!("destination {NEW}"), 1, refused);
    let mut jobs = Vec::new();
    for _ in 0..2 {
        let job = ready_imap(&db, &[A]).await;
        awaiting(&db, job, vec![]).await;
        db.store.approve(db.me, job, 1, vec![]).await.unwrap();
        jobs.push(job);
    }
    let running = start(engine(&db, &fake));
    let mut ends = [finished(&db, jobs[0]).await, finished(&db, jobs[1]).await];
    running.stop().await;
    ends.sort_by_key(|end| *end != JobStatus::Failed);
    assert_eq!(ends, [JobStatus::Failed, JobStatus::Completed]);
}

/// Microsoft 365 signs in with the app, so what one pair hears is not about a password that all pairs send.
#[tokio::test]
async fn at_microsoft_365_each_pair_asks_for_its_mailbox() {
    let (db, fake) = (db().await, Fake::new());
    let refused = error(ErrorClass::Fatal, "graph:mailbox-not-found");
    fake.fail(&format!("destination {NEW}"), 1, refused);
    let job = ready(&db, &[A, ("b@old.example.com", NEW)]).await;
    awaiting(&db, job, vec![]).await;
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    assert_eq!(calls(&fake, "destination ").len(), 2);
}

/// Two servers of one kind refuse with the same codes. The page asks for the password of the mailbox that the code names.
#[tokio::test]
async fn a_refusal_of_two_servers_of_one_kind_names_the_mailbox_in_a_run_too() {
    for (call, side) in [
        (&*format!("source {OLD}"), "old"),
        (&*format!("destination {NEW}"), "new"),
        ("list_folders", "old"),
        ("list_folders at the destination", "new"),
    ] {
        let (db, fake) = (db().await, Fake::new());
        fake.put(OLD, INBOX, msgs([1]));
        let job = ready_imap(&db, &[A]).await;
        awaiting(&db, job, vec![]).await;
        db.store.approve(db.me, job, 1, vec![]).await.unwrap();
        fake.fail(call, FOREVER, error(ErrorClass::Fatal, "imap:auth-failed"));
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
        let named = format!("imap:auth-failed:{side}-mailbox");
        assert_eq!(code(&first(&db, job).await), Some(&*named), "{call}");
    }
}

#[tokio::test]
async fn g37_reconcile_on_a_destination_that_cannot_list_ends_the_job() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, INBOX, msgs([1]));
    fake.put(NEW, INBOX, msgs([2]));
    let refused = error(ErrorClass::Fatal, "imap:cannot-list");
    fake.fail("list_entries Inbox", FOREVER, refused);
    let job = ready(&db, &[A]).await;
    db.store.reconcile(db.me, job).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
    let mailbox = first(&db, job).await;
    assert_eq!(mailbox.status, MailboxStatus::Failed);
    assert_eq!(code(&mailbox), Some("imap:cannot-list"));
}

#[test]
fn g44_rate_is_messages_of_the_last_minute() {
    let start = Instant::now();
    let at = |seconds: u64| start + Duration::from_secs(seconds);
    let rate = |seconds: &mut dyn Iterator<Item = u64>| {
        let mut rate = Rate::new(start);
        seconds.for_each(|second| rate.done(at(second)));
        rate
    };
    assert_eq!(rate(&mut (1..=30)).per_minute(at(30)), 60);
    assert_eq!(rate(&mut (1..=4)).per_minute(at(4)), 0);
    let steady = rate(&mut (1..=120));
    assert_eq!(steady.per_minute(at(120)), 60);
    assert_eq!(steady.per_minute(at(180)), 0);
}

#[tokio::test]
async fn g44_a_running_mailbox_shows_its_rate() {
    let (db, fake, job) = one_job(1..=3).await;
    let block = fake.block("write 3");
    // A mailbox that starts again shows 0: the lease must last.
    let run = start(engine(&db, &fake));
    block.reached().await;
    // Not before 5 s, and a busy computer stores it later.
    until("a rate", async || first(&db, job).await.msgs_per_min != 0).await;
    let rate = first(&db, job).await.msgs_per_min;
    assert!((10..=24).contains(&rate), "{rate}");
    drop(block);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    assert_eq!(first(&db, job).await.msgs_per_min, 0);
}

#[tokio::test]
async fn g46_no_more_mailboxes_run_than_the_setting_allows() {
    let pairs: Vec<_> = (1..=4)
        .map(|n| {
            let (from, to) = (
                format!("s{n}@old.example.com"),
                format!("d{n}@new.example.com"),
            );
            (from, to)
        })
        .collect();
    let pairs: Vec<_> = pairs
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let blocks = |fake: &Fake| (1..=4).map(|n| fake.block(&format!("write {n}"))).collect();
    let default = EngineSettings::default();

    let (db, fake) = (db().await, Fake::new());
    for (n, (from, _)) in (1..).zip(&pairs) {
        fake.put(from, INBOX, msgs([n]));
    }
    let job = approved(&db, &pairs).await;
    let open: Vec<_> = blocks(&fake);
    let two = EngineSettings {
        max_mailboxes: 2,
        ..default
    };
    let run = start(engine_with(&db, &fake, two));
    let running = async || {
        let all = mailboxes(&db, job).await.into_iter();
        all.filter(|m| m.status == MailboxStatus::Running).count()
    };
    until("two writes", async || calls(&fake, "write").len() == 2).await;
    sleep(ms(500)).await;
    assert_eq!(running().await, 2);
    assert_eq!(calls(&fake, "write").len(), 2);
    drop(open);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);

    let (db, fake) = (common::db().await, Fake::new());
    for (n, (from, _)) in (1..).zip(&pairs[..2]) {
        let size = Some(1_000_000);
        fake.put(from, INBOX, vec![Msg { size, ..msg(n) }]);
    }
    let job = approved(&db, &pairs[..2]).await;
    let open: Vec<_> = blocks(&fake);
    let small = EngineSettings {
        memory_budget_mb: 1,
        ..default
    };
    let run = start(engine_with(&db, &fake, small));
    let running = async || {
        let all = mailboxes(&db, job).await.into_iter();
        all.filter(|m| m.status == MailboxStatus::Running).count()
    };
    until("one write", async || calls(&fake, "write").len() == 1).await;
    sleep(ms(500)).await;
    assert_eq!(running().await, 2);
    assert_eq!(calls(&fake, "open").len(), 1);
    drop(open);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);

    let (db, fake, job) = one_job(1..=4).await;
    let open: Vec<_> = blocks(&fake);
    let copies = EngineSettings {
        copies_per_mailbox: 2,
        ..default
    };
    let run = start(engine_with(&db, &fake, copies));
    until("two writes", async || calls(&fake, "write").len() == 2).await;
    sleep(ms(500)).await;
    assert_eq!(calls(&fake, "write").len(), 2);
    drop(open);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
}

#[tokio::test]
async fn g133_empty_mailbox_ends_the_job() {
    for pairs in [&[A][..], &[A, B], &[B, A]] {
        let (db, fake) = (db().await, Fake::new());
        fake.put(A.0, INBOX, vec![]);
        fake.put(B.0, INBOX, msgs(1..=2));
        let job = approved(&db, pairs).await;
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
        for mailbox in mailboxes(&db, job).await {
            let total = if mailbox.source.as_str() == A.0 { 0 } else { 2 };
            assert_eq!(mailbox.counts, counts(total, total, 0, 0));
            assert_eq!(mailbox.status, MailboxStatus::Completed);
        }
        assert_eq!(times(&fake, "ensure_folder Inbox"), pairs.len());
        assert_eq!(fake.mail_in(A.1, INBOX), ids([]));
    }
}

#[tokio::test]
async fn wrk_new_1_nothing_is_finished_before_every_folder_is_listed() {
    let (db, fake, job) = one_job([1]).await;
    fake.put(OLD, &["Projects"], msgs([2]));
    let block = fake.block("list_messages Projects");
    let run = start(engine(&db, &fake));
    block.reached().await;
    sleep(ms(500)).await;
    assert_eq!(status(&db, job).await, JobStatus::Running);
    assert_eq!(first(&db, job).await.status, MailboxStatus::Running);
    let listed = "select enumerated_run::text from mailboxes where job_id = $1";
    assert_eq!(ask(&db, job, listed).await, "");
    assert_eq!(calls(&fake, "write"), [""; 0]);
    drop(block);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    assert_eq!(first(&db, job).await.counts, counts(2, 2, 0, 0));
}

#[tokio::test]
async fn api_new_10_counts_are_in_the_table_during_the_run() {
    let (db, fake, job) = one_job(1..=5).await;
    let block = fake.block("write 3");
    let run = start(engine(&db, &fake));
    block.reached().await;
    let shown = async || {
        let mailbox = first(&db, job).await;
        mailbox.counts == counts(5, 2, 0, 0)
            && mailbox.status == MailboxStatus::Running
            && mailbox.current_folder == Some(FolderPath(vec!["Inbox".to_owned()]))
    };
    until("the counts", shown).await;
    drop(block);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
}

#[tokio::test]
async fn a_throttled_message_waits_and_never_fails() {
    // The second one is about no single message.
    for call in ["write 3", "ensure_folder Inbox"] {
        let (db, fake, job) = one_job(1..=5).await;
        fake.fail(call, 5, throttled());
        let start = Instant::now();
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
        assert_eq!(first(&db, job).await.counts, counts(5, 5, 0, 0));
        assert_eq!(times(&fake, call), 6);
        // The server names no time, so each wait is twice as long as the one before.
        let least = FAST.throttle * (1 + 2 + 4 + 8 + 16);
        assert!(start.elapsed() >= least, "{call}");
        let attempt = "select attempt::text from work where job_id = $1 and kind = 'mailbox'";
        assert_eq!(ask(&db, job, attempt).await, "0");
    }
}

/// With two copies at a time the short wait of one message would hide the long one of the other. So would one that has ended.
#[tokio::test]
async fn the_later_end_of_two_waits_is_shown() {
    let (db, fake, job) = one_job(1..=3).await;
    let wait = |retry_after| error(ErrorClass::Throttled { retry_after }, "graph:429");
    fake.fail("write 1", 1, wait(Some(ms(100))));
    fake.then_fail("write 1", 1, wait(Some(Duration::from_secs(3600))));
    fake.fail("write 3", 1, wait(Some(ms(100))));
    let block = fake.block("write 2");
    let two = EngineSettings {
        copies_per_mailbox: 2,
        ..EngineSettings::default()
    };
    let run = start(engine_with(&db, &fake, two));
    let is_long = async || {
        let until = first(&db, job).await.throttled_until;
        until.is_some_and(|until| until > OffsetDateTime::now_utc() + ms(1_800_000))
    };
    until("the long wait", is_long).await;
    drop(block);
    let is_copied = async || first(&db, job).await.counts.migrated == 2;
    until("the other two messages", is_copied).await;
    assert!(is_long().await);
    run.stop().await;
}

/// Else nobody knows why a mailbox stands still, or the check before a run.
#[tokio::test]
async fn a_long_wait_that_we_guess_is_in_the_log() {
    for (secs, is_told) in [(60, false), (61, true)] {
        let (db, fake, job) = one_job(1..=1).await;
        fake.fail("write 1", 1, throttled());
        let throttle = Duration::from_secs(secs);
        let timing = Timing { throttle, ..FAST };
        let log = Log::default();
        let guard = log.catch();
        let settings = EngineSettings::default();
        let run = start(engine_on(&db.store, &fake, settings, timing));
        let waits = async || first(&db, job).await.throttled_until.is_some();
        until("the wait", waits).await;
        run.stop().await;
        drop(guard);
        let text = log.text();
        let mut lines = text.lines().filter(|line| line.contains(" WARN "));
        let told = lines.any(|line| line.contains("graph:429") && line.contains("seconds=61"));
        assert_eq!(told, is_told, "{text}");
    }
}

#[tokio::test]
async fn a_transient_error_is_tried_four_times() {
    let (db, fake, job) = one_job(1..=5).await;
    fake.fail("write 3", 3, transient());
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(first(&db, job).await.counts, counts(5, 5, 0, 0));

    let (db, fake, job) = one_job(1..=5).await;
    fake.fail("write 3", 4, transient());
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    assert_eq!(first(&db, job).await.counts, counts(5, 4, 0, 1));
    let failed = "Failed graph:503:serviceUnavailable";
    assert_eq!(row(&db, job, 3).await, failed);
    assert_eq!(times(&fake, "write 3"), 4);
}

#[tokio::test]
async fn an_unreachable_server_fails_no_message() {
    let (db, fake, job) = one_job(1..=5).await;
    let gone = error(ErrorClass::Unavailable, "graph:unreachable");
    fake.fail("write 3", 1, gone.clone());
    // The next claim waits here, so the state between the two can be seen.
    let run = start(engine(&db, &fake));
    until("a second claim", async || calls(&fake, "source").len() == 2).await;
    let error = "select last_error from work where job_id = $1 and kind = 'mailbox'";
    assert_eq!(ask(&db, job, error).await, "graph:unreachable");
    let failed = "select count(*)::text from ledger l join mailboxes m on m.id = l.mailbox_id
                  where m.job_id = $1 and l.status = 'Failed'";
    assert_eq!(ask(&db, job, failed).await, "0");
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    assert_eq!(first(&db, job).await.counts, counts(5, 5, 0, 0));
    assert_eq!(fake.mail_in(NEW, INBOX), ids(1..=5));

    let (db, fake, job) = one_job(1..=5).await;
    fake.fail(&format!("source {OLD}"), FOREVER, gone);
    sqlx::query("update work set max_attempts = 2 where job_id = $1")
        .bind(job)
        .execute(&db.pool)
        .await
        .unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
    let mailbox = first(&db, job).await;
    assert_eq!(mailbox.status, MailboxStatus::Failed);
    assert_eq!(code(&mailbox), Some("engine:unreachable"));
    assert_eq!(ask(&db, job, failed).await, "0");
    assert_eq!(calls(&fake, "source").len(), 2);
}

#[tokio::test]
async fn a_vanished_message_is_skipped_and_in_no_count() {
    let (db, fake, job) = one_job(1..=3).await;
    let gone = error(ErrorClass::Gone, "imap:message-gone");
    fake.fail("open Inbox 2", 1, gone);
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(row(&db, job, 2).await, "Skipped engine:source-gone");
    assert_eq!(first(&db, job).await.counts, counts(2, 2, 0, 0));
}

/// The numbers in the middle of the run, before the end of the mailbox counts again. A message that failed is still one.
#[tokio::test]
async fn a_vanished_message_leaves_the_live_counts_at_once() {
    let (db, fake, job) = one_job(1..=6).await;
    let gone = error(ErrorClass::Gone, "imap:message-gone");
    fake.fail("open Inbox 2", 1, gone);
    fake.fail("open Inbox 3", 1, error(ErrorClass::Rejected, "graph:413"));
    let block = fake.block("write 5");
    let run = start(engine(&db, &fake));
    block.reached().await;
    let shown = async || first(&db, job).await.counts == counts(5, 2, 0, 1);
    until("the counts", shown).await;
    drop(block);
    assert_eq!(run.end(&db, job).await, JobStatus::Partial);
    assert_eq!(first(&db, job).await.counts, counts(5, 4, 0, 1));
}

/// Nobody knows whether it is gone, so the user must hear of it.
#[tokio::test]
async fn a_message_that_cannot_be_read_for_now_is_not_gone() {
    let (db, fake, job) = one_job(1..=3).await;
    fake.fail("open Inbox 2", 4, transient());
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    let failed = "Failed graph:503:serviceUnavailable";
    assert_eq!(row(&db, job, 2).await, failed);
    let mailbox = first(&db, job).await;
    assert_eq!(mailbox.status, MailboxStatus::Partial);
    assert_eq!(mailbox.counts, counts(3, 2, 0, 1));
    assert_eq!(times(&fake, "open Inbox 2"), 4);
}

#[tokio::test]
async fn pause_during_the_last_message_leaves_the_job_paused() {
    let (db, fake, job) = one_job(1..=3).await;
    let block = fake.block("write 3");
    let run = start(engine(&db, &fake));
    block.reached().await;
    db.store.pause(db.me, job).await.unwrap();
    drop(block);
    until("a held item", async || item(&db, job).await == "held").await;
    assert_eq!(row(&db, job, 3).await, "Migrated");
    assert_eq!(status(&db, job).await, JobStatus::Paused);
    assert_eq!(first(&db, job).await.status, MailboxStatus::Running);
    db.store.resume(db.me, job).await.unwrap();
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    assert_eq!(fake.mail_in(NEW, INBOX).len(), 3);
}

#[tokio::test]
async fn a_paused_job_is_not_copied_after_a_crash() {
    let (db, fake, job) = one_job(1..=3).await;
    let claimed = queue::claim(&db.pool, "dead", ms(100), Some(job)).await;
    assert!(claimed.unwrap().is_some());
    db.store.pause(db.me, job).await.unwrap();
    assert_eq!(item(&db, job).await, "leased");
    let run = start(engine(&db, &fake));
    until("a held item", async || item(&db, job).await == "held").await;
    run.stop().await;
    assert_eq!(calls(&fake, "source"), [""; 0]);
}

#[tokio::test]
async fn a_second_job_for_the_same_mailbox_copies_nothing_twice() {
    let (db, fake, one) = one_job(1..=3).await;
    assert_eq!(run_to_end(&db, &fake, one).await, JobStatus::Completed);
    fake.put(OLD, INBOX, msgs(4..=5));
    let two = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, two).await, JobStatus::Completed);
    assert_eq!(fake.mail_in(NEW, INBOX), ids(1..=5));
    db.store.rerun(db.me, one).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, one).await, JobStatus::Completed);
    assert_eq!(fake.mail_in(NEW, INBOX), ids(1..=5));
    assert_eq!(first(&db, one).await.counts, counts(5, 0, 5, 0));

    // The user moves mail at the destination, into a folder that no job knows.
    fake.move_to(NEW, INBOX, 1, &["Done"]);
    let three = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, three).await, JobStatus::Completed);
    assert_eq!(fake.mail_in(NEW, INBOX), ids(2..=5));
    assert_eq!(fake.mail_in(NEW, &["Done"]), ids([1]));

    for n in 3..=5 {
        fake.move_to(NEW, INBOX, n, &["Done"]);
    }
    fake.move_to(NEW, INBOX, 2, &["Drafts"]);
    let before = calls(&fake, "write").len();
    let four = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, four).await, JobStatus::Completed);
    assert_eq!(calls(&fake, "write")[before..], ["write 2"]);
    assert_eq!(fake.mail_in(NEW, INBOX), ids([2]));
    assert_eq!(fake.mail_in(NEW, &["Done"]), ids([1, 3, 4, 5]));
}

#[tokio::test]
async fn a_new_message_with_an_old_id_is_copied() {
    let twin = |n, size| Msg {
        message_id: msg(1).message_id,
        size: Some(size),
        ..msg(n)
    };
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, INBOX, vec![twin(1, 10), twin(2, 10)]);
    let job = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(calls(&fake, "write"), ["write 1", "write 2"]);
    fake.remove(OLD, INBOX, 1);
    fake.put(OLD, INBOX, vec![twin(3, 99)]);
    db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(calls(&fake, "write"), ["write 1", "write 2", "write 3"]);
    assert_eq!(fake.mail_in(NEW, INBOX), ids([1, 1, 1]));
}

#[tokio::test]
async fn equal_message_ids_are_never_written_side_by_side() {
    let (db, fake) = (db().await, Fake::new());
    let mut messages = msgs(1..=6);
    messages[1].message_id = messages[0].message_id.clone();
    fake.put(OLD, INBOX, messages);
    let job = approved(&db, &[A]).await;
    let block = fake.block("write 1");
    let four = EngineSettings {
        copies_per_mailbox: 4,
        ..EngineSettings::default()
    };
    let run = start(engine_with(&db, &fake, four));
    block.reached().await;
    until("the others", async || calls(&fake, "write").len() == 5).await;
    sleep(ms(500)).await;
    let writes = sorted(calls(&fake, "write"));
    assert_eq!(
        writes,
        ["write 1", "write 3", "write 4", "write 5", "write 6"]
    );
    assert_eq!(times(&fake, "open Inbox 2"), 0);
    drop(block);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    let arrived = sorted(fake.mail_in(NEW, INBOX));
    assert_eq!(arrived, ids([1, 1, 3, 4, 5, 6]));
}

#[tokio::test]
async fn a_refused_folder_is_left_out_and_named() {
    let (db, fake, job) = one_job([1]).await;
    fake.put(OLD, &["Projects"], msgs(2..=3));
    fake.put(OLD, &["Sent"], msgs([4]));
    let refused = error(ErrorClass::Rejected, "imap:command-no");
    fake.fail("list_messages Projects", 1, refused);
    let folder = "select f.error_code from folders f join mailboxes m on m.id = f.mailbox_id
                  where m.job_id = $1 and f.source_path = '[\"Projects\"]'";
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    assert_eq!(fake.mail_in(NEW, INBOX), ids([1]));
    assert_eq!(fake.mail_in(NEW, &["Sent"]), ids([4]));
    let mailbox = first(&db, job).await;
    assert_eq!(mailbox.status, MailboxStatus::Partial);
    assert_eq!(code(&mailbox), Some("imap:command-no"));
    assert_eq!(ask(&db, job, folder).await, "imap:command-no");
    assert_eq!(times(&fake, "open Projects 2"), 0);

    db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(fake.mail_in(NEW, INBOX), ids([1]));
    assert_eq!(fake.mail_in(NEW, &["Projects"]), ids([2, 3]));
    assert_eq!(fake.mail_in(NEW, &["Sent"]), ids([4]));
    assert_eq!(code(&first(&db, job).await), None);
    assert_eq!(ask(&db, job, folder).await, "");
}

/// Hidden is not gone: only of a folder that is gone, or that holds no mail any more, nothing can be missing.
#[tokio::test]
async fn a_copied_folder_that_is_hidden_now_is_left_out_and_named() {
    for left_out in [false, true] {
        let (db, fake, job) = one_job([1]).await;
        for (folder, n) in [("Shared", 2), ("Emptied", 3), ("Gone", 4)] {
            fake.put(OLD, &[folder], msgs([n]));
            fake.fail(
                &format!("write {n}"),
                1,
                error(ErrorClass::Rejected, "imap:too-big"),
            );
        }
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);

        fake.put(OLD, &["Shared"], msgs([5]));
        fake.hide(OLD, &["Shared"]);
        fake.remove(OLD, &["Emptied"], 3);
        fake.hide(OLD, &["Emptied"]);
        fake.remove_folder(OLD, &["Gone"]);
        if left_out {
            let leave_out = "update jobs set exclude_folders = '[[\"Shared\"]]' where id = $1";
            sqlx::query(leave_out)
                .bind(job)
                .execute(&db.pool)
                .await
                .unwrap();
        }
        db.store.rerun(db.me, job).await.unwrap();
        let end = run_to_end(&db, &fake, job).await;
        let named = "select string_agg(concat(f.source_path->>0, ' ', f.error_code), ', ') from folders f
                     join mailboxes m on m.id = f.mailbox_id where m.job_id = $1 and f.error_code is not null";
        let named = ask(&db, job, named).await;
        let rows = [
            row(&db, job, 2).await,
            row(&db, job, 3).await,
            row(&db, job, 4).await,
        ];
        let gone = "Skipped engine:source-gone";
        if left_out {
            assert_eq!((end, &*named), (JobStatus::Completed, ""));
            assert_eq!(rows, [gone; 3]);
        } else {
            let others = "engine:folder-of-others";
            assert_eq!(end, JobStatus::Partial);
            assert_eq!(code(&first(&db, job).await), Some(others));
            assert_eq!(named, format!("Shared {others}"));
            assert_eq!(rows, ["Failed imap:too-big", gone, gone]);
        }
        assert_eq!(fake.mail_in(NEW, &["Shared"]), [""; 0]);
    }
}

/// Without the reason a mailbox that waits for hours looks like one that hangs.
#[tokio::test]
async fn an_open_mailbox_says_why_it_waits_and_until_when() {
    let (db, _, job) = one_job([1]).await;
    let set = async |change: &str| {
        let change = format!("update work set {change} where job_id = $1 and kind = 'mailbox'");
        let done = sqlx::query(AssertSqlSafe(change)).bind(job);
        assert_eq!(done.execute(&db.pool).await.unwrap().rows_affected(), 1);
        let mailbox = first(&db, job).await;
        let waits = mailbox
            .throttled_until
            .map(|until| until > OffsetDateTime::now_utc());
        (code(&mailbox).map(str::to_owned), waits)
    };
    let away = (Some("engine:key-service".to_owned()), Some(true));
    let later = "run_at = now() + interval '5 minutes'";
    assert_eq!(set("last_error = null").await, (None, None));
    assert_eq!(
        set(&format!("last_error = 'engine:key-service', {later}")).await,
        away
    );
    // The next try can begin at any moment, or it goes on, or the user has paused the job.
    assert_eq!(set("run_at = now()").await, (None, None));
    assert_eq!(set(&format!("state = 'held', {later}")).await, (None, None));
    // "Several times" is not true after the first time.
    // And after an error of the database nobody has "stopped trying".
    for code in ["engine:worker-gave-up", "engine:unreachable"] {
        let shown = set(&format!("state = 'ready', last_error = '{code}'")).await;
        assert_eq!(shown, (None, None), "{code}");
    }
}

/// The check has seen new mail in one folder, and then the server is away. The reason of the wait is not the new mail.
#[tokio::test]
async fn a_wait_during_the_check_shows_its_own_reason() {
    let retry_after = Some(Duration::from_secs(3600));
    // A mailbox that is only slowed down has no code: the time says it.
    for (class, away, shown) in [
        (
            ErrorClass::Unavailable,
            "imap:connect-failed",
            Some("imap:connect-failed"),
        ),
        (ErrorClass::Throttled { retry_after }, "graph:429", None),
    ] {
        let (db, fake) = (db().await, Fake::new());
        fake.put(OLD, &["A"], msgs(1..=3));
        fake.put(OLD, &["B"], msgs(4..=5));
        let job = approved(&db, &[A]).await;
        fake.after_writes(5, move |fake| {
            fake.put(OLD, &["A"], msgs([6]));
            fake.fail("list_messages B", FOREVER, error(class, away));
        });
        let timing = Timing {
            unit_waits: [Duration::from_secs(300); 4],
            ..FAST
        };
        let run = start(engine_on(
            &db.store,
            &fake,
            EngineSettings::default(),
            timing,
        ));
        until("a long wait", async || {
            let soon = OffsetDateTime::now_utc() + Duration::from_secs(30);
            let until = first(&db, job).await.throttled_until;
            until.is_some_and(|until| until > soon)
        })
        .await;
        let note = "select error_code from mailboxes where job_id = $1";
        assert_eq!(ask(&db, job, note).await, "engine:source-changed");
        assert_eq!(code(&first(&db, job).await), shown);
        run.stop().await;
    }
}

/// Nothing of the mailbox is copied, and only the name of the folder tells a person what to do.
#[tokio::test]
async fn a_folder_that_the_new_mailbox_refuses_is_named() {
    let (db, fake, job) = one_job([1]).await;
    fake.put(OLD, &["Projects", "2024"], msgs([2]));
    let projects = Some(FolderPath(vec!["Projects".to_owned(), "2024".to_owned()]));
    let taken = error(ErrorClass::Rejected, "graph:409:ErrorFolderExists");
    fake.fail("ensure_folder Projects/2024", 1, taken);
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
    let mailbox = first(&db, job).await;
    assert_eq!(code(&mailbox), Some("graph:409:ErrorFolderExists"));
    assert_eq!(mailbox.current_folder, projects);

    // An error that is about no folder names none: the folders of the new mailbox cannot be read.
    db.store.rerun(db.me, job).await.unwrap();
    let unread = error(ErrorClass::Rejected, "graph:400:SomethingElse");
    fake.fail("list_folders at the destination", 1, unread);
    let asked = calls(&fake, "ensure_folder").len();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
    // The connector reads them for the first folder too, and nobody could tell the two refusals apart.
    assert_eq!(calls(&fake, "ensure_folder").len(), asked);
    let mailbox = first(&db, job).await;
    assert_eq!(code(&mailbox), Some("graph:400:SomethingElse"));
    assert_eq!(mailbox.current_folder, None);

    db.store.rerun(db.me, job).await.unwrap();
    let denied = error(ErrorClass::Fatal, "graph:403:ErrorAccessDenied");
    fake.fail("ensure_folder Projects/2024", 1, denied);
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
    assert_eq!(first(&db, job).await.current_folder, None);

    db.store.rerun(db.me, job).await.unwrap();
    let taken = error(ErrorClass::Rejected, "graph:409:ErrorFolderExists");
    fake.fail("ensure_folder Projects/2024", 1, taken);
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
    assert_eq!(first(&db, job).await.current_folder, projects);
    // "Delete my data" also means this name.
    db.store.delete_data(db.me, job).await.unwrap();
    assert_eq!(first(&db, job).await.current_folder, None);

    let (db, fake, job) = one_job([1]).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(first(&db, job).await.current_folder, None);
}

/// The run has nothing to make in the new mailbox, so an answer of it ends nothing.
#[tokio::test]
async fn a_mailbox_without_a_folder_in_scope_asks_nothing_of_the_new_one() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, INBOX, msgs([1]));
    let job = ready(&db, &[A]).await;
    let mut filter = scope(&[A]);
    filter.include = vec![FolderPath(vec!["Work".to_owned()])];
    db.store.set_scope(db.me, job, filter).await.unwrap();
    awaiting(&db, job, vec![]).await;
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    let unknown = error(ErrorClass::Fatal, "graph:404:ErrorItemNotFound");
    fake.fail("list_folders at the destination", FOREVER, unknown);
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(times(&fake, "list_folders at the destination"), 0);
}

/// A person looks for the folder in the new mailbox, so it has the name that it was to get there.
#[tokio::test]
async fn a_refused_folder_has_its_name_in_the_new_mailbox() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["Invoices"], msgs([1]));
    let job = ready(&db, &[A]).await;
    let (id, action) = ("1".to_owned(), RemediationAction::RenameFolder);
    let issue = Issue {
        id: id.clone(),
        issue_type: IssueType::FolderCollision,
        severity: Severity::Warning,
        path: FolderPath(vec!["Invoices".to_owned()]),
        mailbox_id: first(&db, job).await.id,
        count: Some(1),
        description: String::new(),
        recommended_action: action,
        options: vec![action],
    };
    awaiting(&db, job, vec![issue]).await;
    let bills = Resolution {
        issue_id: id,
        action,
        new_name: Some("Bills".to_owned()),
    };
    db.store.approve(db.me, job, 1, vec![bills]).await.unwrap();
    let taken = error(ErrorClass::Rejected, "graph:409:ErrorFolderExists");
    fake.fail("ensure_folder Bills", 1, taken);
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
    let bills = Some(FolderPath(vec!["Bills".to_owned()]));
    assert_eq!(first(&db, job).await.current_folder, bills);
}

/// The user deletes a folder at the destination while the copy step reads it: nothing in it is ours any more.
#[tokio::test]
async fn a_destination_folder_that_vanishes_during_the_copy_is_empty() {
    // The own folder of the copy, and one that is read for moved mail.
    for folder in ["Inbox", "Projects"] {
        let (db, fake, job) = one_job(1..=2).await;
        fake.put(NEW, &[folder], msgs([9]));
        let gone = error(ErrorClass::Gone, "graph:404:ErrorItemNotFound");
        let call = format!("list_entries {folder}");
        fake.fail(&call, 1, gone);
        let status = run_to_end(&db, &fake, job).await;
        assert_eq!(status, JobStatus::Completed, "{folder}");
        assert_eq!(first(&db, job).await.counts, counts(2, 2, 0, 0));
        let journal = fake.journal();
        let at = |name: &str| journal.iter().position(|call| call == name);
        assert!(at(&call) < at("write 1"), "{journal:?}");
    }
}

#[tokio::test]
async fn two_folders_with_one_path_stop_the_mailbox() {
    let (db, fake, job) = one_job([1]).await;
    fake.put_twin(OLD, INBOX, msgs([2]));
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
    let mailbox = first(&db, job).await;
    assert_eq!(mailbox.status, MailboxStatus::Failed);
    assert_eq!(code(&mailbox), Some("engine:folder-plan-failed"));
    assert_eq!(calls(&fake, "ensure_folder"), [""; 0]);
    assert_eq!(calls(&fake, "write"), [""; 0]);
}

#[tokio::test]
async fn a_panic_fails_one_message() {
    for call in ["open Inbox 3", "write 3"] {
        let (db, fake, job) = one_job(1..=5).await;
        fake.crash(call);
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
        let mailbox = first(&db, job).await;
        assert_eq!(mailbox.status, MailboxStatus::Partial, "{call}");
        assert_eq!(mailbox.counts, counts(5, 4, 0, 1), "{call}");
        assert_eq!(row(&db, job, 3).await, "Failed engine:message-crashed");
        assert_eq!(fake.sign_ins().len(), 1, "{call}");
    }
}

#[tokio::test]
async fn a_message_over_the_limit_is_not_opened() {
    let (db, fake) = (db().await, Fake::new());
    let mut messages = msgs(1..=3);
    messages[1].size = Some(157_286_401);
    messages[2].size = Some(157_286_400);
    fake.put(OLD, INBOX, messages);
    let job = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    assert_eq!(row(&db, job, 2).await, "Failed graph:too-large");
    assert_eq!(times(&fake, "open Inbox 2"), 0);
    assert_eq!(fake.mail_in(NEW, INBOX), ids([1, 3]));
}

#[tokio::test]
async fn a_dead_run_of_another_job_does_not_block_run_job() {
    let (db, fake, one) = one_job(1..=3).await;
    let two = approved(&db, &[A]).await;
    let dead = queue::claim(&db.pool, "dead", ms(100), Some(one)).await;
    assert!(dead.unwrap().is_some());
    let run = engine(&db, &fake).run_job(two, CancellationToken::new());
    let end = timeout(ms(15_000), run).await;
    assert_eq!(end.unwrap().unwrap(), JobStatus::Completed);
    assert_eq!(fake.mail_in(NEW, INBOX), ids(1..=3));
    assert_eq!(item(&db, one).await, "ready");
}

#[tokio::test]
async fn flags_and_labels_reach_the_destination() {
    let (db, fake) = (db().await, Fake::new());
    let flags = Flags {
        seen: true,
        flagged: true,
        ..Flags::default()
    };
    let labels = vec!["Blue".to_owned()];
    let second = Msg {
        flags,
        labels: labels.clone(),
        ..msg(2)
    };
    fake.put(OLD, INBOX, vec![msg(1), second]);
    let job = approved(&db, &[A]).await;
    let block = fake.block("write 1");
    let run = start(engine(&db, &fake));
    block.reached().await;
    db.store.pause(db.me, job).await.unwrap();
    sleep(ms(200)).await;
    drop(block);
    until("a held item", async || item(&db, job).await == "held").await;
    run.stop().await;
    assert_eq!(calls(&fake, "write"), ["write 1"]);
    db.store.resume(db.me, job).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    let expected = (msg(2).message_id.unwrap(), flags, labels);
    assert_eq!(fake.written()[1..], [expected]);
    let journal = fake.journal();
    let at = |name| journal.iter().position(|call| call == name).unwrap();
    let between = &journal[at("write 1")..at("write 2")];
    let listed = between.iter().any(|call| call.starts_with("list_messages"));
    assert!(!listed, "{between:?}");
}

#[tokio::test]
async fn a_mailbox_without_its_own_password_fails_alone() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(A.0, INBOX, msgs([1]));
    fake.put(B.0, INBOX, msgs([2]));
    let job = approved(&db, &[A, B]).await;
    let gone = sqlx::query("delete from credentials where job_id = $1 and mailbox_id is not null")
        .bind(job)
        .execute(&db.pool);
    assert_eq!(gone.await.unwrap().rows_affected(), 1);
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    let [a, b] = <[Mailbox; 2]>::try_from(mailboxes(&db, job).await).unwrap();
    assert_eq!(a.status, MailboxStatus::Completed);
    assert_eq!(b.status, MailboxStatus::Failed);
    assert_eq!(code(&b), Some("engine:secret-unreadable"));
    let signed_in: Vec<_> = fake.sign_ins().into_iter().map(|(who, _)| who).collect();
    assert_eq!(signed_in, [A.0]);
}

#[tokio::test]
async fn a_calendar_item_is_left_out() {
    let (db, fake, job) = one_job([1]).await;
    let kind = ItemKind::Calendar;
    fake.put(OLD, INBOX, vec![Msg { kind, ..msg(2) }]);
    let log = Log::default();
    let guard = log.catch();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    drop(guard);
    assert_eq!(first(&db, job).await.counts, counts(1, 1, 0, 0));
    let text = log.text();
    let lines: Vec<_> = text.lines().filter(|l| l.contains("left out")).collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert!(lines[0].contains("items=1"), "{}", lines[0]);
}

#[tokio::test]
async fn stop_returns_in_time_and_frees_the_lease() {
    let (db, fake, job) = one_job(1..=3).await;
    let block = fake.block("write 2");
    // Longer than the 4 s that a stop leaves for the last words: one that takes twice this time is cut off,
    // and the item stays leased. So the state tells it, and not a clock.
    let timing = Timing {
        shutdown: ms(5_000),
        ..FAST
    };
    let settings = EngineSettings::default();
    let run = start(engine_on(&db.store, &fake, settings, timing));
    block.reached().await;
    timeout(ms(20_000), run.stop()).await.unwrap();
    let work = "select state || ' ' || attempt from work where job_id = $1 and kind = 'mailbox'";
    assert_eq!(ask(&db, job, work).await, "ready 0");
    assert_eq!(row(&db, job, 2).await, "Writing");
    drop(block);
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(fake.mail_in(NEW, INBOX), ids(1..=3));
}

/// CORE-46, CORE-47: the worker that began it is gone, and the next one ends it.
#[tokio::test]
async fn a_second_claim_keeps_the_start_and_every_end_has_its_time() {
    for (fault, wanted) in [
        (None, MailboxStatus::Completed),
        (Some("write 2"), MailboxStatus::Partial),
    ] {
        let (db, fake, job) = one_job(1..=2).await;
        let begun = "update mailboxes set status = 'Running', started_at = '2026-01-01T00:00:00Z'
                     where job_id = $1 returning started_at";
        let begun: OffsetDateTime = sqlx::query_scalar(begun)
            .bind(job)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        if let Some(call) = fault {
            fake.fail(call, 1, error(ErrorClass::Rejected, "graph:400:bad"));
        }
        run_to_end(&db, &fake, job).await;
        let mailbox = first(&db, job).await;
        assert_eq!(mailbox.status, wanted);
        assert_eq!(mailbox.started_at, Some(begun), "{wanted:?}");
        assert!(mailbox.finished_at > Some(begun), "{wanted:?}");
    }
}
