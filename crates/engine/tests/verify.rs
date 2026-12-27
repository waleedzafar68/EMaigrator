//! The last step of a run: what the source and the destination hold now, read from both live mailboxes.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    sync::{
        Arc,
        mpsc::{Receiver, channel},
    },
    time::Duration,
};

use common::{
    Block, Db, FAST, Fake, Log, Msg, approved, awaiting, db, engine, engine_on, finished, msg,
    ready, run_to_end, scope,
};
use emaigrator_core::{
    EngineSettings, ErrorClass, ErrorCode, FolderPath, Issue, IssueType, ItemKind, JobStatus,
    MailError, MailboxStatus, RemediationAction, Severity,
};
use emaigrator_engine::{Mailbox, Resolution, StoreError, Timing};
use sqlx::AssertSqlSafe;
use tokio::{
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const OLD: &str = A.0;
const NEW: &str = A.1;
const INBOX: &[&str] = &["Inbox"];
const MISSING: Option<&str> = Some("engine:missing-at-destination");
const CHANGED: Option<&str> = Some("engine:source-changed");
const NOT_CHECKED: Option<&str> = Some("engine:not-checked");

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn error(class: ErrorClass, code: &str) -> MailError {
    let code = ErrorCode::new(code);
    MailError { class, code }
}

fn refused() -> MailError {
    error(ErrorClass::Rejected, "imap:command-no")
}

fn away() -> MailError {
    error(ErrorClass::Unavailable, "imap:connect-failed")
}

fn msgs(numbers: impl IntoIterator<Item = u32>) -> Vec<Msg> {
    numbers.into_iter().map(msg).collect()
}

/// Message n with the Message-ID of another one.
fn twin(n: u32, of: u32) -> Msg {
    let message_id = msg(of).message_id;
    Msg {
        message_id,
        ..msg(n)
    }
}

/// Mailbox `a` with these folders, and the approved job that copies it to `x`.
async fn job_with(folders: &[(&[&str], Vec<Msg>)]) -> (Db, Arc<Fake>, Uuid) {
    let (db, fake) = (db().await, Fake::new());
    for (folder, messages) in folders {
        fake.put(OLD, folder, messages.clone());
    }
    let job = approved(&db, &[A]).await;
    (db, fake, job)
}

/// `Inbox` with messages 1 to 10.
async fn ten() -> (Db, Arc<Fake>, Uuid) {
    job_with(&[(INBOX, msgs(1..=10))]).await
}

/// `ready`, then a scope with this change, then the approval.
async fn with_scope(db: &Db, change: impl FnOnce(&mut emaigrator_engine::Scope)) -> Uuid {
    let job = ready(db, &[A]).await;
    let mut wanted = scope(&[A]);
    change(&mut wanted);
    db.store.set_scope(db.me, job, wanted).await.unwrap();
    awaiting(db, job, vec![]).await;
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    job
}

/// `source_count`, `dest_found` and `dest_missing` of a source folder, when this run has counted it.
/// `none`: all three are null. `old`: the numbers of an earlier run.
async fn row(db: &Db, job: Uuid, folder: &[&str]) -> String {
    let query = "select case when f.verified_run = j.run_no
                             then concat_ws(' ', source_count, dest_found, dest_missing)
                             when coalesce(source_count, dest_found, dest_missing) is null then 'none'
                             else 'old' end
                 from folders f join mailboxes m on m.id = f.mailbox_id join jobs j on j.id = m.job_id
                 where j.id = $1 and f.source_path = $2";
    let path = sqlx::types::JsonValue::from(folder);
    let row = sqlx::query_scalar::<_, String>(query).bind(job).bind(path);
    row.fetch_one(&db.pool).await.unwrap()
}

async fn mailbox(db: &Db, job: Uuid) -> Mailbox {
    db.store.mailboxes(db.me, job).await.unwrap().remove(0)
}

fn code(mailbox: &Mailbox) -> Option<&str> {
    mailbox.error_code.as_ref().map(ErrorCode::as_str)
}

/// The end of a run with one mailbox: job and mailbox end alike, with this code.
async fn ends(db: &Db, fake: &Arc<Fake>, job: Uuid, how: JobStatus, why: Option<&str>) {
    let status = run_to_end(db, fake, job).await;
    let mailbox = mailbox(db, job).await;
    assert_eq!((status, code(&mailbox)), (how, why));
    assert_eq!(format!("{:?}", mailbox.status), format!("{how:?}"));
}

async fn rerun(db: &Db, job: Uuid) {
    db.store.rerun(db.me, job).await.unwrap();
}

/// How often this one call was made.
fn times(fake: &Fake, name: &str) -> usize {
    fake.journal().iter().filter(|call| *call == name).count()
}

/// One text about the job: `$1` is its id.
async fn ask(db: &Db, job: Uuid, query: &str) -> String {
    let text = sqlx::query_scalar::<_, Option<String>>(AssertSqlSafe(query.to_owned()));
    let text = text.bind(job).fetch_one(&db.pool);
    text.await.unwrap().unwrap_or_default()
}

/// The state of the only work item of kind `mailbox`.
async fn item(db: &Db, job: Uuid) -> String {
    let state = "select state from work where job_id = $1 and kind = 'mailbox'";
    ask(db, job, state).await
}

/// Status and code of the ledger rows of a folder, each kind once.
async fn rows(db: &Db, job: Uuid, folder: &str) -> String {
    let query = format!(
        "select string_agg(distinct concat_ws(' ', l.status, l.error_code), ', ')
         from ledger l join folders f on f.id = l.folder_id join mailboxes m on m.id = l.mailbox_id
         where m.job_id = $1 and f.source_path = '[\"{folder}\"]'"
    );
    ask(db, job, &query).await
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

/// An engine at work until `stop`.
struct Running {
    stop: CancellationToken,
    run: JoinHandle<Result<(), StoreError>>,
}

fn start(db: &Db, fake: &Arc<Fake>) -> Running {
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine(db, fake).run(stop.clone()));
    Running { stop, run }
}

impl Running {
    async fn stop(self) {
        self.stop.cancel();
        self.run.await.unwrap().unwrap();
    }

    async fn end(self, db: &Db, job: Uuid) -> JobStatus {
        let status = finished(db, job).await;
        self.stop().await;
        status
    }
}

/// Holds `call` from the last write on, so only the check meets it.
fn hold_after(fake: &Fake, writes: usize, call: &'static str) -> Receiver<Block> {
    let (give, block) = channel();
    fake.after_writes(writes, move |fake| give.send(fake.block(call)).unwrap());
    block
}

/// Waits until the check has made the call that `hold_after` holds.
async fn held(block: &Receiver<Block>) -> Block {
    let mut found = None;
    for _ in 0..1_000 {
        found = block.try_recv().ok();
        if found.is_some() {
            break;
        }
        sleep(ms(10)).await;
    }
    let block = found.unwrap();
    block.reached().await;
    block
}

// ---------- what matched means: the table of the task ----------

#[tokio::test]
async fn a_run_without_a_change_counts_every_message_at_both_ends() {
    let (db, fake, job) = job_with(&[(INBOX, msgs(1..=10)), (&["Empty"], vec![])]).await;
    for skipped in [0, 10] {
        ends(&db, &fake, job, JobStatus::Completed, None).await;
        assert_eq!(row(&db, job, INBOX).await, "10 10 0");
        assert_eq!(row(&db, job, &["Empty"]).await, "0 0 0");
        assert_eq!(mailbox(&db, job).await.counts.skipped, skipped);
        rerun(&db, job).await;
    }
}

#[tokio::test]
async fn a_message_that_failed_is_neither_found_nor_missing() {
    for call in ["write 7", "open Inbox 7", "list_messages Inbox 7"] {
        let (db, fake, job) = ten().await;
        fake.fail(call, 1, error(ErrorClass::Rejected, "imap:bad-body"));
        ends(&db, &fake, job, JobStatus::Partial, None).await;
        assert_eq!(row(&db, job, INBOX).await, "10 9 0", "{call}");
    }
}

#[tokio::test]
async fn a_message_that_vanished_before_its_copy_is_no_fault() {
    let (db, fake, job) = ten().await;
    fake.after_writes(3, |fake| fake.remove(OLD, INBOX, 10));
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, INBOX).await, "9 9 0");
    let counts = mailbox(&db, job).await.counts;
    assert_eq!((counts.total, counts.migrated, counts.skipped), (9, 9, 0));
}

#[tokio::test]
async fn g55_deleted_at_the_destination_is_counted_missing() {
    for (new, numbers) in [(false, "10 9 1"), (true, "11 9 1")] {
        let (db, fake, job) = ten().await;
        fake.after_writes(10, move |fake| {
            fake.remove(NEW, INBOX, 1);
            if new {
                fake.put(OLD, INBOX, msgs([11]));
            }
        });
        ends(&db, &fake, job, JobStatus::Partial, MISSING).await;
        assert_eq!(row(&db, job, INBOX).await, numbers);
    }
}

#[tokio::test]
async fn g55_equal_numbers_do_not_hide_new_mail() {
    let (db, fake, job) = ten().await;
    fake.after_writes(10, |fake| {
        fake.remove(OLD, INBOX, 1);
        fake.put(OLD, INBOX, msgs([11]));
    });
    ends(&db, &fake, job, JobStatus::Completed, CHANGED).await;
    assert_eq!(row(&db, job, INBOX).await, "10 10 0");
    let arrived = fake.mail_in(NEW, INBOX);
    assert_eq!(arrived.len(), 10);
    assert!(!arrived.contains(&"m11@example.com".to_owned()));
}

#[tokio::test]
async fn g55_moved_by_the_user_is_still_found() {
    let (db, fake, job) = ten().await;
    fake.after_writes(10, |fake| fake.move_to(NEW, INBOX, 1, &["Projects"]));
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, INBOX).await, "10 10 0");

    // Into a folder whose number of messages nobody knows.
    let (db, fake, job) = ten().await;
    fake.after_writes(10, |fake| {
        fake.move_to(NEW, INBOX, 1, &["Projects"]);
        fake.hide_count(NEW, &["Projects"]);
    });
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, INBOX).await, "10 10 0");

    // From two folders into one.
    let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=2)), (&["B"], msgs(3..=4))];
    let (db, fake, job) = job_with(folders).await;
    fake.after_writes(4, |fake| {
        fake.move_to(NEW, &["A"], 1, &["Projects"]);
        fake.move_to(NEW, &["B"], 3, &["Projects"]);
    });
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, &["A"]).await, "2 2 0");
    assert_eq!(row(&db, job, &["B"]).await, "2 2 0");

    // `Trash` had no mail when the run began.
    let (db, fake, job) = ten().await;
    fake.put(NEW, &["Trash"], vec![]);
    fake.after_writes(10, |fake| fake.move_to(NEW, INBOX, 1, &["Trash"]));
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, INBOX).await, "10 10 0");

    let (db, fake, job) = ten().await;
    fake.after_writes(10, |fake| {
        fake.move_to(NEW, INBOX, 1, &["Projects"]);
        fake.move_to(NEW, INBOX, 2, &["Drafts"]);
    });
    ends(&db, &fake, job, JobStatus::Partial, MISSING).await;
    assert_eq!(row(&db, job, INBOX).await, "10 9 1");
}

#[tokio::test]
async fn g55_mail_deleted_at_the_source_is_not_a_fault() {
    let (db, fake, job) = ten().await;
    fake.after_writes(10, |fake| fake.remove(OLD, INBOX, 1));
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, INBOX).await, "9 10 0");
}

#[tokio::test]
async fn gone_at_both_ends_is_not_missing() {
    let (db, fake, job) = ten().await;
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    fake.remove(OLD, INBOX, 1);
    fake.remove(NEW, INBOX, 1);
    rerun(&db, job).await;
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, INBOX).await, "9 9 0");
}

// ---------- folders at the source ----------

#[tokio::test]
async fn a_folder_that_cannot_be_selected_is_verified_as_empty() {
    let (db, fake) = (db().await, Fake::new());
    fake.cannot_select(OLD, &["Projects"]);
    fake.put(OLD, &["Projects", "2026"], msgs(1..=3));
    let job = approved(&db, &[A]).await;
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, &["Projects"]).await, "0 0 0");
    assert_eq!(row(&db, job, &["Projects", "2026"]).await, "3 3 0");
    assert_eq!(times(&fake, "list_messages Projects"), 0);
}

#[tokio::test]
async fn g55_a_new_folder_at_the_source_is_noticed() {
    let (db, fake, job) = ten().await;
    fake.after_writes(10, |fake| fake.put(OLD, &["Later"], msgs([11])));
    ends(&db, &fake, job, JobStatus::Completed, CHANGED).await;
    assert_eq!(row(&db, job, INBOX).await, "10 10 0");

    // The server does not say how many messages it holds.
    let (db, fake, job) = ten().await;
    fake.after_writes(10, |fake| {
        fake.put(OLD, &["Later"], msgs([11]));
        fake.hide_count(OLD, &["Later"]);
    });
    ends(&db, &fake, job, JobStatus::Completed, CHANGED).await;

    let (db, fake) = (common::db().await, Fake::new());
    fake.put(OLD, INBOX, msgs(1..=10));
    let later = FolderPath(vec!["later".to_owned()]);
    let job = with_scope(&db, |scope| scope.exclude = vec![later]).await;
    fake.after_writes(10, |fake| fake.put(OLD, &["Later"], msgs([11])));
    ends(&db, &fake, job, JobStatus::Completed, None).await;
}

#[tokio::test]
async fn a_new_folder_without_mail_for_the_job_is_no_change() {
    let (db, fake, job) = ten().await;
    fake.after_writes(10, |fake| {
        fake.put(OLD, &["Nothing"], vec![]);
        fake.cannot_select(OLD, &["Parent"]);
        let kind = ItemKind::Calendar;
        fake.put(OLD, &["Dates"], vec![Msg { kind, ..msg(11) }]);
    });
    ends(&db, &fake, job, JobStatus::Completed, None).await;

    // Nobody knows what it holds, so nobody may call the mailbox complete.
    let (db, fake, job) = ten().await;
    fake.after_writes(10, |fake| {
        fake.put(OLD, &["Closed"], msgs([11]));
        fake.fail("list_messages Closed", 1, refused());
    });
    ends(&db, &fake, job, JobStatus::Completed, CHANGED).await;
}

#[tokio::test]
async fn a_folder_that_the_source_has_no_more_is_counted_too() {
    // It goes during the run, before the next one, or while the check reads it.
    let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=5))];
    let (db, fake, job) = job_with(folders).await;
    fake.after_writes(5, |fake| fake.remove_folder(OLD, &["B"]));
    for _ in 0..2 {
        ends(&db, &fake, job, JobStatus::Completed, None).await;
        assert_eq!(row(&db, job, &["A"]).await, "3 3 0");
        assert_eq!(row(&db, job, &["B"]).await, "0 2 0");
        rerun(&db, job).await;
    }

    let (db, fake, job) = job_with(folders).await;
    let block = hold_after(&fake, 5, "list_messages B");
    let run = start(&db, &fake);
    let block = held(&block).await;
    fake.remove_folder(OLD, &["B"]);
    drop(block);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    // It was in the list a moment ago, so its mail may be somewhere else now.
    assert_eq!(code(&mailbox(&db, job).await), CHANGED);
    assert_eq!(row(&db, job, &["B"]).await, "0 2 0");

    // Page 1 came, and before page 2 the folder was gone with all that it held.
    let (db, fake, job) = job_with(folders).await;
    fake.after_writes(5, |fake| {
        let gone = error(ErrorClass::Gone, "imap:folder-not-found");
        fake.fail("list_messages B before 5", usize::MAX, gone);
        fake.remove(NEW, &["B"], 4);
    });
    ends(&db, &fake, job, JobStatus::Completed, CHANGED).await;
    assert_eq!(row(&db, job, &["B"]).await, "0 1 0");
}

#[tokio::test]
async fn a_source_folder_that_is_renamed_during_the_check_is_a_change() {
    let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=5))];
    for lost in [true, false] {
        let (db, fake, job) = job_with(folders).await;
        let block = hold_after(&fake, 5, "list_messages B");
        let run = start(&db, &fake);
        let block = held(&block).await;
        for n in 4..=5 {
            fake.move_to(OLD, &["B"], n, &["B of 2026"]);
        }
        fake.remove_folder(OLD, &["B"]);
        if lost {
            fake.remove(NEW, &["B"], 4);
        } else {
            fake.put(OLD, &["B of 2026"], msgs([6]));
        }
        drop(block);
        assert_eq!(run.end(&db, job).await, JobStatus::Completed);
        assert_eq!(code(&mailbox(&db, job).await), CHANGED, "{lost}");
        let numbers = if lost { "0 1 0" } else { "0 2 0" };
        assert_eq!(row(&db, job, &["B"]).await, numbers);
    }

    // One that came after the listing, and so has no row.
    let (db, fake, job) = ten().await;
    fake.after_writes(10, |fake| fake.put(OLD, &["Later"], msgs([11])));
    let block = hold_after(&fake, 10, "list_messages Later");
    let run = start(&db, &fake);
    let block = held(&block).await;
    fake.move_to(OLD, &["Later"], 11, &["Later still"]);
    fake.remove_folder(OLD, &["Later"]);
    drop(block);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    assert_eq!(code(&mailbox(&db, job).await), CHANGED);
}

#[tokio::test]
async fn g55_a_broken_listing_stores_no_count() {
    let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=5))];
    let (db, fake, job) = job_with(folders).await;
    fake.after_writes(5, |fake| fake.fail("list_messages B", 1, away()));
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, &["A"]).await, "3 3 0");
    assert_eq!(row(&db, job, &["B"]).await, "2 2 0");
    assert_eq!(times(&fake, "list_messages A"), 2);
    assert_eq!(times(&fake, "list_messages B"), 3);

    for broken in [
        "list_messages B",
        "list_messages B before 5",
        "list_entries B",
    ] {
        let (db, fake, job) = job_with(folders).await;
        fake.after_writes(5, move |fake| fake.fail(broken, 1_000, away()));
        let last = sqlx::query("update work set max_attempts = 2 where job_id = $1");
        last.bind(job).execute(&db.pool).await.unwrap();
        let unreachable = Some("engine:unreachable");
        ends(&db, &fake, job, JobStatus::Failed, unreachable).await;
        assert_eq!(row(&db, job, &["A"]).await, "3 3 0", "{broken}");
        assert_eq!(row(&db, job, &["B"]).await, "none", "{broken}");
    }
}

#[tokio::test]
async fn a_refused_folder_is_left_out_of_the_check() {
    let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=5))];
    let no = Some("imap:command-no");
    for lost in [false, true] {
        let (db, fake, job) = job_with(folders).await;
        fake.fail("list_messages B", 1, refused());
        if lost {
            fake.after_writes(3, |fake| fake.remove(NEW, &["A"], 1));
        }
        ends(&db, &fake, job, JobStatus::Partial, no).await;
        let numbers = if lost { "3 2 1" } else { "3 3 0" };
        assert_eq!(row(&db, job, &["A"]).await, numbers);
        assert_eq!(row(&db, job, &["B"]).await, "none");
        assert_eq!(times(&fake, "list_messages B"), 1);
    }

    // The claim that ends the run is not the one that was refused.
    let (db, fake, job) = job_with(folders).await;
    fake.fail("list_messages B", 1, refused());
    fake.after_writes(3, |fake| fake.fail("list_messages A", 1, away()));
    ends(&db, &fake, job, JobStatus::Partial, no).await;
    assert_eq!(row(&db, job, &["A"]).await, "3 3 0");
    assert_eq!(row(&db, job, &["B"]).await, "none");

    // Only the check is refused, once in the middle of the folder.
    for call in ["list_messages B", "list_messages B before 5"] {
        let (db, fake, job) = job_with(folders).await;
        fake.after_writes(5, move |fake| fake.fail(call, 1, refused()));
        ends(&db, &fake, job, JobStatus::Partial, no).await;
        assert_eq!(row(&db, job, &["A"]).await, "3 3 0");
        assert_eq!(row(&db, job, &["B"]).await, "none");
        let why = "select f.error_code from folders f join mailboxes m on m.id = f.mailbox_id
                   where m.job_id = $1 and f.source_path = '[\"B\"]'";
        assert_eq!(ask(&db, job, why).await, "imap:command-no");
        assert_eq!(rows(&db, job, "B").await, "Migrated");
        // The next run counts it again.
        rerun(&db, job).await;
        ends(&db, &fake, job, JobStatus::Completed, None).await;
        assert_eq!(row(&db, job, &["B"]).await, "2 2 0");
    }
}

// ---------- which messages count ----------

#[tokio::test]
async fn verify_counts_only_what_the_run_may_copy() {
    let (db, fake) = (db().await, Fake::new());
    let since = msg(0).received;
    let received = since - time::Duration::SECOND;
    let kind = ItemKind::Calendar;
    let others = [Msg { received, ..msg(4) }, Msg { kind, ..msg(5) }];
    fake.put(OLD, INBOX, [msgs(1..=3), others.to_vec()].concat());
    let job = with_scope(&db, |scope| scope.since = Some(since)).await;
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, INBOX).await, "3 3 0");
    let queries = fake.queries();
    assert_eq!(queries.len(), 2);
    assert_eq!(queries[0], queries[1]);
}

#[tokio::test]
async fn equal_messages_are_counted_one_by_one() {
    // The same Message-ID, and none at all: then the fields make the key.
    let bare = |n| Msg {
        message_id: None,
        received: msg(3).received,
        subject: "same".to_owned(),
        ..msg(n)
    };
    for pair in [[msg(1), twin(2, 1)], [bare(1), bare(2)]] {
        for (lost, numbers) in [(None, "2 2 0"), (Some(1), "2 1 1"), (Some(2), "2 1 1")] {
            let (db, fake, job) = job_with(&[(INBOX, pair.to_vec())]).await;
            let (how, why) = if let Some(n) = lost {
                fake.after_writes(2, move |fake| fake.remove(NEW, INBOX, n));
                (JobStatus::Partial, MISSING)
            } else {
                (JobStatus::Completed, None)
            };
            ends(&db, &fake, job, how, why).await;
            assert_eq!(row(&db, job, INBOX).await, numbers, "{lost:?}");
        }
    }
}

#[tokio::test]
async fn an_equal_message_that_arrives_late_is_new_mail() {
    let (db, fake, job) = job_with(&[(INBOX, msgs([1]))]).await;
    fake.after_writes(1, |fake| fake.put(OLD, INBOX, vec![twin(2, 1)]));
    ends(&db, &fake, job, JobStatus::Completed, CHANGED).await;
    assert_eq!(row(&db, job, INBOX).await, "2 1 0");
}

#[tokio::test]
async fn a_message_that_a_listing_gives_twice_counts_once() {
    let (db, fake, job) = job_with(&[(INBOX, [msgs(1..=3), msgs([2])].concat())]).await;
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, INBOX).await, "3 3 0");
}

#[tokio::test]
async fn one_folder_for_two_never_answers_for_the_other() {
    for lost in [false, true] {
        let (db, fake) = (db().await, Fake::new());
        // The same message in both, and one that only the second has.
        fake.put(OLD, &["A:B"], msgs([1]));
        fake.put(OLD, &["A?B"], vec![twin(2, 1), msg(3)]);
        let job = ready(&db, &[A]).await;
        let mailbox_id = mailbox(&db, job).await.id;
        let (clean, merge) = (
            RemediationAction::SanitizeFolderName,
            RemediationAction::MergeFolder,
        );
        let asked = [
            ("1", "A:B", clean),
            ("2", "A?B", clean),
            ("3", "A?B", merge),
        ];
        let issues = asked.map(|(id, folder, action)| Issue {
            id: id.to_owned(),
            issue_type: IssueType::FolderCollision,
            severity: Severity::Warning,
            path: FolderPath(vec![folder.to_owned()]),
            mailbox_id,
            count: Some(1),
            description: String::new(),
            recommended_action: action,
            options: vec![action],
        });
        awaiting(&db, job, issues.to_vec()).await;
        let answers = asked.map(|(id, _, action)| Resolution {
            issue_id: id.to_owned(),
            action,
            new_name: None,
        });
        let approved = db.store.approve(db.me, job, 1, answers.to_vec()).await;
        approved.unwrap();
        if lost {
            // The Message-ID is still there, with the key of the other folder.
            fake.after_writes(3, |fake| fake.remove(NEW, &["A_B"], 1));
        }
        let (how, why) = if lost {
            (JobStatus::Partial, MISSING)
        } else {
            (JobStatus::Completed, None)
        };
        ends(&db, &fake, job, how, why).await;
        let first = if lost { "1 0 1" } else { "1 1 0" };
        assert_eq!(row(&db, job, &["A:B"]).await, first);
        assert_eq!(row(&db, job, &["A?B"]).await, "2 2 0");
    }
}

#[tokio::test]
async fn a_source_with_new_references_is_never_called_unchanged() {
    for (lost, numbers) in [(false, "10 10 0"), (true, "10 9 0")] {
        let (db, fake, job) = ten().await;
        fake.after_writes(10, move |fake| {
            for n in 1..=10 {
                fake.remove(OLD, INBOX, n);
                fake.put(OLD, INBOX, vec![twin(n + 100, n)]);
            }
            if lost {
                fake.remove(NEW, INBOX, 1);
            }
        });
        ends(&db, &fake, job, JobStatus::Completed, CHANGED).await;
        assert_eq!(row(&db, job, INBOX).await, numbers);
    }
}

/// The copy did not find it, so its row says that the user deleted it. But the folder goes on showing it. When the
/// mailbox does not give it at the second try either, the user must hear of it before the old mailbox is deleted.
#[tokio::test]
async fn a_message_that_the_source_shows_and_does_not_give_has_failed() {
    let gone = || error(ErrorClass::Gone, "graph:404:ErrorItemNotFound");
    let status = "select l.status || ' ' || coalesce(l.error_code, '-') from ledger l
                  join mailboxes m on m.id = l.mailbox_id where m.job_id = $1 and l.source_ref = '7'";
    let totals =
        "select concat_ws(' ', total, migrated, skipped, failed) from mailboxes where job_id = $1";
    for range in [false, true] {
        for second in [gone(), error(ErrorClass::Rejected, "graph:400:x")] {
            let (db, fake) = (db().await, Fake::new());
            fake.put(OLD, INBOX, msgs(1..=10));
            let since = range.then(|| msg(0).received);
            let job = with_scope(&db, |scope| scope.since = since).await;
            let what = format!("{second:?}, range {range}");
            fake.fail("open Inbox 7", 1, gone());
            fake.then_fail("open Inbox 7", usize::MAX, second.clone());
            ends(&db, &fake, job, JobStatus::Partial, None).await;
            assert_eq!(row(&db, job, INBOX).await, "10 9 0", "{what}");
            let failed = format!("Failed {}", second.code);
            assert_eq!(ask(&db, job, status).await, failed, "{what}");
            assert_eq!(ask(&db, job, totals).await, "10 9 0 1", "{what}");
            assert_eq!(times(&fake, "open Inbox 7"), 2, "{what}");
            // The next run finds it.
            fake.fail("open Inbox 7", 0, gone());
            rerun(&db, job).await;
            ends(&db, &fake, job, JobStatus::Completed, None).await;
            assert_eq!(row(&db, job, INBOX).await, "10 10 0", "{what}");
            assert_eq!(ask(&db, job, status).await, "Migrated -", "{what}");
        }
    }
}

/// The user deleted it, so the folder shows it no more and nobody asks for it again.
#[tokio::test]
async fn a_message_that_is_deleted_before_its_copy_is_in_no_count() {
    let (db, fake, job) = ten().await;
    fake.after_writes(3, |fake| fake.remove(OLD, INBOX, 10));
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, INBOX).await, "9 9 0");
    assert_eq!(times(&fake, "open Inbox 10"), 1);
}

/// The second try ends like the first one of any other message: a server that is away for a moment blames none, and one
/// message never holds the check up for good.
#[tokio::test]
async fn the_second_try_of_a_message_has_the_patience_of_a_copy() {
    let gone = error(ErrorClass::Gone, "graph:404:ErrorItemNotFound");
    let busy = ErrorClass::Transient { retry_after: None };
    let busy = error(busy, "graph:503:serviceUnavailable");
    for (faults, how, why, tries) in [
        (3, JobStatus::Completed, CHANGED, 5),
        (usize::MAX, JobStatus::Partial, None, 5),
    ] {
        let (db, fake, job) = ten().await;
        fake.fail("open Inbox 7", 1, gone.clone());
        fake.then_fail("open Inbox 7", faults, busy.clone());
        ends(&db, &fake, job, how, why).await;
        assert_eq!(times(&fake, "open Inbox 7"), tries, "{faults}");
    }
    // Nobody is there: the check begins again in the next claim.
    let (db, fake, job) = ten().await;
    fake.fail("open Inbox 7", 1, gone.clone());
    fake.then_fail("open Inbox 7", 1, away());
    fake.then_fail("open Inbox 7", 1, gone);
    ends(&db, &fake, job, JobStatus::Partial, None).await;
    assert_eq!(times(&fake, "open Inbox 7"), 3);
}

#[tokio::test]
async fn a_message_that_was_gone_and_is_back_is_new_mail() {
    let (db, fake, job) = ten().await;
    let gone = error(ErrorClass::Gone, "imap:message-gone");
    fake.fail("open Inbox 7", 1, gone);
    ends(&db, &fake, job, JobStatus::Completed, CHANGED).await;
    assert_eq!(row(&db, job, INBOX).await, "10 9 0");
}

#[tokio::test]
async fn a_message_that_cannot_be_read_any_more_is_still_at_the_source() {
    // With a date range the check lists the messages, and without one only their references.
    for (lost, range, numbers) in [
        (false, false, "10 10 0"),
        (true, false, "10 9 1"),
        (false, true, "10 10 0"),
        (true, true, "10 9 1"),
    ] {
        let (db, fake) = (db().await, Fake::new());
        fake.put(OLD, INBOX, msgs(1..=10));
        let since = range.then(|| msg(0).received);
        let job = with_scope(&db, |scope| scope.since = since).await;
        fake.after_writes(10, move |fake| {
            let broken = error(ErrorClass::Rejected, "imap:bad-body");
            fake.fail("list_messages Inbox 1", 1, broken);
            if lost {
                fake.remove(NEW, INBOX, 1);
            }
        });
        let (how, why) = if lost {
            (JobStatus::Partial, MISSING)
        } else {
            (JobStatus::Completed, None)
        };
        ends(&db, &fake, job, how, why).await;
        assert_eq!(row(&db, job, INBOX).await, numbers, "{lost} {range}");
    }
}

/// Another tool made the copy, so only its id tells that it is ours.
#[tokio::test]
async fn a_copy_without_a_key_is_found_by_its_id() {
    // `put` gives no key. Ten messages of the source came before.
    let own = "put-11";
    for (id, folder, status, numbers) in [
        (own, INBOX, JobStatus::Completed, "10 10 0"),
        (own, &["Projects"], JobStatus::Completed, "10 10 0"),
        ("another", INBOX, JobStatus::Partial, "10 9 1"),
    ] {
        let (db, fake, job) = ten().await;
        ends(&db, &fake, job, JobStatus::Completed, None).await;
        fake.remove(NEW, INBOX, 1);
        fake.put(NEW, folder, msgs([1]));
        let held = "update ledger set dest_id = $1 where source_ref = '1'";
        let held = sqlx::query(held).bind(id).execute(&db.pool);
        assert_eq!(held.await.unwrap().rows_affected(), 1);
        rerun(&db, job).await;
        assert_eq!(run_to_end(&db, &fake, job).await, status);
        assert_eq!(row(&db, job, INBOX).await, numbers, "{id} {folder:?}");
    }
}

// ---------- folders at the destination ----------

#[tokio::test]
async fn a_folder_that_the_user_renamed_or_deleted_is_not_made_again() {
    // In the claim that copied, and in one that finds nothing to copy.
    for later in [false, true] {
        for deleted in [false, true] {
            let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=2)), (&["B"], msgs(3..=4))];
            let (db, fake, job) = job_with(folders).await;
            let change = move |fake: &Fake| {
                if !deleted {
                    fake.move_to(NEW, &["B"], 3, &["B of 2026"]);
                    fake.move_to(NEW, &["B"], 4, &["B of 2026"]);
                }
                fake.remove_folder(NEW, &["B"]);
            };
            fake.after_writes(4, move |fake| {
                if later {
                    fake.fail("list_messages A", 1, away());
                }
                change(fake);
            });
            let (how, why, numbers) = if deleted {
                (JobStatus::Partial, MISSING, "2 0 2")
            } else {
                (JobStatus::Completed, None, "2 2 0")
            };
            ends(&db, &fake, job, how, why).await;
            assert_eq!(row(&db, job, &["A"]).await, "2 2 0");
            assert_eq!(row(&db, job, &["B"]).await, numbers, "{later}");
            assert_eq!(times(&fake, "ensure_folder B"), 1, "{later}");
        }
    }
}

/// A mailbox shows its standard folders in the language of its owner, and nobody looks into the drafts for moved mail.
#[tokio::test]
async fn drafts_with_another_name_are_still_the_drafts() {
    let (db, fake, job) = job_with(&[(&["Drafts"], msgs(1..=2))]).await;
    fake.after_writes(2, |fake| {
        for n in 1..=2 {
            fake.move_to(NEW, &["Drafts"], n, &["Entwürfe"]);
        }
        fake.remove_folder(NEW, &["Drafts"]);
        // The next claim has nothing to copy, so it asks for no folder by its name.
        fake.fail("list_messages Drafts", 1, away());
    });
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, &["Drafts"]).await, "2 2 0");
}

/// Page 1 came, and before page 2 the folder was gone. Its mail may be under another name now.
#[tokio::test]
async fn a_folder_that_vanishes_during_its_listing_is_not_checked() {
    let (db, fake, job) = ten().await;
    fake.after_writes(10, |fake| {
        let gone = error(ErrorClass::Gone, "graph:404:ErrorItemNotFound");
        fake.fail("end of list_entries Inbox", usize::MAX, gone);
    });
    ends(&db, &fake, job, JobStatus::Partial, NOT_CHECKED).await;
    assert_eq!(row(&db, job, INBOX).await, "none");
}

/// A destination folder that refuses its listing says nothing about the others.
#[tokio::test]
async fn a_destination_folder_that_refuses_its_listing_is_passed_over() {
    let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=5))];
    let refusals = [
        error(ErrorClass::Rejected, "graph:400:ErrorInvalidRequest"),
        error(ErrorClass::Fatal, "graph:403:ErrorAccessDenied"),
        error(ErrorClass::Gone, "graph:404:ErrorItemNotFound"),
    ];
    for refusal in refusals {
        let what = refusal.code.to_string();
        // The own folder, for good: its copies may be there or not.
        let (db, fake, job) = job_with(folders).await;
        let no = refusal.clone();
        fake.after_writes(5, |fake| fake.fail("list_entries A", usize::MAX, no));
        ends(&db, &fake, job, JobStatus::Partial, NOT_CHECKED).await;
        assert_eq!(row(&db, job, &["A"]).await, "none", "{what}");
        assert_eq!(row(&db, job, &["B"]).await, "2 2 0", "{what}");
        // It opens again.
        fake.fail("list_entries A", 0, refusal.clone());
        rerun(&db, job).await;
        ends(&db, &fake, job, JobStatus::Completed, None).await;
        assert_eq!(row(&db, job, &["A"]).await, "3 3 0", "{what}");

        // The own folder, once: the look for moved mail reads it again.
        let (db, fake, job) = job_with(folders).await;
        let no = refusal.clone();
        fake.after_writes(5, |fake| fake.fail("list_entries A", 1, no));
        ends(&db, &fake, job, JobStatus::Completed, None).await;
        assert_eq!(row(&db, job, &["A"]).await, "3 3 0", "{what}");

        // Another folder: a lost copy may be in it.
        for lost in [true, false] {
            let (db, fake, job) = job_with(folders).await;
            fake.put(NEW, &["Closed"], msgs([9]));
            let no = refusal.clone();
            fake.after_writes(5, move |fake| {
                fake.fail("list_entries Closed", usize::MAX, no);
                if lost {
                    fake.remove(NEW, &["A"], 1);
                }
            });
            let (how, why, numbers) = if lost {
                (JobStatus::Partial, NOT_CHECKED, "none")
            } else {
                (JobStatus::Completed, None, "3 3 0")
            };
            ends(&db, &fake, job, how, why).await;
            assert_eq!(row(&db, job, &["A"]).await, numbers, "{what}");
            assert_eq!(row(&db, job, &["B"]).await, "2 2 0", "{what}");
        }

        // Without the list of folders nobody can look anywhere.
        let (db, fake, job) = job_with(folders).await;
        let no = refusal.clone();
        fake.after_writes(5, |fake| {
            fake.remove(NEW, &["A"], 1);
            fake.fail("list_folders at the destination", 1, no);
        });
        ends(&db, &fake, job, JobStatus::Failed, Some(&what)).await;
    }
}

/// Nobody looks for moved mail in the drafts, so their refusal hides no copy of another folder.
#[tokio::test]
async fn a_missing_copy_goes_before_a_folder_that_is_not_checked() {
    let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["Drafts"], msgs(4..=5))];
    let (db, fake, job) = job_with(folders).await;
    fake.after_writes(5, |fake| {
        let no = error(ErrorClass::Fatal, "graph:403:ErrorAccessDenied");
        fake.fail("list_entries Drafts", usize::MAX, no);
        fake.remove(NEW, &["A"], 1);
    });
    ends(&db, &fake, job, JobStatus::Partial, MISSING).await;
    assert_eq!(row(&db, job, &["A"]).await, "3 2 1");
    assert_eq!(row(&db, job, &["Drafts"]).await, "none");
}

#[tokio::test]
async fn the_check_only_reads() {
    let (db, fake, job) = job_with(&[(&["A"], msgs(1..=2)), (&["B"], msgs(3..=4))]).await;
    fake.put(NEW, &["Empty"], vec![]);
    fake.after_writes(4, |fake| {
        fake.remove(NEW, &["A"], 1);
        fake.move_to(NEW, &["B"], 3, &["C"]);
        fake.put(OLD, &["Later"], msgs([5]));
    });
    ends(&db, &fake, job, JobStatus::Partial, MISSING).await;
    let journal = fake.journal();
    let last = journal.iter().position(|call| call == "write 4").unwrap();
    let reads = [
        "list_folders",
        "list_messages",
        "list_entries",
        "destination",
    ];
    for call in &journal[last + 1..] {
        assert!(reads.iter().any(|read| call.starts_with(read)), "{call}");
    }
    assert_eq!(fake.mail_in(NEW, &["A"]), ["m2@example.com"]);
    // It holds nothing, so nobody asks it.
    assert_eq!(times(&fake, "list_entries Empty"), 0);
}

/// Each folder is read at another moment, so one message can be in none of them.
#[tokio::test]
async fn mail_that_the_user_sorts_during_the_check_is_found() {
    let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=5))];
    let (db, fake, job) = job_with(folders).await;
    let block = hold_after(&fake, 5, "list_messages B");
    let run = start(&db, &fake);
    let block = held(&block).await;
    // `A` is read, `B` is not.
    fake.move_to(NEW, &["B"], 4, &["A"]);
    fake.move_to(NEW, &["B"], 5, &["New"]);
    drop(block);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    assert_eq!(code(&mailbox(&db, job).await), None);
    assert_eq!(row(&db, job, &["B"]).await, "2 2 0");
}

#[tokio::test]
async fn the_progress_names_the_folder_that_is_checked() {
    let (db, fake, job) = job_with(&[(&["A"], msgs(1..=2)), (&["B"], msgs(3..=4))]).await;
    let block = hold_after(&fake, 4, "list_messages A");
    let run = start(&db, &fake);
    let block = held(&block).await;
    // The copy ended with `B`.
    let folder = "select current_folder ->> 0 from mailboxes where job_id = $1";
    until("folder A", async || ask(&db, job, folder).await == "A").await;
    drop(block);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
}

/// A listing that breaks off begins again, and nothing of the first try is left in the numbers.
#[tokio::test]
async fn mail_that_comes_and_goes_during_a_listing_is_counted_once() {
    let (db, fake, job) = ten().await;
    let transient = ErrorClass::Transient {
        retry_after: Some(ms(200)),
    };
    fake.after_writes(10, move |fake| {
        fake.fail(
            "list_messages Inbox before 7",
            1,
            error(transient, "imap:x"),
        );
    });
    let run = start(&db, &fake);
    until("the first try", async || {
        times(&fake, "list_messages Inbox") == 2
    })
    .await;
    fake.remove(OLD, INBOX, 2);
    fake.put(OLD, INBOX, msgs([11]));
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    assert_eq!(code(&mailbox(&db, job).await), CHANGED);
    assert_eq!(row(&db, job, INBOX).await, "10 10 0");
}

// ---------- the step ends early ----------

#[tokio::test]
async fn pause_and_stop_end_the_check_and_the_next_claim_finishes_it() {
    for call in ["list_messages B", "list_entries B"] {
        for pause in [true, false] {
            let what = format!("{call}, pause {pause}");
            let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=5))];
            let (db, fake, job) = job_with(folders).await;
            let block = hold_after(&fake, 5, call);
            let run = start(&db, &fake);
            let block = held(&block).await;
            let state = if pause {
                db.store.pause(db.me, job).await.unwrap();
                "held"
            } else {
                run.stop.cancel();
                "ready"
            };
            until(&what, async || item(&db, job).await == state).await;
            assert!(!block.is_waiting(), "{what}");
            assert_eq!(row(&db, job, &["A"]).await, "3 3 0", "{what}");
            assert_eq!(row(&db, job, &["B"]).await, "none", "{what}");
            run.stop().await;
            drop(block);
            let asked = times(&fake, "list_messages A");
            if pause {
                db.store.resume(db.me, job).await.unwrap();
            }
            ends(&db, &fake, job, JobStatus::Completed, None).await;
            assert_eq!(row(&db, job, &["B"]).await, "2 2 0", "{what}");
            assert_eq!(times(&fake, "list_messages A"), asked, "{what}");
            assert_eq!(fake.written().len(), 5, "{what}");
        }
    }
}

/// The numbers of folder `A` are two hours old.
async fn age(db: &Db, job: Uuid) {
    let age = "update folders set verified_at = now() - interval '2 hours'
               where verified_run = 1 and source_path = '[\"A\"]'
               and mailbox_id = (select id from mailboxes where job_id = $1)";
    let aged = sqlx::query(age).bind(job).execute(&db.pool).await.unwrap();
    assert_eq!(aged.rows_affected(), 1);
}

#[tokio::test]
async fn numbers_older_than_an_hour_are_counted_again() {
    type Change = fn(&Fake);
    let nothing: Change = |_| {};
    let new: Change = |fake| fake.put(OLD, &["A"], msgs([6]));
    let lost: Change = |fake| {
        new_and_lost(fake);
    };
    let refuse: Change = |fake| fake.fail("list_messages A", 1, refused());
    let closed: Change = |fake| {
        let no = error(ErrorClass::Rejected, "graph:400:ErrorInvalidRequest");
        fake.fail("list_entries A", usize::MAX, no);
    };
    let (done, partial) = (JobStatus::Completed, JobStatus::Partial);
    let refusal = Some("imap:command-no");
    for (old, change, how, why, numbers) in [
        (false, nothing, done, None, "3 3 0"),
        (true, nothing, done, None, "3 3 0"),
        (true, new, done, CHANGED, "4 3 0"),
        (true, lost, partial, MISSING, "4 2 1"),
        // Without a new number the old one is gone too.
        (true, refuse, partial, refusal, "none"),
        (true, closed, partial, NOT_CHECKED, "none"),
    ] {
        let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=5))];
        let (db, fake, job) = job_with(folders).await;
        let block = hold_after(&fake, 5, "list_messages B");
        let run = start(&db, &fake);
        let block = held(&block).await;
        db.store.pause(db.me, job).await.unwrap();
        until("held", async || item(&db, job).await == "held").await;
        run.stop().await;
        drop(block);
        assert_eq!(row(&db, job, &["A"]).await, "3 3 0");
        if old {
            age(&db, job).await;
        }
        change(&fake);
        let asked = times(&fake, "list_messages A");
        let passes = times(&fake, "list_folders");
        db.store.resume(db.me, job).await.unwrap();
        ends(&db, &fake, job, how, why).await;
        // One at the beginning of the claim, and one pass of the check.
        assert_eq!(times(&fake, "list_folders") - passes, 2, "{why:?}");
        assert_eq!(row(&db, job, &["A"]).await, numbers, "{why:?}");
        assert_eq!(row(&db, job, &["B"]).await, "2 2 0", "{why:?}");
        let again = times(&fake, "list_messages A") - asked;
        assert_eq!(again, usize::from(old), "{why:?}");
    }
}

fn new_and_lost(fake: &Fake) {
    fake.put(OLD, &["A"], msgs([6]));
    fake.remove(NEW, &["A"], 1);
}

/// A server may name a wait of hours, and the claim lives on.
#[tokio::test]
async fn numbers_that_grew_old_in_the_same_claim_are_counted_again() {
    let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=5))];
    let (db, fake, job) = job_with(folders).await;
    let block = hold_after(&fake, 5, "list_messages B");
    let run = start(&db, &fake);
    let block = held(&block).await;
    age(&db, job).await;
    new_and_lost(&fake);
    drop(block);
    assert_eq!(run.end(&db, job).await, JobStatus::Partial);
    assert_eq!(code(&mailbox(&db, job).await), MISSING);
    assert_eq!(row(&db, job, &["A"]).await, "4 2 1");
    assert_eq!(times(&fake, "list_messages B"), 2);
    assert_eq!(fake.sign_ins().len(), 1);
}

/// The wait may also come between the two listings of one folder.
#[tokio::test]
async fn the_age_of_a_number_begins_before_its_first_listing() {
    let (db, fake, job) = ten().await;
    let block = hold_after(&fake, 10, "list_entries Inbox");
    let run = start(&db, &fake);
    let block = held(&block).await;
    let read = "select now()::text from jobs where id = $1";
    let read = ask(&db, job, read).await;
    drop(block);
    assert_eq!(run.end(&db, job).await, JobStatus::Completed);
    let is_before = format!(
        "select (verified_at < '{read}')::text from folders
         where mailbox_id = (select id from mailboxes where job_id = $1)"
    );
    assert_eq!(ask(&db, job, &is_before).await, "true");
}

#[tokio::test]
async fn a_run_after_one_that_was_cancelled_in_the_check_counts_every_folder() {
    let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=5))];
    let (db, fake, job) = job_with(folders).await;
    let block = hold_after(&fake, 5, "list_messages B");
    let run = start(&db, &fake);
    let block = held(&block).await;
    db.store.cancel(db.me, job).await.unwrap();
    assert_eq!(run.end(&db, job).await, JobStatus::Cancelled);
    drop(block);
    let ended = mailbox(&db, job).await;
    assert_eq!(ended.status, MailboxStatus::Cancelled);
    assert_eq!(code(&ended), None);
    assert_eq!(row(&db, job, &["B"]).await, "none");

    fake.remove(NEW, &["A"], 1);
    rerun(&db, job).await;
    ends(&db, &fake, job, JobStatus::Partial, MISSING).await;
    assert_eq!(row(&db, job, &["A"]).await, "3 2 1");
    assert_eq!(row(&db, job, &["B"]).await, "2 2 0");
}

#[tokio::test]
async fn a_worker_that_lost_its_lease_in_the_check_stores_nothing() {
    // A folder with a row, and one that came after the listing.
    for folder in ["Inbox", "Later"] {
        let (db, fake, job) = ten().await;
        let call = ["list_messages Inbox", "list_messages Later"][usize::from(folder == "Later")];
        fake.after_writes(10, |fake| fake.put(OLD, &["Later"], vec![]));
        let block = hold_after(&fake, 10, call);
        fake.after_writes(10, move |fake| {
            fake.put(OLD, &[folder], msgs([11]));
        });
        // Only the fence can stop this worker: it asks nobody for 30 s.
        let timing = Timing {
            lease: ms(60_000),
            heartbeat: ms(30_000),
            give_up: ms(45_000),
            poll: ms(30_000),
            ..FAST
        };
        let log = Log::default();
        let guard = log.catch();
        let stop = CancellationToken::new();
        let worker = engine_on(&db.store, &fake, EngineSettings::default(), timing);
        let worker = tokio::spawn(worker.run(stop.clone()));
        let block = held(&block).await;
        let before = (
            row(&db, job, INBOX).await,
            code(&mailbox(&db, job).await).map(str::to_owned),
        );
        let taken = "update work set lease_token = gen_random_uuid() where job_id = $1 and kind = 'mailbox'";
        let taken = sqlx::query(taken).bind(job).execute(&db.pool).await;
        assert_eq!(taken.unwrap().rows_affected(), 1);
        drop(block);
        // A stop would end the reads, so it comes after the claim.
        until("the end of the claim", async || {
            log.text().contains("the lease was lost at the end")
        })
        .await;
        stop.cancel();
        worker.await.unwrap().unwrap();
        drop(guard);
        let after = (
            row(&db, job, INBOX).await,
            code(&mailbox(&db, job).await).map(str::to_owned),
        );
        assert_eq!(after, before, "{folder}");
        assert_eq!(after.1, None, "{folder}");
        assert_eq!(item(&db, job).await, "leased");
    }
}

/// The wait is longer than the lease.
#[tokio::test]
async fn a_throttle_in_the_check_costs_neither_the_lease_nor_an_attempt() {
    let timing = Timing {
        lease: ms(5_000),
        give_up: ms(4_000),
        ..FAST
    };
    let wait = Some(ms(6_000));
    let class = ErrorClass::Throttled { retry_after: wait };
    let throttled = async |call| {
        let (db, fake, job) = ten().await;
        fake.after_writes(10, move |fake| {
            fake.fail(call, 1, error(class, "graph:429"));
        });
        let stop = CancellationToken::new();
        let worker = engine_on(&db.store, &fake, EngineSettings::default(), timing);
        let worker = tokio::spawn(worker.run(stop.clone()));
        assert_eq!(finished(&db, job).await, JobStatus::Completed, "{call}");
        stop.cancel();
        worker.await.unwrap().unwrap();
        assert_eq!(code(&mailbox(&db, job).await), None, "{call}");
        assert_eq!(row(&db, job, INBOX).await, "10 10 0", "{call}");
        let attempt = "select attempt::text from work where job_id = $1 and kind = 'mailbox'";
        assert_eq!(ask(&db, job, attempt).await, "0", "{call}");
        assert_eq!(fake.sign_ins().len(), 1, "{call}");
    };
    tokio::join!(
        throttled("list_messages Inbox"),
        throttled("list_entries Inbox"),
        throttled("list_folders"),
    );
}

/// The first claim noticed it in `A`, and the second one does not read `A` again.
#[tokio::test]
async fn a_change_that_an_earlier_claim_noticed_is_not_forgotten() {
    let folders: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=5))];
    let (db, fake, job) = job_with(folders).await;
    fake.after_writes(5, |fake| {
        fake.put(OLD, &["A"], msgs([6]));
        fake.fail("list_messages B", 1, away());
    });
    ends(&db, &fake, job, JobStatus::Completed, CHANGED).await;
    assert_eq!(times(&fake, "list_messages A"), 2);
    assert_eq!(row(&db, job, &["A"]).await, "4 3 0");
    // The next run copies it, and its answer is clean again.
    rerun(&db, job).await;
    ends(&db, &fake, job, JobStatus::Completed, None).await;
    assert_eq!(row(&db, job, &["A"]).await, "4 4 0");
}

#[tokio::test]
async fn the_log_of_the_check_names_nobody() {
    let folders: &[(&[&str], _)] = &[
        (&["Salaries"], msgs(1..=3)),
        (&["Lawyer"], msgs(4..=5)),
        (&["Doctor"], msgs(6..=7)),
    ];
    let (db, fake, job) = job_with(folders).await;
    let log = Log::default();
    let guard = log.catch();
    let (give, start) = channel();
    let whole = log.clone();
    fake.after_writes(7, move |fake| {
        give.send(whole.text().len()).unwrap();
        fake.remove(NEW, &["Salaries"], 1);
        fake.put(OLD, &["Secret"], msgs([8]));
        fake.fail("list_messages Lawyer", 1, refused());
        fake.fail("list_messages Doctor", 1, away());
        fake.put(NEW, &["Judge"], msgs([9]));
        let no = error(ErrorClass::Fatal, "graph:403:ErrorAccessDenied");
        fake.fail("list_entries Judge", usize::MAX, no);
    });
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    drop(guard);
    let text = log.text();
    let text = &text[start.recv().unwrap()..];
    // What `sqlx` says about its statements holds no value.
    let left_out = text
        .lines()
        .filter(|line| line.contains("a folder is left out"));
    assert_eq!(left_out.count(), 1, "{text}");
    let mut passed_over = text.lines().filter(|line| line.contains("is passed over"));
    let line = passed_over.next().unwrap();
    assert!(line.contains("graph:403:ErrorAccessDenied"), "{line}");
    assert_eq!(passed_over.next(), None);
    let names = [
        "Salaries",
        "Lawyer",
        "Doctor",
        "Judge",
        "Secret",
        "example.com",
        "Subject",
    ];
    for name in names {
        assert!(!text.contains(name), "{name}: {text}");
    }
}
