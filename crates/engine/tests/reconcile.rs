//! Check and repair: the two live mailboxes decide what is copied and what is added.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use common::{
    Block, Copy, Db, Fake, Log, Msg, approved, db, engine, engine_with, finished, msg, ready,
    run_to_end, run_to_end_with, scope,
};
use emaigrator_core::{
    EngineSettings, ErrorClass, ErrorCode, JobStatus, MailError, MailboxStatus, Mode, RawMessage,
    mime,
};
use emaigrator_engine::{AuditFilter, Mailbox, Page};
use sqlx::AssertSqlSafe;
use time::OffsetDateTime;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const OLD: &str = A.0;
const NEW: &str = A.1;
const INBOX: &[&str] = &["Inbox"];
const PDF: &str = "application/pdf";

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn error(class: ErrorClass, code: &str) -> MailError {
    let code = ErrorCode::new(code);
    MailError { class, code }
}

fn invalid() -> MailError {
    error(ErrorClass::Rejected, "graph:400:ErrorInvalidRequest")
}

fn away() -> MailError {
    error(ErrorClass::Unavailable, "graph:connect-failed")
}

fn msgs(numbers: impl IntoIterator<Item = u32>) -> Vec<Msg> {
    numbers.into_iter().map(msg).collect()
}

fn ids(numbers: impl IntoIterator<Item = u32>) -> Vec<String> {
    let id = |n| msg(n).message_id.unwrap();
    numbers.into_iter().map(id).collect()
}

/// Message-IDs in this folder of the destination, sorted. Doubles stay visible.
fn at_new(fake: &Fake, folder: &[&str]) -> Vec<String> {
    let mut mail = fake.mail_in(NEW, folder);
    mail.sort();
    mail
}

fn times(fake: &Fake, name: &str) -> usize {
    fake.journal().iter().filter(|call| *call == name).count()
}

/// Every call that changes the destination, in its order.
fn changes(fake: &Fake) -> Vec<String> {
    let mut journal = fake.journal();
    journal.retain(|call| call.starts_with("write ") || call.starts_with("add_attachments "));
    journal
}

fn names(names: &[&str]) -> Vec<Option<String>> {
    names.iter().map(|&name| Some(name.to_owned())).collect()
}

async fn mailbox(db: &Db, job: Uuid) -> Mailbox {
    db.store.mailboxes(db.me, job).await.unwrap().remove(0)
}

/// Total, migrated, skipped, failed.
async fn counts(db: &Db, job: Uuid) -> [i32; 4] {
    let counts = mailbox(db, job).await.counts;
    [counts.total, counts.migrated, counts.skipped, counts.failed]
}

async fn code(db: &Db, job: Uuid) -> Option<String> {
    let code = mailbox(db, job).await.error_code;
    code.map(|code| code.as_str().to_owned())
}

/// `$1` of the query is the job.
async fn ask(db: &Db, job: Uuid, query: &str) -> String {
    let query = sqlx::query_scalar(AssertSqlSafe(query.to_owned())).bind(job);
    query.fetch_one(&db.pool).await.unwrap()
}

/// Status and code of the row of message n.
async fn row(db: &Db, job: Uuid, n: u32) -> String {
    let row = format!(
        "select string_agg(concat_ws(' ', l.status, l.error_code), ', ' order by l.id) from ledger l
         join mailboxes m on m.id = l.mailbox_id where m.job_id = $1 and l.source_ref = '{n}'"
    );
    ask(db, job, &row).await
}

/// `column` of each folder, in the order of their rows.
async fn folders(db: &Db, job: Uuid, column: &str) -> String {
    let folders = format!(
        "select string_agg(coalesce(f.{column}::text, '-'), ' ' order by f.id) from folders f
         join mailboxes m on m.id = f.mailbox_id where m.job_id = $1"
    );
    ask(db, job, &folders).await
}

/// `ready`, with this mail at both ends. At the destination another tool stored it.
async fn pair(
    source: &[(&[&str], Vec<Msg>)],
    dest: &[(&[&str], Vec<Msg>)],
) -> (Db, Arc<Fake>, Uuid) {
    let (db, fake) = (db().await, Fake::new());
    for (account, folders) in [(OLD, source), (NEW, dest)] {
        for (folder, messages) in folders {
            fake.put(account, folder, messages.clone());
        }
    }
    let job = ready(&db, &[A]).await;
    (db, fake, job)
}

/// An approved job has copied this mail.
async fn copied(source: &[(&[&str], Vec<Msg>)]) -> (Db, Arc<Fake>, Uuid) {
    let (db, fake) = (db().await, Fake::new());
    for (folder, messages) in source {
        fake.put(OLD, folder, messages.clone());
    }
    let job = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    (db, fake, job)
}

async fn reconcile(db: &Db, fake: &Arc<Fake>, job: Uuid) -> JobStatus {
    db.store.reconcile(db.me, job).await.unwrap();
    run_to_end(db, fake, job).await
}

/// `Store::rerun`, which goes on with a reconcile.
async fn rerun(db: &Db, fake: &Arc<Fake>, job: Uuid) -> JobStatus {
    let job_now = db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(job_now.mode, Mode::Reconcile);
    run_to_end(db, fake, job).await
}

const DIFFER: &str = "Failed engine:attachments-differ";
const SAME_ID: &str = "Failed engine:same-message-id";
const COMPLETED: JobStatus = JobStatus::Completed;
const PARTIAL: JobStatus = JobStatus::Partial;

const PNG: &[u8] = b"\x89PNG the second file";

type Case<'a> = (&'a str, Vec<Msg>, &'a dyn Fn(&Fake));

/// The source of vector T15.
fn t15() -> Vec<Msg> {
    let two = msg(2).with("a1.pdf", PDF, b"one");
    vec![
        msg(1).with("a1.pdf", PDF, b"one"),
        two.with("a2.png", "image/png", PNG),
        msg(3),
    ]
}

/// T15: message 1 is complete, 2 lacks `a2.png`, 3 is missing.
async fn t15_pair(source: Vec<Msg>) -> (Db, Arc<Fake>, Uuid) {
    let two = msg(2).with("a1.pdf", PDF, b"one");
    let there = vec![msg(1).with("a1.pdf", PDF, b"one"), two];
    pair(&[(INBOX, source)], &[(INBOX, there)]).await
}

#[tokio::test]
async fn g26_missing_attachment_from_an_imap_source_is_added() {
    let (db, fake, job) = t15_pair(t15()).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    let mut changed = changes(&fake);
    changed.sort();
    assert_eq!(changed, ["add_attachments 2", "write 3"]);
    assert_eq!(
        fake.added(),
        [(2, Some("a2.png".to_owned()), PNG.to_owned())]
    );
    assert_eq!(folders(&db, job, "backfilled").await, "1");
    assert_eq!(counts(&db, job).await, [3, 1, 2, 0]);
    assert_eq!(times(&fake, "list_messages Inbox"), 2);
    let asked: Vec<_> = fake.queries().iter().map(|q| q.attachments).collect();
    assert_eq!(asked, [true, false]);
}

#[tokio::test]
async fn wrk_new_4_failed_repair_ends_partial() {
    let damaged = {
        let mut source = t15();
        let text = String::from_utf8(source[1].raw.clone()).unwrap();
        let (start, end) = text.rsplit_once("\r\n\r\n").unwrap();
        source[1].raw = format!("{start}\r\n\r\n!{}", &end[1..]).into_bytes();
        source
    };
    let refuse = |fake: &Fake| fake.fail("add_attachments 2", 1, invalid());
    let crash = |fake: &Fake| fake.crash("add_attachments 2");
    let cases: [Case<'_>; 3] = [
        ("graph:400:ErrorInvalidRequest", t15(), &refuse),
        ("engine:message-crashed", t15(), &crash),
        ("engine:attachment-unreadable", damaged, &|_| {}),
    ];
    for (why, source, prepare) in cases {
        let (db, fake, job) = t15_pair(source).await;
        prepare(&fake);
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL, "{why}");
        assert_eq!(row(&db, job, 2).await, format!("Failed {why}"));
        assert_eq!(counts(&db, job).await, [3, 1, 1, 1], "{why}");
        assert_eq!(mailbox(&db, job).await.status, MailboxStatus::Partial);
        assert_eq!(fake.added(), []);
        assert_eq!(folders(&db, job, "backfilled").await, "0");
    }
}

#[tokio::test]
async fn g30_a_refused_copy_is_not_called_done() {
    let (db, fake, job) = pair(&[(INBOX, msgs(1..=3))], &[]).await;
    let too_large = error(ErrorClass::Rejected, "graph:413:ErrorMessageSizeExceeded");
    fake.fail("write 2", 1, too_large);
    let retry_after = Some(ms(10));
    let throttled = error(ErrorClass::Throttled { retry_after }, "graph:429");
    fake.fail("write 3", 1, throttled);
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(at_new(&fake, INBOX), ids([1, 3]));
    assert_eq!(counts(&db, job).await, [3, 2, 0, 1]);
}

#[tokio::test]
async fn g37_destination_without_attachment_lists_still_ends_the_job() {
    let (db, fake, job) = t15_pair(t15()).await;
    fake.hide_attachments();
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(changes(&fake), ["write 3"]);
    for n in [1, 2] {
        assert_eq!(row(&db, job, n).await, DIFFER);
    }
    assert_eq!(at_new(&fake, INBOX), ids(1..=3));
    let ended = "select concat_ws(' ', finished_at is not null, (select state from work
                 where job_id = $1 and kind = 'mailbox')) from jobs where id = $1";
    assert_eq!(ask(&db, job, ended).await, "t done");
}

#[tokio::test]
async fn wrk_new_3_lost_message_is_copied_again() {
    let (db, fake, job) = copied(&[(INBOX, msgs(1..=3))]).await;
    fake.remove(NEW, INBOX, 2);
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(at_new(&fake, INBOX), ids(1..=3));
    assert_eq!(counts(&db, job).await, [3, 1, 2, 0]);
}

#[tokio::test]
async fn f6_partial_move_by_another_tool_is_completed() {
    // One message in two copies, as a server keeps it: only the reference differs.
    let copy = Msg { n: 4, ..msg(2) };
    let one = msg(1).with("a1.pdf", PDF, b"one");
    let source = vec![one, msg(2), msg(3), copy];
    let (db, fake, job) = pair(&[(INBOX, source)], &[(INBOX, msgs([2, 1]))]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(at_new(&fake, INBOX), ids([1, 2, 2, 3]));
    assert_eq!(fake.files_of(NEW, INBOX, 1), names(&["a1.pdf"]));
    assert_eq!(counts(&db, job).await, [4, 2, 2, 0]);
    let before = changes(&fake);
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), before);
    assert_eq!(counts(&db, job).await, [4, 0, 4, 0]);
}

#[tokio::test]
async fn g48_cancel_stops_before_the_next_folder() {
    let (db, fake, job) = pair(&[(&["A"], msgs([1])), (&["B"], msgs([2]))], &[]).await;
    let block = fake.block("write 1");
    db.store.reconcile(db.me, job).await.unwrap();
    let cancel = async {
        block.reached().await;
        db.store.cancel(db.me, job).await.unwrap();
        sleep(ms(200)).await;
        drop(block);
    };
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), cancel);
    assert_eq!(status, JobStatus::Cancelled);
    assert_eq!(at_new(&fake, &["A"]), ids([1]));
    assert_eq!(times(&fake, "write 2"), 0);
}

#[tokio::test]
async fn g48_restart_skips_finished_folders() {
    let (db, fake, job) = pair(
        &[(&["A"], msgs([1, 2])), (&["B"], msgs([3, 4]))],
        &[(&["A"], msgs([1])), (&["B"], msgs([3]))],
    )
    .await;
    fake.after_writes(1, |fake| fake.fail("list_entries B", 1, away()));
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(counts(&db, job).await, [4, 2, 2, 0]);
    assert_eq!(folders(&db, job, "reconciled_run").await, "1 1");
    let audit = db
        .store
        .audit(db.me, job, AuditFilter::default(), Page::default());
    assert_eq!(audit.await.unwrap().len(), 4);
    assert_eq!(changes(&fake), ["write 2", "write 4"]);
    assert_eq!(times(&fake, "list_messages A"), 2);
    assert_eq!(times(&fake, "list_messages B"), 3);
}

#[tokio::test]
async fn graph_new_5_second_repair_adds_nothing() {
    let mail = b"Subject: Offer\r\n\r\ntext";
    let one = msg(1).with("photo.png", "image/png", PNG);
    let one = one.with("", "message/rfc822", mail);
    let (db, fake, job) = pair(&[(INBOX, vec![one])], &[(INBOX, msgs([1]))]).await;
    fake.store_attachments_as(|file| match file.content_type.as_deref() {
        Some("image/png") => file.content_type = Some("image/x-png".into()),
        Some("message/rfc822") => file.name = None,
        _ => {}
    });
    for _ in 0..2 {
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(fake.added().len(), 2);
    }
}

#[tokio::test]
async fn rerun_after_a_cancelled_reconcile_copies_nothing_twice() {
    let six: &[(&[&str], _)] = &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=6))];
    let (db, fake, job) = pair(six, six).await;
    let block = fake.block("list_entries B");
    db.store.reconcile(db.me, job).await.unwrap();
    let cancel = async {
        block.reached().await;
        db.store.cancel(db.me, job).await.unwrap();
        sleep(ms(200)).await;
        drop(block);
    };
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), cancel);
    assert_eq!(status, JobStatus::Cancelled);
    assert_eq!(rerun(&db, &fake, job).await, COMPLETED);
    assert_eq!(db.store.job(db.me, job).await.unwrap().run_no, 2);
    assert_eq!(counts(&db, job).await, [6, 0, 6, 0]);
    assert_eq!(at_new(&fake, &["A"]), ids(1..=3));
    assert_eq!(at_new(&fake, &["B"]), ids(4..=6));
    assert_eq!(changes(&fake), [""; 0]);
}

#[tokio::test]
async fn rerun_after_a_failed_repair_copies_nothing_twice() {
    let mut first = msgs(1..=3);
    first[0] = msg(1).with("a1.pdf", PDF, b"one");
    let (db, fake, job) = pair(
        &[(&["A"], first), (&["B"], msgs(4..=6))],
        &[(&["A"], msgs(1..=3)), (&["B"], msgs(4..=6))],
    )
    .await;
    fake.fail("add_attachments 1", 1, invalid());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(rerun(&db, &fake, job).await, COMPLETED);
    assert_eq!(at_new(&fake, &["A"]), ids(1..=3));
    assert_eq!(at_new(&fake, &["B"]), ids(4..=6));
    assert_eq!(fake.files_of(NEW, &["A"], 1), names(&["a1.pdf"]));
    assert_eq!(changes(&fake), ["add_attachments 1"; 2]);
}

#[tokio::test]
async fn a_lost_answer_adds_no_file_twice() {
    for (stored, adds) in [(3, 1), (1, 2)] {
        let one = msg(1).with("a.pdf", PDF, b"a").with("b.pdf", PDF, b"b");
        let one = one.with("c.pdf", PDF, b"c");
        let (db, fake, job) = pair(&[(INBOX, vec![one])], &[(INBOX, msgs([1]))]).await;
        fake.stop_adding_after(stored);
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(times(&fake, "add_attachments 1"), adds);
        // Before the first try and after the lost answer.
        assert_eq!(times(&fake, "attachments_of 1"), 2);
        let there = fake.files_of(NEW, INBOX, 1);
        assert_eq!(there, names(&["a.pdf", "b.pdf", "c.pdf"]));
        assert_eq!(folders(&db, job, "backfilled").await, "1");
        assert_eq!(counts(&db, job).await, [1, 0, 1, 0]);
    }
}

#[tokio::test]
async fn a_message_the_user_moved_is_not_copied_again() {
    let (db, fake, job) = copied(&[(INBOX, msgs(1..=3))]).await;
    fake.move_to(NEW, INBOX, 2, &["Projects"]);
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake).len(), 3);
    assert_eq!(counts(&db, job).await, [3, 0, 3, 0]);
}

#[tokio::test]
async fn mail_of_another_tool_that_the_user_moved_is_not_copied_again() {
    for fails in [false, true] {
        let mut source = msgs([1, 2]);
        if fails {
            source[1] = msg(2).with("a1.pdf", PDF, b"one");
        }
        let (db, fake, job) = pair(&[(INBOX, source)], &[(INBOX, msgs([1, 2]))]).await;
        if fails {
            fake.fail("add_attachments 2", 1, invalid());
            assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
        } else {
            assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        }
        fake.move_to(NEW, INBOX, 1, &["Projects"]);
        let status = if fails {
            // The copy whose repair failed too.
            fake.move_to(NEW, INBOX, 2, &["Projects"]);
            rerun(&db, &fake, job).await
        } else {
            reconcile(&db, &fake, job).await
        };
        assert_eq!(status, COMPLETED);
        assert_eq!(times(&fake, "write 1") + times(&fake, "write 2"), 0);
        assert_eq!(counts(&db, job).await, [2, 0, 2, 0]);
    }
}

/// Two source folders that become one, each with one message of the same Message-ID.
async fn merged() -> (Db, Arc<Fake>, Uuid) {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["A:B"], msgs([1]));
    fake.put(OLD, &["A?B"], msgs([1]));
    let job = approved(&db, &[A]).await;
    db.store.cancel(db.me, job).await.unwrap();
    (db, fake, job)
}

#[tokio::test]
async fn one_copy_never_answers_for_two_folders() {
    let (db, fake, job) = merged().await;
    fake.put(NEW, &["A_B"], msgs([1]));
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(at_new(&fake, &["A_B"]), ids([1, 1]));
    assert_eq!(changes(&fake), ["write 1"]);
}

#[tokio::test]
async fn a_copy_under_another_id_is_not_missing() {
    let (db, fake, job) = copied(&[(INBOX, msgs([1]))]).await;
    fake.remove(NEW, INBOX, 1);
    fake.put(NEW, INBOX, msgs([1]));
    for _ in 0..2 {
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(changes(&fake).len(), 1);
        assert_eq!(folders(&db, job, "dest_missing").await, "0");
    }
}

#[tokio::test]
async fn a_refused_folder_is_skipped() {
    let (db, fake, job) = copied(&[(&["A"], msgs([1])), (&["B"], msgs([2]))]).await;
    fake.remove(NEW, &["A"], 1);
    fake.remove(NEW, &["B"], 2);
    let refused = error(ErrorClass::Rejected, "imap:command-no");
    fake.fail("list_messages B", 1, refused);
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(at_new(&fake, &["A"]), ids([1]));
    assert_eq!(at_new(&fake, &["B"]), ids([]));
    assert_eq!(row(&db, job, 2).await, "Migrated");
    assert_eq!(folders(&db, job, "reconciled_run").await, "2 -");
    assert_eq!(code(&db, job).await.as_deref(), Some("imap:command-no"));
}

// ---------- the step ends early, at every call ----------

/// Every kind of message: 1 is lost, the user took the file out of 2 and 4 and moved 4, 3 and 5 are complete,
/// another tool copied 6 and 8 without their file, the user moved 8, and 7 is new and has no Message-ID.
async fn every_kind() -> (Db, Arc<Fake>, Uuid) {
    let file = |n| msg(n).with("a.pdf", PDF, b"one");
    let (db, fake, job) = copied(&[
        (&["A"], vec![msg(1), file(2), file(3)]),
        (&["B"], vec![file(4), msg(5), file(8)]),
    ])
    .await;
    fake.remove(NEW, &["B"], 8);
    fake.put(NEW, &["Projects"], msgs([8]));
    let there = fake.everything_at(NEW).into_iter();
    let moved = there
        .flat_map(|(_, copies)| copies)
        .find(|copy| copy.n == 8);
    point(&db, job, 5, &moved.unwrap().id).await;
    fake.remove(NEW, &["A"], 1);
    fake.drop_files(NEW, &["A"], 2);
    fake.drop_files(NEW, &["B"], 4);
    fake.move_to(NEW, &["B"], 4, &["Projects"]);
    let nameless = Msg {
        message_id: None,
        ..msg(7)
    };
    fake.put(OLD, &["A"], vec![file(6), nameless]);
    fake.put(NEW, &["A"], msgs([6]));
    (db, fake, job)
}

/// Each message once, at its place, with its file once.
fn assert_every_kind(fake: &Fake, what: &str) {
    let mut there = Vec::new();
    for (folder, copies) in fake.everything_at(NEW) {
        let copies = copies.into_iter();
        there.extend(copies.map(|copy| (copy.n, folder.clone(), copy.files.len())));
    }
    there.sort();
    let at = |n, folder: &str, files| (n, folder.to_owned(), files);
    let expected = [
        at(1, "A", 0),
        at(2, "A", 0),
        at(3, "A", 1),
        at(4, "Projects", 0),
        at(5, "B", 0),
        at(6, "A", 1),
        at(7, "A", 0),
        at(8, "Projects", 1),
    ];
    assert_eq!(there, expected, "{what}");
}

/// The calls of a reconcile of `every_kind`, each once, and the answers of those that change something.
async fn every_call() -> Vec<String> {
    let (db, fake, job) = every_kind().await;
    let before = fake.journal().len();
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_every_kind(&fake, "without a fault");
    let mut calls = fake.journal().split_off(before);
    let changes = calls
        .iter()
        .filter(|call| call.starts_with("write ") || call.starts_with("add_attachments "));
    let answers: Vec<_> = changes.map(|call| format!("answer to {call}")).collect();
    calls.extend(answers);
    let mut known = HashSet::new();
    calls.retain(|call| known.insert(call.clone()));
    assert!(calls.len() > 20, "{calls:?}");
    calls
}

/// The next reconcile finds nothing to do.
async fn assert_at_rest(db: &Db, fake: &Arc<Fake>, job: Uuid, what: &str) {
    let before = (fake.everything_at(NEW), changes(fake));
    assert_eq!(reconcile(db, fake, job).await, COMPLETED, "{what}");
    assert_eq!((fake.everything_at(NEW), changes(fake)), before, "{what}");
}

async fn set_lease(db: &Db, job: Uuid, change: &str) {
    let change = format!(
        "update work set {change} where job_id = $1 and kind = 'mailbox' and state = 'leased'"
    );
    let done = sqlx::query(AssertSqlSafe(change)).bind(job);
    assert_eq!(done.execute(&db.pool).await.unwrap().rows_affected(), 1);
}

async fn until_dropped(block: &Block, call: &str) {
    let wait = async {
        while block.is_waiting() {
            sleep(ms(5)).await;
        }
    };
    let dropped = timeout(ms(10_000), wait).await;
    assert!(dropped.is_ok(), "still at work: {call}");
}

/// Ends the work at each call of the step, then finishes it.
async fn ended_at_every_call(how: &str) {
    for call in every_call().await {
        let (db, fake, job) = every_kind().await;
        let block = fake.block(&call);
        db.store.reconcile(db.me, job).await.unwrap();
        let stop = CancellationToken::new();
        let run = tokio::spawn(engine(&db, &fake).run(stop.clone()));
        block.reached().await;
        let what = format!("{how} at {call}");

        match how {
            "kill" => {
                run.abort();
                assert!(run.await.unwrap_err().is_cancelled());
                until_dropped(&block, &what).await;
                drop(block);
                set_lease(&db, job, "lease_until = now()").await;
            }
            "lost lease" => {
                // Another worker has it, and dies.
                let taken =
                    "lease_token = gen_random_uuid(), lease_until = now() + interval '1 hour'";
                set_lease(&db, job, taken).await;
                until_dropped(&block, &what).await;
                drop(block);
                stop.cancel();
                run.await.unwrap().unwrap();
                set_lease(&db, job, "lease_until = now()").await;
            }
            "stop" => {
                // A write in progress ends first.
                stop.cancel();
                drop(block);
                run.await.unwrap().unwrap();
            }
            "pause" => {
                db.store.pause(db.me, job).await.unwrap();
                sleep(ms(100)).await;
                drop(block);
                stop.cancel();
                run.await.unwrap().unwrap();
                // The last call may have been over before the pause came.
                _ = db.store.resume(db.me, job).await;
            }
            _ => {
                db.store.cancel(db.me, job).await.unwrap();
                drop(block);
                assert_eq!(finished(&db, job).await, JobStatus::Cancelled, "{what}");
                stop.cancel();
                run.await.unwrap().unwrap();
                let again = db.store.rerun(db.me, job).await.unwrap();
                assert_eq!(again.mode, Mode::Reconcile);
            }
        }
        assert_eq!(run_to_end(&db, &fake, job).await, COMPLETED, "{what}");
        assert_every_kind(&fake, &what);
        assert_eq!(counts(&db, job).await[0], 8, "{what}");
        assert_eq!(folders(&db, job, "dest_missing").await, "0 0", "{what}");
        assert_at_rest(&db, &fake, job, &what).await;
    }
}

#[tokio::test]
async fn a_kill_at_any_call_doubles_nothing() {
    ended_at_every_call("kill").await;
}

#[tokio::test]
async fn a_lost_lease_at_any_call_doubles_nothing() {
    ended_at_every_call("lost lease").await;
}

#[tokio::test]
async fn a_stop_at_any_call_doubles_nothing() {
    ended_at_every_call("stop").await;
}

#[tokio::test]
async fn a_pause_at_any_call_doubles_nothing() {
    ended_at_every_call("pause").await;
}

#[tokio::test]
async fn a_cancel_at_any_call_doubles_nothing() {
    ended_at_every_call("cancel").await;
}

#[tokio::test]
async fn an_error_at_any_call_doubles_nothing() {
    let throttled = error(ErrorClass::Throttled { retry_after: None }, "graph:429");
    let transient = error(ErrorClass::Transient { retry_after: None }, "graph:503");
    for fault in [throttled, transient, away()] {
        for call in every_call().await {
            let (db, fake, job) = every_kind().await;
            fake.fail(&call, 1, fault.clone());
            let what = format!("{} at {call}", fault.code);
            assert_eq!(reconcile(&db, &fake, job).await, COMPLETED, "{what}");
            assert_every_kind(&fake, &what);
            assert_at_rest(&db, &fake, job, &what).await;
        }
    }
}

/// `act` is what the user does while the step waits at each call. Then no message is there twice, and the
/// next reconcile makes it whole.
async fn meanwhile(who: &str, act: impl Fn(&Fake)) {
    for call in every_call().await {
        let (db, fake, job) = every_kind().await;
        let block = fake.block(&call);
        db.store.reconcile(db.me, job).await.unwrap();
        let user = async {
            block.reached().await;
            act(&fake);
            drop(block);
        };
        let what = format!("{who} at {call}");
        let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), user);
        assert!([COMPLETED, PARTIAL].contains(&status), "{what}: {status:?}");
        let once = |fake: &Fake| {
            let mut seen = BTreeMap::new();
            for (_, copies) in fake.everything_at(NEW) {
                for copy in copies {
                    *seen.entry(copy.n).or_insert(0) += 1;
                    assert!(copy.files.len() < 2, "{what}: {copy:?}");
                }
            }
            assert!(seen.values().all(|&times| times == 1), "{what}: {seen:?}");
            seen.len()
        };
        once(&fake);
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED, "{what}");
        assert_eq!(once(&fake), 8, "{what}");
        assert_at_rest(&db, &fake, job, &what).await;
    }
}

/// Moves every copy that carries our key and is in `from`.
fn sort(fake: &Fake, from: &str, to: &[&str]) {
    for (folder, copies) in fake.everything_at(NEW) {
        for copy in copies {
            if folder == from && copy.id.starts_with("id-") {
                fake.move_to(NEW, &[from], copy.n, to);
            }
        }
    }
}

#[tokio::test]
async fn mail_that_the_user_sorts_into_a_folder_that_was_read_is_not_copied_again() {
    meanwhile("sorts B into A", |fake| sort(fake, "B", &["A"])).await;
}

#[tokio::test]
async fn mail_that_the_user_sorts_into_a_later_folder_is_not_copied_again() {
    meanwhile("sorts A into B", |fake| sort(fake, "A", &["B"])).await;
}

#[tokio::test]
async fn mail_that_the_user_sorts_into_a_new_folder_is_not_copied_again() {
    meanwhile("sorts A into a new folder", |fake| {
        sort(fake, "A", &["New"]);
    })
    .await;
}

#[tokio::test]
async fn mail_that_the_user_sorts_back_is_not_copied_again() {
    meanwhile("sorts Projects into A", |fake| {
        sort(fake, "Projects", &["A"]);
    })
    .await;
}

#[tokio::test]
async fn mail_that_the_user_deletes_meanwhile_is_made_whole_by_the_next_run() {
    meanwhile("deletes in A and Projects", |fake| {
        for (folder, copies) in fake.everything_at(NEW) {
            for copy in copies {
                if folder != "B" {
                    fake.remove(NEW, &[&folder], copy.n);
                }
            }
        }
    })
    .await;
}

#[tokio::test]
async fn an_entry_that_a_shifting_list_leaves_out_is_not_copied_again() {
    // Without a key and unknown to the ledger, so only the own folder can tell.
    let (db, fake, job) = pair(&[(INBOX, msgs(1..=3))], &[(INBOX, msgs(1..=2))]).await;
    // Once in the pass over all folders, and once in the first look of the folder itself.
    fake.fail("list_entries Inbox 2", 2, away());
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["write 3"]);
}

// ---------- one copy, one message ----------

const TWO: &[&str] = &["A_B"];

/// `merged`, and both messages are copied.
async fn merged_and_copied() -> (Db, Arc<Fake>, Uuid) {
    copied(&[(&["A:B"], msgs([1])), (&["A?B"], msgs([1]))]).await
}

/// The ids of the copies, in the order of the rows.
async fn ids_of_rows(db: &Db, job: Uuid) -> Vec<String> {
    let ids = "select string_agg(coalesce(l.dest_id, '-'), ' ' order by l.id) from ledger l
               join mailboxes m on m.id = l.mailbox_id where m.job_id = $1";
    let ids = ask(db, job, ids).await;
    ids.split(' ').map(str::to_owned).collect()
}

/// Gives the row with this number the copy `id`.
async fn point(db: &Db, job: Uuid, row: usize, id: &str) {
    let point = format!(
        "update ledger set dest_id = '{id}' where id = (select l.id from ledger l join mailboxes m
         on m.id = l.mailbox_id where m.job_id = $1 order by l.id offset {row} limit 1)"
    );
    let done = sqlx::query(AssertSqlSafe(point)).bind(job);
    assert_eq!(done.execute(&db.pool).await.unwrap().rows_affected(), 1);
}

/// Both rows have a copy of their own, and the check says so.
async fn assert_one_each(db: &Db, fake: &Arc<Fake>, job: Uuid, writes: usize) {
    assert_eq!(reconcile(db, fake, job).await, COMPLETED);
    assert_eq!(changes(fake).len(), writes);
    let mut there: Vec<_> = fake.everything_at(NEW).remove(0).1;
    there.sort_by(|a, b| a.id.cmp(&b.id));
    let mut held = ids_of_rows(db, job).await;
    held.sort();
    assert_eq!(held, there.iter().map(|copy| &*copy.id).collect::<Vec<_>>());
    assert_eq!(held.len(), 2);
    assert_ne!(held[0], held[1]);
    assert_eq!(folders(db, job, "dest_missing").await, "0 0");
    assert_at_rest(db, fake, job, "one each").await;
}

#[tokio::test]
async fn two_rows_that_hold_one_copy_get_one_each() {
    let (db, fake, job) = merged_and_copied().await;
    fake.remove(NEW, TWO, 1);
    fake.remove(NEW, TWO, 1);
    fake.put(NEW, TWO, msgs([1]));
    let id = fake.everything_at(NEW)[0].1[0].id.clone();
    for row in 0..2 {
        point(&db, job, row, &id).await;
    }
    assert_one_each(&db, &fake, job, 3).await;
}

#[tokio::test]
async fn a_row_that_holds_the_copy_of_another_message_gets_its_own() {
    // The own copy is still there, or it is gone.
    for (row, gone) in [(0, false), (1, false), (0, true), (1, true)] {
        let (db, fake, job) = merged_and_copied().await;
        let ids = ids_of_rows(&db, job).await;
        point(&db, job, row, &ids[1 - row]).await;
        if gone {
            // `Fake::remove` takes the first one.
            let first = fake.everything_at(NEW)[0].1[0].id.clone();
            if first != ids[row] {
                fake.move_to(NEW, TWO, 1, TWO);
            }
            fake.remove(NEW, TWO, 1);
            assert_eq!(fake.everything_at(NEW)[0].1[0].id, ids[1 - row]);
        }
        assert_one_each(&db, &fake, job, 2 + usize::from(gone)).await;
    }
}

/// The same in one folder, where no other row of the ledger tells whose copy it is.
#[tokio::test]
async fn a_row_that_holds_the_copy_of_its_neighbour_gets_its_own() {
    let twin = Msg { n: 2, ..msg(1) };
    let (db, fake, job) = copied(&[(INBOX, vec![msg(1), twin])]).await;
    let ids = ids_of_rows(&db, job).await;
    point(&db, job, 0, &ids[1]).await;
    fake.remove(NEW, INBOX, 1);
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["write 1", "write 2", "write 1"]);
    let held = ids_of_rows(&db, job).await;
    assert!(held[0] != ids[1] && held[1] == ids[1], "{held:?}");
}

#[tokio::test]
async fn a_row_keeps_its_copy_when_the_user_makes_a_second_one() {
    let (db, fake, job) = copied(&[(INBOX, msgs([1]))]).await;
    let ids = ids_of_rows(&db, job).await;
    fake.duplicate(NEW, INBOX, 1);
    assert_at_rest(&db, &fake, job, "a second one").await;
    assert_eq!(ids_of_rows(&db, job).await, ids);

    // When all is there, one listing is enough. The check at the end has its own.
    let lists = times(&fake, "list_entries Inbox");
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(times(&fake, "list_entries Inbox"), lists + 2);
}

#[tokio::test]
async fn one_moved_copy_answers_for_one_of_two_rows_that_hold_it() {
    let twins = vec![msg(1), Msg { n: 2, ..msg(1) }];
    let (db, fake, job) = pair(&[(INBOX, twins)], &[(INBOX, msgs([1]))]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    let ids = ids_of_rows(&db, job).await;
    point(&db, job, 1, &ids[0]).await;
    fake.remove(NEW, INBOX, 2);
    fake.move_to(NEW, INBOX, 1, &["Kept"]);
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["write 2"; 2]);
    let held = ids_of_rows(&db, job).await;
    assert!(held[0] == ids[0] && held[1] != ids[0], "{held:?}");
}

/// The user deleted it. The rest of the mailbox goes on.
#[tokio::test]
async fn a_folder_or_a_copy_that_vanishes_meanwhile_does_not_end_the_mailbox() {
    let gone = || error(ErrorClass::Gone, "graph:404:ErrorItemNotFound");
    let (db, fake, job) = pair(&[(INBOX, msgs([1, 2]))], &[]).await;
    fake.fail("list_entries Inbox", 1, gone());
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["write 1", "write 2"]);

    let source = vec![with_pdf(), msg(2)];
    let (db, fake, job) = pair(&[(INBOX, source)], &[(INBOX, msgs([1]))]).await;
    fake.fail("attachments_of 1", 1, gone());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(row(&db, job, 1).await, "Failed graph:404:ErrorItemNotFound");
    assert_eq!(changes(&fake), ["write 2"]);
}

#[tokio::test]
async fn half_a_message_is_never_a_copy() {
    // The draft of the row itself, and that of a row in another folder.
    for own in [true, false] {
        let twin = Msg { n: 2, ..msg(1) };
        let (db, fake, job) = copied(&[(&["Drafts"], msgs([1])), (INBOX, vec![twin])]).await;
        fake.remove(NEW, &["Drafts"], 1);
        fake.put(NEW, &["Drafts"], vec![msg(1)]);
        let half = fake.everything_at(NEW)[0].1[0].id.clone();
        if !own {
            fake.remove(NEW, INBOX, 2);
        }
        let row = usize::from(!own);
        point(&db, job, row, &half).await;
        let died = "update ledger set status = 'Writing' where dest_id = $1";
        let died = sqlx::query(died).bind(&half).execute(&db.pool).await;
        assert_eq!(died.unwrap().rows_affected(), 1);
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(times(&fake, "write 1"), 2, "{own}");
        assert!(!ids_of_rows(&db, job).await.contains(&half), "{own}");
    }
}

#[tokio::test]
async fn an_equal_message_keeps_its_copy_when_the_user_moves_the_other_one() {
    let twin = Msg { n: 2, ..msg(1) };
    let both = || vec![msg(1), twin.clone()];
    for moved in [1, 2] {
        let (db, fake, job) = pair(&[(INBOX, both())], &[(INBOX, both())]).await;
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        fake.move_to(NEW, INBOX, moved, &["Projects"]);
        assert_at_rest(&db, &fake, job, "moved").await;
    }
}

/// Our copy of message 1 is there, and an equal message came to both ends without us.
#[tokio::test]
async fn a_row_leaves_the_copy_of_an_equal_message_to_that_message() {
    for moved in [true, false] {
        let (db, fake, job) = copied(&[(INBOX, msgs([1]))]).await;
        if moved {
            fake.move_to(NEW, INBOX, 1, &["Projects"]);
        }
        let twin = || vec![Msg { n: 2, ..msg(1) }];
        fake.put(OLD, INBOX, twin());
        fake.put(NEW, INBOX, twin());
        if !moved {
            // As after a run in which our copy was not to be seen.
            let there = fake.everything_at(NEW).remove(0).1;
            let other = there.iter().find(|copy| copy.n == 2).unwrap();
            point(&db, job, 0, &other.id).await;
        }
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(changes(&fake), ["write 1"], "{moved}");
        let held: HashSet<_> = ids_of_rows(&db, job).await.into_iter().collect();
        assert_eq!(held.len(), 2, "{moved}");
    }
}

// ---------- repairs ----------

/// Message 1 with this source, and its copy without attachments.
async fn bare(source: Msg) -> (Db, Arc<Fake>, Uuid) {
    pair(&[(INBOX, vec![source])], &[(INBOX, msgs([1]))]).await
}

const HELLO: &str = "Content-Type: text/plain\r\n\r\nhi";
const A_PDF: &str = "Content-Type: application/pdf; name=\"a.pdf\"\r\n\
                     Content-Disposition: attachment; filename=\"a.pdf\"\r\n\
                     Content-Transfer-Encoding: base64\r\n\r\nb25l";

/// Message n with this type and body.
fn mime_mail(n: u32, content: &str) -> Msg {
    let head = format!("Message-ID: <m{n}@example.com>\r\nMIME-Version: 1.0\r\n");
    let raw = format!("{head}{content}").into_bytes();
    let size = Some(raw.len() as u64);
    Msg {
        size,
        raw,
        ..msg(n)
    }
}

fn with_file(n: u32) -> Msg {
    msg(n).with("a.pdf", PDF, b"one")
}

fn with_pdf() -> Msg {
    with_file(1)
}

#[tokio::test]
async fn a_signed_or_encrypted_message_is_never_changed() {
    let plain_type = mime_mail(
        1,
        &format!(
            "Content-Type: multipart/signed; protocol=\"application/pkcs7-signature\"; boundary=s\r\n\r\n\
             --s\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\n{HELLO}\r\n--m\r\n{A_PDF}\r\n--m--\r\n\
             --s\r\nContent-Type: application/octet-stream; name=\"smime.p7s\"\r\n\r\nabc\r\n--s--\r\n"
        ),
    );
    let sealed = |name, kind| with_pdf().with(name, kind, b"sealed");
    let shown = msg(1).with("smime.p7m", "application/x", b"whole");
    for source in [
        sealed("smime.p7s", "application/pkcs7-signature"),
        sealed("smime.p7s", "application/x-pkcs7-signature"),
        sealed("smime.p7m", "application/pkcs7-mime"),
        sealed("smime.p7m", "application/x-pkcs7-mime"),
        sealed("signature.asc", "application/pgp-signature"),
        sealed("version.txt", "application/pgp-encrypted"),
        plain_type,
    ] {
        // The copy shows something, or nothing at all.
        for (there, status, stored) in [
            (shown.clone(), COMPLETED, "Migrated"),
            (msg(1), PARTIAL, DIFFER),
        ] {
            let source = vec![source.clone()];
            let (db, fake, job) = pair(&[(INBOX, source)], &[(INBOX, vec![there])]).await;
            assert_eq!(reconcile(&db, &fake, job).await, status);
            assert_eq!(changes(&fake), [""; 0]);
            assert_eq!(row(&db, job, 1).await, stored);
        }
    }
}

#[tokio::test]
async fn a_message_that_is_cut_off_at_the_source_adds_nothing() {
    let mut cut = with_pdf().with("b.pdf", PDF, &[b'x'; 300]);
    cut.raw.truncate(cut.raw.len() - 100);
    let (db, fake, job) = bare(cut).await;
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    let failed = "Failed engine:attachment-unreadable";
    assert_eq!(row(&db, job, 1).await, failed);
    for (_, name, bytes) in fake.added() {
        assert_eq!((name.as_deref(), &bytes[..]), (Some("a.pdf"), &b"one"[..]));
    }
    // Only the same fault again.
    let there = fake.everything_at(NEW);
    assert_eq!(rerun(&db, &fake, job).await, PARTIAL);
    assert_eq!(fake.everything_at(NEW), there);
}

#[tokio::test]
async fn the_good_files_arrive_when_one_is_damaged() {
    let mut source = with_pdf().with("b.png", "image/png", PNG);
    let text = String::from_utf8(source.raw).unwrap();
    let (start, end) = text.rsplit_once("\r\n\r\n").unwrap();
    source.raw = format!("{start}\r\n\r\n!{}", &end[1..]).into_bytes();
    let (db, fake, job) = bare(source).await;
    for run in 1..=2 {
        let status = if run == 1 {
            reconcile(&db, &fake, job).await
        } else {
            rerun(&db, &fake, job).await
        };
        assert_eq!(status, PARTIAL);
        let failed = "Failed engine:attachment-unreadable";
        assert_eq!(row(&db, job, 1).await, failed);
        assert_eq!(fake.files_of(NEW, INBOX, 1), names(&["a.pdf"]));
    }
}

/// The listing and the message itself may give a file two names, for example when the name is encoded.
#[tokio::test]
async fn a_file_that_the_listing_names_in_another_way_is_added() {
    let (db, fake, job) = bare(with_pdf()).await;
    let block = fake.block("attachments_of 1");
    db.store.reconcile(db.me, job).await.unwrap();
    let rename = async {
        block.reached().await;
        fake.remove(OLD, INBOX, 1);
        fake.put(OLD, INBOX, vec![msg(1).with("b.pdf", PDF, b"one")]);
        drop(block);
    };
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), rename);
    assert_eq!(status, COMPLETED);
    assert_eq!(fake.files_of(NEW, INBOX, 1), names(&["b.pdf"]));
}

#[tokio::test]
async fn two_large_repairs_share_the_memory() {
    let large = |n| Msg {
        size: Some(1_000_000),
        ..msg(n).with("a.pdf", PDF, b"one")
    };
    let mail = vec![large(1), large(2)];
    let (db, fake, job) = pair(&[(INBOX, mail)], &[(INBOX, msgs([1, 2]))]).await;
    let blocks = [1, 2].map(|n| fake.block(&format!("add_attachments {n}")));
    db.store.reconcile(db.me, job).await.unwrap();
    let small = EngineSettings {
        memory_budget_mb: 1,
        copies_per_mailbox: 2,
        ..EngineSettings::default()
    };
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine_with(&db, &fake, small).run(stop.clone()));
    let looks = async {
        while times(&fake, "attachments_of 1") + times(&fake, "attachments_of 2") < 2
            || changes(&fake).is_empty()
        {
            sleep(ms(5)).await;
        }
    };
    timeout(ms(10_000), looks).await.unwrap();
    // Time enough for the other one, when nothing holds it.
    sleep(ms(200)).await;
    assert_eq!(changes(&fake).len(), 1);
    drop(blocks);
    assert_eq!(finished(&db, job).await, COMPLETED);
    stop.cancel();
    run.await.unwrap().unwrap();
    assert_eq!(changes(&fake).len(), 2);
}

#[tokio::test]
async fn an_attachment_of_30_mb_arrives_whole() {
    let mut large: Vec<_> = (0..30_000_000_u32).map(|at| (at % 251) as u8).collect();
    large.push(7);
    let (db, fake, job) = bare(msg(1).with("film.mp4", "video/mp4", &large)).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    let added = fake.added();
    assert_eq!(added.len(), 1);
    assert!(added[0].2 == large);
}

#[tokio::test]
async fn a_repair_waits_for_a_throttle_and_gives_up_after_four_errors() {
    let throttled = error(ErrorClass::Throttled { retry_after: None }, "graph:429");
    let transient = error(ErrorClass::Transient { retry_after: None }, "graph:503");
    for call in ["attachments_of 1", "open Inbox 1", "add_attachments 1"] {
        for (times, fault, status) in [
            (6, &throttled, COMPLETED),
            (3, &transient, COMPLETED),
            (4, &transient, PARTIAL),
        ] {
            let (db, fake, job) = bare(with_pdf()).await;
            fake.fail(call, times, fault.clone());
            let what = format!("{call} {times} {}", fault.code);
            assert_eq!(reconcile(&db, &fake, job).await, status, "{what}");
            let stored = if status == COMPLETED {
                assert_eq!(fake.files_of(NEW, INBOX, 1), names(&["a.pdf"]), "{what}");
                "Migrated"
            } else {
                "Failed graph:503"
            };
            assert_eq!(row(&db, job, 1).await, stored, "{what}");
        }
    }
}

/// `Store::reconcile`, and the mailbox may be claimed only three times without progress.
async fn three_attempts(db: &Db, job: Uuid) {
    db.store.reconcile(db.me, job).await.unwrap();
    let fewer = "update work set max_attempts = 3 where job_id = $1 and kind = 'mailbox' and state = 'ready'";
    let fewer = sqlx::query(fewer).bind(job).execute(&db.pool).await;
    assert_eq!(fewer.unwrap().rows_affected(), 1);
}

#[tokio::test]
async fn a_server_that_stays_away_ends_the_mailbox() {
    // The first 20 are whole, and a look at them is no progress.
    let mail: Vec<_> = (1..=21)
        .map(|n| msg(n).with("a.pdf", PDF, b"one"))
        .collect();
    let (db, fake, job) = pair(&[(INBOX, mail.clone())], &[(INBOX, mail)]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    fake.drop_files(NEW, INBOX, 21);
    fake.fail("add_attachments 21", usize::MAX, away());
    three_attempts(&db, job).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
    let why = code(&db, job).await;
    assert_eq!(why.as_deref(), Some("engine:unreachable"));

    // Message 2 has no copy, so each claim looks for it, and finds the one of message 1 again.
    let (db, fake, job) = copied(&[(&["A"], msgs([1]))]).await;
    fake.put(OLD, &["A"], msgs([2]));
    fake.put(OLD, &["B"], msgs([3]));
    fake.fail("list_entries B", usize::MAX, away());
    three_attempts(&db, job).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);

    // The copy of a message that was written once is found by each claim, and never stored.
    let mail: &[(&[&str], _)] = &[(&["A"], msgs([1])), (&["B"], msgs([2]))];
    let (db, fake, job) = pair(mail, mail).await;
    let written = "alter table ledger alter column attempts set default 1";
    sqlx::query(written).execute(&db.pool).await.unwrap();
    fake.fail("list_entries B", usize::MAX, away());
    three_attempts(&db, job).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
}

#[tokio::test]
async fn a_finished_folder_gives_the_attempts_back() {
    let folders: Vec<_> = (0..12).map(|n| format!("F{n}")).collect();
    let folders: Vec<_> = folders.iter().map(|name| [name.as_str()]).collect();
    let mail: Vec<(&[&str], _)> = (1..)
        .zip(&folders)
        .map(|(n, f)| (&f[..], msgs([n])))
        .collect();
    // The folders of a repair, and those of the look at the copies of another tool.
    for (case, writes) in [(copied(&mail).await, 12), (pair(&mail, &mail).await, 0)] {
        let (db, fake, job) = case;
        for [folder] in &folders {
            fake.fail(&format!("list_entries {folder}"), 1, away());
        }
        three_attempts(&db, job).await;
        assert_eq!(run_to_end(&db, &fake, job).await, COMPLETED);
        assert_eq!(changes(&fake).len(), writes);
    }
}

/// `counts` of the mailbox while `block` holds the work.
async fn shown(db: &Db, job: Uuid, block: Block, wanted: [i32; 4]) {
    block.reached().await;
    let wait = async {
        while counts(db, job).await != wanted {
            sleep(ms(5)).await;
        }
    };
    let came = timeout(ms(10_000), wait).await;
    let now = counts(db, job).await;
    drop(block);
    assert!(came.is_ok(), "{now:?}");
}

#[tokio::test]
async fn the_numbers_are_right_while_the_repair_runs() {
    let done = [1, 2, 7].map(|n| msg(n).with("a.pdf", PDF, b"one"));
    let done = [done.to_vec(), msgs([3])].concat();
    let (db, fake, job) = pair(&[(INBOX, done.clone())], &[(INBOX, done)]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    // 1 is lost, the repair of 2 fails, that of 7 does not, 3 is whole. Another tool brought 4 without its file, and 6.
    fake.remove(NEW, INBOX, 1);
    fake.drop_files(NEW, INBOX, 2);
    fake.drop_files(NEW, INBOX, 7);
    fake.fail("add_attachments 2", 1, invalid());
    let more = vec![msg(4).with("a.pdf", PDF, b"one"), msg(5), msg(6)];
    fake.put(OLD, INBOX, more);
    fake.put(NEW, INBOX, msgs([4, 6]));
    let block = fake.block("write 5");
    db.store.reconcile(db.me, job).await.unwrap();
    let look = shown(&db, job, block, [7, 1, 4, 1]);
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), look);
    assert_eq!(status, PARTIAL);
    assert_eq!(counts(&db, job).await, [7, 2, 4, 1]);
}

#[tokio::test]
async fn each_repaired_message_is_counted() {
    let source = [1, 2].map(|n| msg(n).with("a.pdf", PDF, b"one"));
    let (db, fake, job) = pair(&[(INBOX, source.to_vec())], &[(INBOX, msgs([1, 2]))]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(folders(&db, job, "backfilled").await, "2");
    // Now its row is done, and the ledger knows the copy.
    fake.drop_files(NEW, INBOX, 1);
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(folders(&db, job, "backfilled").await, "1");
}

/// The message had arrived when the worker died, so it counts as copied and not as there before.
#[tokio::test]
async fn a_copy_that_a_worker_left_behind_counts_as_copied() {
    let (db, fake, job) = copied(&[(&["A"], vec![with_pdf()]), (&["B"], msgs([2]))]).await;
    let died =
        "update ledger set status = 'Writing' where folder_id = (select min(id) from folders)";
    let died = sqlx::query(died).execute(&db.pool).await.unwrap();
    assert_eq!(died.rows_affected(), 1);
    let block = fake.block("list_entries B");
    db.store.reconcile(db.me, job).await.unwrap();
    let look = shown(&db, job, block, [2, 1, 1, 0]);
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), look);
    assert_eq!(status, COMPLETED);
    assert_eq!(changes(&fake), ["write 1", "write 2"]);
}

/// The next claim of the same run leaves the copy of a failed repair to its row.
#[tokio::test]
async fn the_copy_of_a_failed_repair_answers_for_no_other_message() {
    let two = vec![with_pdf(), twin(2, 1)];
    let (db, fake, job) = pair(&[(INBOX, two)], &[(INBOX, msgs([1]))]).await;
    fake.fail("add_attachments 1", 1, invalid());
    fake.fail("write 2", 1, away());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(times(&fake, "write 2"), 2);
    assert_eq!(at_new(&fake, INBOX), ids([1, 1]));
    assert_eq!(counts(&db, job).await, [2, 1, 0, 1]);
}

#[tokio::test]
async fn whole_messages_that_are_stored_give_the_attempts_back() {
    let mail: &[(&[&str], _)] = &[(INBOX, msgs([1, 2]))];
    let (db, fake, job) = pair(mail, mail).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    point(&db, job, 0, "old").await;
    fake.remove(NEW, INBOX, 2);
    fake.fail("list_entries Inbox", 2, away());
    // The third attempt stores the new id of message 1 first.
    fake.fail("write 2", 1, away());
    three_attempts(&db, job).await;
    assert_eq!(run_to_end(&db, &fake, job).await, COMPLETED);
}

#[tokio::test]
async fn a_finished_repair_gives_the_attempts_back() {
    let mail: Vec<_> = (1..=6).map(|n| msg(n).with("a.pdf", PDF, b"one")).collect();
    let (db, fake, job) = pair(&[(INBOX, mail)], &[(INBOX, msgs(1..=6))]).await;
    for n in 1..=6 {
        fake.fail(&format!("add_attachments {n}"), 1, away());
    }
    three_attempts(&db, job).await;
    assert_eq!(run_to_end(&db, &fake, job).await, COMPLETED);
    assert_eq!(fake.added().len(), 6);
}

#[tokio::test]
async fn a_repair_that_nobody_can_check_is_not_repeated() {
    let (db, fake, job) = bare(with_pdf()).await;
    let block = fake.block("add_attachments 1");
    let transient = error(ErrorClass::Transient { retry_after: None }, "graph:503");
    fake.fail("add_attachments 1", 1, transient);
    db.store.reconcile(db.me, job).await.unwrap();
    let hide = async {
        block.reached().await;
        fake.hide_attachments();
        drop(block);
    };
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), hide);
    assert_eq!(status, PARTIAL);
    assert_eq!(row(&db, job, 1).await, "Failed graph:503");
    assert_eq!(times(&fake, "add_attachments 1"), 1);
}

/// Its copy lacks a file. The folder of the source shows the message, and each time it is opened it is not there. Nobody may
/// call that copy whole.
#[tokio::test]
async fn a_copy_that_lacks_a_file_fails_when_the_source_shows_the_message_and_does_not_give_it() {
    let gone = || error(ErrorClass::Gone, "graph:404:ErrorItemNotFound");
    let (db, fake, job) = bare(with_pdf()).await;
    fake.fail("open Inbox 1", usize::MAX, gone());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(changes(&fake), [""; 0]);
    assert_eq!(row(&db, job, 1).await, "Failed graph:404:ErrorItemNotFound");
    assert_eq!(times(&fake, "open Inbox 1"), 2);

    // Only the first answer was wrong, now or in the next run.
    for faults in [0, 1] {
        fake.fail("open Inbox 1", faults, gone());
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(row(&db, job, 1).await, "Migrated");
    }
    let (db, fake, job) = bare(with_pdf()).await;
    fake.fail("open Inbox 1", 1, gone());
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["add_attachments 1"]);

    // Nobody knows whether the folder shows it.
    let (db, fake, job) = bare(with_pdf()).await;
    fake.fail("open Inbox 1", usize::MAX, gone());
    let block = fake.block("open Inbox 1");
    db.store.reconcile(db.me, job).await.unwrap();
    let refuse = async {
        block.reached().await;
        let refused = error(ErrorClass::Rejected, "graph:400:x");
        fake.fail("list_messages Inbox", 1, refused);
        drop(block);
    };
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), refuse);
    assert_eq!(status, PARTIAL);
    assert_eq!(row(&db, job, 1).await, "Failed graph:400:x");
}

#[tokio::test]
async fn a_message_that_vanishes_at_the_source_changes_nothing() {
    // Its copy lacks a file, or there is no copy.
    for with_its_folder in [false, true] {
        let (db, fake, job) = bare(with_pdf()).await;
        let block = fake.block("open Inbox 1");
        db.store.reconcile(db.me, job).await.unwrap();
        let vanish = async {
            block.reached().await;
            if with_its_folder {
                fake.remove_folder(OLD, INBOX);
            } else {
                fake.remove(OLD, INBOX, 1);
            }
            drop(block);
        };
        let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), vanish);
        assert_eq!(status, COMPLETED);
        assert_eq!(changes(&fake), [""; 0]);
        assert_eq!(row(&db, job, 1).await, "Migrated");
    }

    let vanished = error(ErrorClass::Gone, "imap:message-gone");
    let (db, fake, job) = copied(&[(INBOX, msgs([1, 2]))]).await;
    fake.remove(NEW, INBOX, 1);
    fake.fail("open Inbox 1", 1, vanished);
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake).len(), 2);
    assert_eq!(row(&db, job, 1).await, "Skipped engine:source-gone");
}

#[tokio::test]
async fn a_failed_repair_leaves_no_id_in_a_row_that_was_written() {
    let (db, fake, job) = copied(&[(INBOX, vec![with_pdf()])]).await;
    fake.remove(NEW, INBOX, 1);
    fake.put(NEW, INBOX, msgs([1]));
    fake.fail("add_attachments 1", 1, invalid());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    // The next write would take it for half a message, and remove it.
    assert_eq!(ids_of_rows(&db, job).await, ["-"]);
    let run = "select string_agg(l.run_no::text, ' ') from ledger l
               join mailboxes m on m.id = l.mailbox_id where m.job_id = $1";
    assert_eq!(ask(&db, job, run).await, "2", "the run that failed");
    assert_eq!(rerun(&db, &fake, job).await, COMPLETED);
    assert_eq!(fake.files_of(NEW, INBOX, 1), names(&["a.pdf"]));
    let adds = ["write 1", "add_attachments 1", "add_attachments 1"];
    assert_eq!(changes(&fake), adds);
}

/// Text, date and files are those of message n, only the Message-ID is not.
fn twin(n: u32, like: u32) -> Msg {
    let Msg { message_id, .. } = msg(like);
    Msg {
        message_id,
        ..msg(n)
    }
}

/// Name and content of the files of message n at the destination, which has it once.
fn contents(fake: &Fake, n: u32) -> Vec<(String, Vec<u8>)> {
    let there = fake.everything_at(NEW).into_iter();
    let mut there = there
        .flat_map(|(_, copies)| copies)
        .filter(|copy| copy.n == n);
    let copy = there.next().unwrap();
    assert!(there.next().is_none(), "{n} is there twice");
    let names = copy.files.into_iter().map(Option::unwrap_or_default);
    names.zip(copy.bytes).collect()
}

const IMAGE: &str = "image.png";
const PNG_TYPE: &str = "image/png";

/// So many bytes, and different ones for each letter.
fn picture(letter: u8, size: usize) -> Vec<u8> {
    vec![letter; size]
}

/// Message 1 with these pictures, all with one name.
fn pictures(of: &[&[u8]]) -> Msg {
    let add = |msg: Msg, bytes: &&[u8]| msg.with(IMAGE, PNG_TYPE, bytes);
    of.iter().fold(msg(1), add)
}

#[tokio::test]
async fn of_two_files_with_one_name_the_missing_one_is_added() {
    let (a, b) = (picture(b'a', 10_000), picture(b'b', 30_000));
    for (there, missing) in [(&a, &b), (&b, &a)] {
        let copy = vec![pictures(&[there])];
        let (db, fake, job) = pair(&[(INBOX, vec![pictures(&[&a, &b])])], &[(INBOX, copy)]).await;
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        let both = [there, missing].map(|bytes| (IMAGE.to_owned(), bytes.clone()));
        assert_eq!(contents(&fake, 1), both);
        assert_at_rest(&db, &fake, job, "both").await;
    }
}

#[tokio::test]
async fn a_repair_that_broke_between_two_files_with_one_name_goes_on_with_the_second() {
    let (a, b) = (picture(b'a', 10_000), picture(b'b', 30_000));
    let (db, fake, job) = bare(pictures(&[&a, &b])).await;
    fake.stop_adding_after(1);
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    let both = [a, b].map(|bytes| (IMAGE.to_owned(), bytes));
    assert_eq!(contents(&fake, 1), both);
}

/// Their sizes are too near to each other, or the bytes are the same and it does not matter.
#[tokio::test]
async fn files_with_one_name_that_nobody_can_tell_apart_change_nothing() {
    let (a, b) = (picture(b'a', 10_000), picture(b'b', 10_010));
    let copy = vec![pictures(&[&a])];
    let (db, fake, job) = pair(&[(INBOX, vec![pictures(&[&a, &b])])], &[(INBOX, copy)]).await;
    for run in 1..=2 {
        let status = if run == 1 {
            reconcile(&db, &fake, job).await
        } else {
            rerun(&db, &fake, job).await
        };
        assert_eq!(status, PARTIAL);
        assert_eq!(row(&db, job, 1).await, DIFFER);
        assert_eq!(changes(&fake), [""; 0]);
    }

    let copy = vec![pictures(&[&a])];
    let (db, fake, job) = pair(&[(INBOX, vec![pictures(&[&a, &a])])], &[(INBOX, copy)]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(contents(&fake, 1).len(), 2);
}

#[tokio::test]
async fn a_damaged_file_does_not_bring_the_good_one_with_its_name_twice() {
    let mut source = pictures(&[&picture(b'a', 9_000), &picture(b'b', 30_000)]);
    let text = String::from_utf8(source.raw).unwrap();
    source.raw = text.replacen("YWFh", "!WFh", 1).into_bytes();
    let (db, fake, job) = bare(source).await;
    for run in 1..=2 {
        let status = if run == 1 {
            reconcile(&db, &fake, job).await
        } else {
            rerun(&db, &fake, job).await
        };
        assert_eq!(status, PARTIAL);
        let stored = "Failed engine:attachment-unreadable";
        assert_eq!(row(&db, job, 1).await, stored);
        let good = (IMAGE.to_owned(), picture(b'b', 30_000));
        assert_eq!(contents(&fake, 1), [good]);
    }
}

/// Which of the two is there, only their bytes could say.
#[tokio::test]
async fn a_damaged_file_is_not_compared_with_the_other_one_of_its_size() {
    let (a, b) = (picture(b'a', 10_000), picture(b'b', 10_010));
    for damaged in [&["YWFh"][..], &["YWFh", "YmJi"]] {
        let mut source = pictures(&[&a, &b]);
        let mut text = String::from_utf8(source.raw).unwrap();
        for good in damaged {
            text = text.replacen(good, &format!("!{}", &good[1..]), 1);
        }
        source.raw = text.into_bytes();
        let copy = vec![pictures(&[&b])];
        let (db, fake, job) = pair(&[(INBOX, vec![source])], &[(INBOX, copy)]).await;
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
        assert_eq!(row(&db, job, 1).await, DIFFER, "{damaged:?}");
        assert_eq!(changes(&fake), [""; 0]);
    }
}

#[tokio::test]
async fn attachments_that_only_differ_are_left_alone_and_named() {
    let pdfs = with_pdf().with("b.pdf", PDF, b"two");
    let cases = [
        // One is renamed, the other one is missing, and nothing says which.
        (pdfs, msg(1).with("c.pdf", PDF, b"two"), PARTIAL),
        // A footer in the place of the file.
        (
            with_pdf(),
            msg(1).with("ATT00001.txt", "text/plain", b"footer"),
            PARTIAL,
        ),
        // As large as the encoded file, which is all that a listing knows.
        (
            msg(1).with("a.pdf", PDF, &vec![b'a'; 100_000]),
            msg(1).with("b.pdf", PDF, &vec![b'b'; 135_000]),
            PARTIAL,
        ),
        // One more is no loss.
        (
            with_pdf(),
            with_pdf().with("ATT00001.txt", "text/plain", b"footer"),
            COMPLETED,
        ),
    ];
    for (source, copy, status) in cases {
        let (db, fake, job) = pair(&[(INBOX, vec![source])], &[(INBOX, vec![copy])]).await;
        assert_eq!(reconcile(&db, &fake, job).await, status);
        assert_eq!(changes(&fake), [""; 0]);
        let stored = if status == PARTIAL {
            DIFFER
        } else {
            "Migrated"
        };
        assert_eq!(row(&db, job, 1).await, stored);
    }
}

#[tokio::test]
async fn a_renamed_file_is_not_added_again() {
    let plan = |name| msg(1).with(name, PDF, b"PLAN");
    let source = vec![plan("Q1: plan.pdf").with("budget.xlsx", "application/x", b"BUDGET")];
    let there = vec![plan("Q1_ plan.pdf")];
    let (db, fake, job) = pair(&[(INBOX, source)], &[(INBOX, there)]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    let whole = [
        ("Q1_ plan.pdf", b"PLAN".to_vec()),
        ("budget.xlsx", b"BUDGET".to_vec()),
    ];
    let whole = whole.map(|(name, bytes)| (name.to_owned(), bytes));
    assert_eq!(contents(&fake, 1), whole);
}

/// Three files with one name. The tool kept the small one, under another name. Once the two large ones are added,
/// nobody knows which of them is which, but the copy is whole.
#[tokio::test]
async fn a_copy_that_was_made_whole_stays_so_when_two_files_look_alike() {
    let (one, small, two) = (picture(1, 60_000), picture(2, 40), picture(3, 60_000));
    let source = pictures(&[&one, &small, &two]);
    let there = msg(1).with("renamed.png", PNG_TYPE, &small);
    let (db, fake, job) = pair(&[(INBOX, vec![source])], &[(INBOX, vec![there])]).await;
    for _ in 0..3 {
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(changes(&fake), ["add_attachments 1"]);
    }
    let whole = [("renamed.png", small), (IMAGE, one), (IMAGE, two)];
    let whole = whole.map(|(name, bytes)| (name.to_owned(), bytes));
    assert_eq!(contents(&fake, 1), whole);
}

#[tokio::test]
async fn parts_that_a_mail_server_takes_in_are_not_missing() {
    let mixed = |parts: &str| {
        format!(
            "Content-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\n{HELLO}\r\n{parts}--m--\r\n"
        )
    };
    let part = |kind: &str| format!("--m\r\nContent-Type: {kind}\r\n\r\nabc\r\n");
    let original = part("message/rfc822");
    let bounce = mixed(&(part("message/delivery-status") + &original));
    let bounce = bounce.replace(
        "multipart/mixed",
        "multipart/report; report-type=delivery-status",
    );
    let apple = format!(
        "{}--m\r\n{A_PDF}\r\n",
        part("application/applefile; name=\"a.pdf\"")
    );
    let source = vec![
        mime_mail(1, &bounce),
        mime_mail(2, &mixed(&part("message/disposition-notification"))),
        mime_mail(3, &mixed(&part("message/global-delivery-status"))),
        mime_mail(4, &mixed(&part("message/global-disposition-notification"))),
        mime_mail(
            5,
            &mixed(&part("Application/MS-TNEF; name=\"winmail.dat\"")),
        ),
        mime_mail(
            6,
            &mixed(&(part("text/calendar") + &part("application/ics; name=\"i.ics\""))),
        ),
        mime_mail(7, &mixed(&apple)),
    ];
    let mut there = msgs(1..=6);
    there.push(msg(7).with("a.pdf", PDF, b"one"));
    let (db, fake, job) = pair(&[(INBOX, source)], &[(INBOX, there)]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), [""; 0]);
    // Only the bounce, because its listing does not say that it is one.
    let opened = fake
        .journal()
        .into_iter()
        .filter(|call| call.starts_with("open "));
    assert_eq!(opened.collect::<Vec<_>>(), ["open Inbox 1"]);
}

/// Our key says that the copy was complete.
#[tokio::test]
async fn what_the_user_took_out_of_our_copy_stays_out() {
    let (db, fake, job) =
        copied(&[(INBOX, vec![with_pdf(), msg(2).with("b.pdf", PDF, b"b")])]).await;
    fake.drop_files(NEW, INBOX, 1);
    fake.drop_files(NEW, INBOX, 2);
    fake.move_to(NEW, INBOX, 2, &["Projects"]);
    assert_at_rest(&db, &fake, job, "taken out").await;
    let asked = |call: &String| call.starts_with("attachments_of");
    assert!(!fake.journal().iter().any(asked));
}

/// The first claim ends after its listing, and the next one does not see the message, or not the folder.
#[tokio::test]
async fn a_message_that_the_second_listing_does_not_show_is_opened() {
    for (call, class) in [
        ("list_messages Inbox 1", ErrorClass::Rejected),
        ("list_messages Inbox", ErrorClass::Gone),
    ] {
        for (source, status, stored) in [
            (with_pdf(), COMPLETED, "Migrated"),
            (msg(1), COMPLETED, "Migrated"),
            (with_pdf(), PARTIAL, "Failed imap:command-no"),
        ] {
            let has_file = source.raw != msg(1).raw;
            let (db, fake, job) = bare(source).await;
            let block = fake.block("list_entries Inbox");
            fake.fail("list_entries Inbox", 1, away());
            if status == PARTIAL {
                let refused = error(ErrorClass::Rejected, "imap:command-no");
                fake.fail("open Inbox 1", 1, refused);
            }
            db.store.reconcile(db.me, job).await.unwrap();
            let hide = async {
                block.reached().await;
                fake.fail(call, 1, error(class, "imap:test"));
                drop(block);
            };
            let (now, ()) = tokio::join!(run_to_end(&db, &fake, job), hide);
            assert_eq!(now, status, "{call}");
            assert_eq!(row(&db, job, 1).await, stored, "{call}");
            let files = usize::from(has_file && status == COMPLETED);
            assert_eq!(contents(&fake, 1).len(), files, "{call}");
        }
    }
}

// ---------- several messages with one Message-ID ----------

/// Message 1 with one file, and message 2 with the same Message-ID and none.
fn direct_and_list() -> [Msg; 2] {
    [with_pdf(), twin(2, 1)]
}

/// All of them were received in the same second.
fn at_once<const N: usize>(messages: [Msg; N]) -> [Msg; N] {
    let received = msg(1).received;
    messages.map(|msg| Msg { received, ..msg })
}

#[tokio::test]
async fn complete_twins_in_another_order_stay_as_they_are() {
    let other = twin(2, 1).with("b.pdf", PDF, b"two");
    let more = [with_pdf().with("a2.pdf", PDF, b"a2"), other.clone()];
    for twins in [
        direct_and_list(),
        at_once(direct_and_list()),
        more.clone(),
        at_once(more),
        at_once([with_pdf(), other]),
    ] {
        let there: Vec<_> = twins.iter().rev().cloned().collect();
        let (db, fake, job) = pair(&[(INBOX, twins.to_vec())], &[(INBOX, there)]).await;
        assert_at_rest(&db, &fake, job, "twins").await;
        assert_at_rest(&db, &fake, job, "twins again").await;
        // Each row has the copy of its own message.
        let copies = fake.everything_at(NEW).remove(0).1;
        let own = |n: u32| copies.iter().find(|copy| copy.n == n).unwrap().id.clone();
        assert_eq!(ids_of_rows(&db, job).await, [own(1), own(2)]);
    }
}

#[tokio::test]
async fn merged_twins_never_get_the_file_of_the_other() {
    for [direct, list] in [direct_and_list(), at_once(direct_and_list())] {
        let source: &[(&[&str], _)] = &[
            (&["A:B"], vec![direct.clone()]),
            (&["A?B"], vec![list.clone()]),
        ];
        let (db, fake) = (db().await, Fake::new());
        for (folder, messages) in source {
            fake.put(OLD, folder, messages.clone());
        }
        fake.put(NEW, TWO, vec![list, direct]);
        let job = approved(&db, &[A]).await;
        db.store.cancel(db.me, job).await.unwrap();
        assert_at_rest(&db, &fake, job, "merged").await;
    }
}

#[tokio::test]
async fn of_two_twins_the_missing_one_is_copied() {
    // The date says which one is there.
    for (twins, there) in [
        ([msg(1), twin(2, 1)], 2),
        (direct_and_list(), 2),
        (direct_and_list(), 1),
    ] {
        let copy = twins[there - 1].clone();
        let (db, fake, job) = pair(&[(INBOX, twins.to_vec())], &[(INBOX, vec![copy])]).await;
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(changes(&fake), [format!("write {}", 3 - there)]);
        let files = |n| contents(&fake, n);
        let has_file = twins[0].raw != msg(1).raw;
        let pdf = has_file.then(|| ("a.pdf".to_owned(), b"one".to_vec()));
        assert_eq!((files(1), files(2)), (pdf.into_iter().collect(), vec![]));
        assert_at_rest(&db, &fake, job, "both").await;
    }
}

/// Date and files do not tell whose copy the entries are.
#[tokio::test]
async fn twins_that_nobody_can_tell_apart_are_left_alone_and_named() {
    let [direct, list] = at_once(direct_and_list());
    let bare = |n: u32| Msg {
        received: msg(9).received,
        ..twin(n, 1)
    };
    for there in [vec![bare(1), bare(2)], vec![bare(2)]] {
        let source = vec![direct.clone(), list.clone(), msg(3)];
        let (db, fake, job) = pair(&[(INBOX, source)], &[(INBOX, there)]).await;
        let before = fake.everything_at(NEW);
        for run in 1..=2 {
            let status = if run == 1 {
                reconcile(&db, &fake, job).await
            } else {
                rerun(&db, &fake, job).await
            };
            assert_eq!(status, PARTIAL);
            assert_eq!(changes(&fake), ["write 3"]);
            assert_eq!(row(&db, job, 1).await, SAME_ID);
            assert_eq!(row(&db, job, 2).await, SAME_ID);
            assert_eq!(counts(&db, job).await[3], 2);
        }
        let mut after = fake.everything_at(NEW);
        after[0].1.pop();
        assert_eq!(after, before);
    }
}

/// The rows that failed hold no copy, and one entry is not taken for the copy of the one that is left.
#[tokio::test]
async fn a_stop_does_not_make_twins_certain() {
    let source = at_once(direct_and_list()).to_vec();
    let copy = Msg {
        received: msg(9).received,
        ..msg(1)
    };
    let mail: &[(&[&str], _)] = &[(INBOX, [source, msgs([3])].concat())];
    let there: &[(&[&str], _)] = &[(INBOX, vec![copy])];
    let (db, fake, job) = pair(mail, there).await;
    fake.fail("write 3", 1, away());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(changes(&fake), ["write 3", "write 3"]);
    for n in [1, 2] {
        assert_eq!(row(&db, job, n).await, SAME_ID);
    }

    // The database refuses to store the second one, once.
    let (db, fake, job) = pair(mail, there).await;
    let refuse = "create sequence failures;
         create function refuse() returns trigger language plpgsql as $$ begin
             if nextval('failures') = 2 then raise exception 'away'; end if; return null; end $$;
         create constraint trigger refused after update on ledger deferrable initially deferred
             for each row when (new.status = 'Failed') execute function refuse()";
    sqlx::raw_sql(refuse).execute(&db.pool).await.unwrap();
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    for n in [1, 2] {
        assert_eq!(row(&db, job, n).await, SAME_ID);
    }
}

/// The next write must know the draft that an earlier one left.
#[tokio::test]
async fn a_row_that_is_left_alone_keeps_its_draft() {
    let source = at_once(direct_and_list()).to_vec();
    let copy = Msg {
        received: msg(9).received,
        ..msg(1)
    };
    let (db, fake, job) = pair(&[(INBOX, source)], &[(INBOX, vec![copy])]).await;
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    point(&db, job, 0, "draft").await;
    let write = "update ledger set attempts = 1 where dest_id = 'draft'";
    sqlx::query(write).execute(&db.pool).await.unwrap();
    assert_eq!(rerun(&db, &fake, job).await, PARTIAL);
    assert_eq!(row(&db, job, 1).await, SAME_ID);
    assert_eq!(ids_of_rows(&db, job).await, ["draft", "-"]);
}

/// Where copies have our key, a refusal can leave half a message in Drafts. Only the id in the row tells the next write of it.
#[tokio::test]
async fn a_refused_message_keeps_its_draft() {
    let (db, fake, job) = pair(&[(INBOX, msgs([1]))], &[]).await;
    let refused = error(ErrorClass::Rejected, "graph:400:x");
    fake.fail("answer to write 1", 1, refused);
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    let row = "select attempts || ' ' || dest_id from ledger l join mailboxes m on m.id = l.mailbox_id where m.job_id = $1";
    assert_eq!(ask(&db, job, row).await, "1 id-1");
}

/// Both came in one second, and the server does not say what one of the copies holds.
#[tokio::test]
async fn twins_whose_files_the_server_does_not_show_are_left_alone() {
    let source = at_once(direct_and_list()).to_vec();
    let there: Vec<_> = source.iter().rev().cloned().collect();
    for class in [ErrorClass::Rejected, ErrorClass::Gone] {
        let mail: &[(&[&str], _)] = &[(INBOX, [source.clone(), msgs([3])].concat())];
        let (db, fake, job) = pair(mail, &[(INBOX, there.clone())]).await;
        fake.fail("attachments_of 1", 9, error(class, "graph:test"));
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
        assert_eq!(changes(&fake), ["write 3"]);
        // The files of the second one are known, but not whether they are its own.
        for n in [1, 2] {
            assert_eq!(row(&db, job, n).await, SAME_ID);
        }
    }
}

#[tokio::test]
async fn equal_messages_need_no_more_than_their_number() {
    // Any of them is right: 3 at the source, and 2 copies.
    let equal = |n| Msg { n, ..with_pdf() };
    let source = vec![equal(1), equal(2), equal(3)];
    let bare = Msg { n: 12, ..msg(1) };
    let there = vec![equal(11), equal(12)];
    let (db, fake, job) = pair(&[(INBOX, source.clone())], &[(INBOX, there)]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake).len(), 1);
    let copies = fake.everything_at(NEW).remove(0).1;
    assert_eq!(copies.len(), 3);
    assert!(copies.iter().all(|copy| copy.bytes == [b"one"]));
    assert_at_rest(&db, &fake, job, "equal").await;

    // One of the copies lacks its file, and nobody knows whether it is one.
    let there = vec![equal(11), bare];
    let (db, fake, job) = pair(&[(INBOX, source)], &[(INBOX, there)]).await;
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(changes(&fake), [""; 0]);
    assert_eq!(counts(&db, job).await, [3, 0, 1, 2]);
}

/// Another text. Messages that have all but their text in common count as equal.
fn resized(msg: Msg) -> Msg {
    let size = Some(9);
    Msg { size, ..msg }
}

/// The message as another tool or a person stored it at another time.
fn dated(msg: Msg, like: u32) -> Msg {
    let received = common::msg(like).received;
    Msg { received, ..msg }
}

/// The id of entry n at the destination.
fn id_of(fake: &Fake, n: u32) -> String {
    let there = fake.everything_at(NEW).into_iter();
    let mut there = there.flat_map(|(_, copies)| copies);
    there.find(|copy| copy.n == n).unwrap().id
}

/// The copy of another tool. It has a number of its own.
fn entry(n: u32, msg: Msg) -> Msg {
    Msg { n, ..msg }
}

/// Two source folders that become one. The plan is approved, and nothing is copied yet.
async fn into_one(
    folders: [&str; 2],
    mail: [Vec<Msg>; 2],
    there: Vec<Msg>,
) -> (Db, Arc<Fake>, Uuid) {
    let (db, fake) = (db().await, Fake::new());
    for (folder, mail) in folders.iter().zip(mail) {
        fake.put(OLD, &[folder], mail);
    }
    fake.put(NEW, TWO, there);
    let job = approved(&db, &[A]).await;
    db.store.cancel(db.me, job).await.unwrap();
    (db, fake, job)
}

const PAIR: [&str; 2] = ["A:B", "A?B"];

/// Both mailboxes are whole, so nothing may change. Any order, and each date that a tool can give.
#[tokio::test]
async fn whole_twins_of_two_folders_stay_as_they_are() {
    let turned = |[one, two]: [Msg; 2], turn| if turn { [two, one] } else { [one, two] };
    for (twins, keeps_dates) in [
        (direct_and_list(), true),
        (at_once(direct_and_list()), true),
        (direct_and_list(), false),
    ] {
        for (source, dest) in [(false, false), (false, true), (true, false), (true, true)] {
            let there = turned(twins.clone(), dest).to_vec().into_iter().zip(50..);
            let there = there.map(|(msg, n)| if keeps_dates { msg } else { dated(msg, n) });
            let mail = turned(twins.clone(), source).map(|msg| vec![msg]);
            let (db, fake, job) = into_one(PAIR, mail, there.collect()).await;
            let what = format!("dates {keeps_dates}, turned {source} {dest}");
            assert_at_rest(&db, &fake, job, &what).await;
            assert_at_rest(&db, &fake, job, &what).await;
        }
    }
}

/// The same with all kinds of files, and a tool that gave each copy its own date.
#[tokio::test]
async fn whole_twins_with_any_files_and_no_dates_stay_as_they_are() {
    let kinds = |n: u32| {
        [[false, false], [true, false], [false, true], [true, true]].map(|has| {
            let names = ["a.pdf", "b.pdf"]
                .into_iter()
                .zip(has)
                .filter(|file| file.1);
            names.fold(twin(n, 1), |msg, (name, _)| {
                msg.with(name, PDF, format!("{name} of {n}").as_bytes())
            })
        })
    };
    for one in kinds(1) {
        for two in kinds(2) {
            for turn in [false, true] {
                let mut there = vec![dated(one.clone(), 50), dated(two.clone(), 51)];
                if turn {
                    there.reverse();
                }
                let mail = [vec![one.clone()], vec![two.clone()]];
                let (db, fake, job) = into_one(PAIR, mail, there).await;
                assert_at_rest(&db, &fake, job, &format!("{:?} {:?}", one.size, two.size)).await;
            }
        }
    }
}

/// The destination takes both names for one folder, and the ledger has the two spellings.
#[tokio::test]
async fn twins_are_one_group_when_the_names_of_their_folders_differ_only_in_case() {
    let [direct, list] = direct_and_list();
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["Work"], vec![direct]);
    fake.put(OLD, &["work"], vec![list.clone()]);
    fake.put(NEW, &["Work"], vec![dated(list, 50)]);
    let job = approved(&db, &[A]).await;
    db.store.cancel(db.me, job).await.unwrap();
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(changes(&fake), [""; 0]);
    let spelled = folders(&db, job, "dest_path").await;
    assert_eq!(spelled, r#"["Work"] ["work"]"#);
}

/// Two source folders become one, and only the message of the list is there, with its own date.
#[tokio::test]
async fn the_missing_twin_of_the_other_folder_is_copied() {
    let [direct, list] = direct_and_list();
    let mail = [vec![direct], vec![list.clone()]];
    let (db, fake, job) = into_one(PAIR, mail, vec![list]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["write 1"]);
    assert_eq!(contents(&fake, 2), []);
    assert_at_rest(&db, &fake, job, "both").await;
}

/// Both are whole at both ends. The first run knows only one of them.
#[tokio::test]
async fn a_twin_that_a_later_run_finds_changes_nothing() {
    for keeps_dates in [true, false] {
        for is_unreadable in [true, false] {
            for turn in [false, true] {
                let [one, two] = direct_and_list();
                let mut there = vec![one.clone(), two.clone()];
                if !keeps_dates {
                    there = vec![dated(one.clone(), 50), dated(two.clone(), 51)];
                }
                if turn {
                    there.reverse();
                }
                let mut first = vec![two];
                first.extend(is_unreadable.then(|| one.clone()));
                let (db, fake, job) = pair(&[(INBOX, first)], &[(INBOX, there)]).await;
                if is_unreadable {
                    let refused = error(ErrorClass::Rejected, "imap:command-no");
                    fake.fail("list_messages Inbox 1", 1, refused);
                }
                reconcile(&db, &fake, job).await;
                if !is_unreadable {
                    fake.put(OLD, INBOX, vec![one]);
                }
                let what =
                    format!("dates {keeps_dates}, unreadable {is_unreadable}, turned {turn}");
                assert_at_rest(&db, &fake, job, &what).await;
            }
        }
    }
}

/// One twin is there in two copies, whole or not, and all of them have its date. So the other one is missing.
#[tokio::test]
async fn a_twin_is_missing_when_every_entry_has_the_date_of_the_other() {
    let direct = with_pdf();
    let list = twin(2, 1).with("b.pdf", PDF, b"two");
    for (twins, there) in [
        ([with_pdf(), twin(2, 1)], [with_pdf(), with_pdf()]),
        ([msg(1), twin(2, 1)], [msg(1), msg(1)]),
        ([direct.clone(), list.clone()], [with_pdf(), msg(1)]),
        // By hand, after a tool that had left out the files.
        ([direct, list], [msg(1), with_pdf()]),
    ] {
        let there = there.into_iter().zip([11, 12]);
        let there: Vec<_> = there.map(|(msg, n)| Msg { n, ..msg }).collect();
        let (db, fake, job) = pair(&[(INBOX, twins.to_vec())], &[(INBOX, there)]).await;
        let before = [contents(&fake, 11), contents(&fake, 12)];
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(changes(&fake), ["write 2"]);
        assert_eq!([contents(&fake, 11), contents(&fake, 12)], before);
        assert_at_rest(&db, &fake, job, "both").await;
    }
}

/// Another tool copied message 1, then our job copied it again, and the copy of its twin failed.
#[tokio::test]
async fn the_copy_of_a_tool_beside_our_own_is_not_taken_for_the_twin() {
    // The dates are kept, or lost, or both messages came in one second.
    for (twins, date, status) in [
        ([msg(1), twin(2, 1)], 1, COMPLETED),
        (
            [msg(1), twin(2, 1).with("b.pdf", PDF, b"two")],
            1,
            COMPLETED,
        ),
        ([msg(1), twin(2, 1)], 50, PARTIAL),
        (at_once([msg(1), resized(twin(2, 1))]), 1, PARTIAL),
    ] {
        let (db, fake) = (db().await, Fake::new());
        fake.put(OLD, INBOX, twins.to_vec());
        fake.put(
            NEW,
            INBOX,
            vec![Msg {
                n: 11,
                ..dated(msg(1), date)
            }],
        );
        let job = approved(&db, &[A]).await;
        fake.fail("write 2", 1, invalid());
        assert_eq!(run_to_end(&db, &fake, job).await, PARTIAL);
        assert_eq!(reconcile(&db, &fake, job).await, status);
        let again = usize::from(status == COMPLETED);
        assert_eq!(times(&fake, "write 2"), 1 + again);
        assert_eq!(contents(&fake, 11), []);
        if status == PARTIAL {
            assert_eq!(row(&db, job, 2).await, SAME_ID);
        }
    }
}

/// Two messages of one second with the same files and other texts, and one copy. Nobody knows whose it is.
#[tokio::test]
async fn one_copy_for_two_messages_of_one_second_is_unclear() {
    for merged in [false, true] {
        let [one, two] = at_once([msg(1), resized(twin(2, 1))]);
        let copy = Msg {
            n: 12,
            ..two.clone()
        };
        let (db, fake, job) = if merged {
            into_one(PAIR, [vec![one], vec![two]], vec![copy]).await
        } else {
            let (one, there) = (vec![one, two], [(INBOX, vec![copy])]);
            pair(&[(INBOX, one)], &there).await
        };
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
        assert_eq!(changes(&fake), [""; 0], "{merged}");
        for n in [1, 2] {
            assert_eq!(row(&db, job, n).await, SAME_ID, "{merged}");
        }
    }
}

/// Both copies lack files. That of the first message now has the same names as the second message.
#[tokio::test]
async fn a_copy_that_lost_a_file_is_not_taken_for_its_twin() {
    let one = msg(1).with("a.pdf", PDF, b"1").with("b.pdf", PDF, b"2");
    let [one, two] = at_once([one, twin(2, 1).with("a.pdf", PDF, b"3")]);
    let there = [&one, &two].map(|msg| Msg {
        n: msg.n + 10,
        ..msg.clone()
    });
    let (db, fake, job) = pair(&[(INBOX, vec![one, two])], &[(INBOX, there.to_vec())]).await;
    fake.keep_files(NEW, INBOX, 11, |at| at == 0);
    fake.drop_files(NEW, INBOX, 12);
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(changes(&fake), [""; 0]);
    for n in [1, 2] {
        assert_eq!(row(&db, job, n).await, SAME_ID);
    }
}

/// The same in two folders. What the message of the other folder holds is not known, so the warning can be at
/// the wrong one of the two. But there is one, and nothing is changed.
#[tokio::test]
async fn limit_the_warning_can_be_at_the_twin_of_the_other_folder() {
    let two = twin(2, 1).with("a.pdf", PDF, b"2").with("b.pdf", PDF, b"3");
    for turn in [false, true] {
        let mut mail = at_once([with_pdf(), two.clone()]).map(|msg| vec![msg]);
        let there = [&mail[0][0], &mail[1][0]].map(|msg| Msg {
            n: msg.n + 10,
            ..msg.clone()
        });
        if turn {
            mail.reverse();
        }
        let (db, fake, job) = into_one(PAIR, mail, there.to_vec()).await;
        fake.drop_files(NEW, &["A_B"], 11);
        fake.keep_files(NEW, &["A_B"], 12, |at| at == 0);
        for _ in 0..2 {
            assert_eq!(reconcile(&db, &fake, job).await, PARTIAL, "{turn}");
            assert_eq!(changes(&fake), [""; 0], "{turn}");
            assert_eq!(row(&db, job, 2).await, SAME_ID, "{turn}");
        }
    }
}

/// The copy of a twin has its date and lacks its file. So has one that a row holds from an earlier run.
#[tokio::test]
async fn a_copy_of_a_twin_is_never_repaired() {
    let two = twin(2, 1).with("b.pdf", PDF, b"two");
    let twins = vec![with_pdf(), two.clone()];
    for held in [false, true] {
        let first = if held { with_pdf() } else { msg(1) };
        let there = vec![first, two.clone()];
        let (db, fake, job) = pair(&[(INBOX, twins.clone())], &[(INBOX, there)]).await;
        if held {
            assert_at_rest(&db, &fake, job, "whole").await;
            fake.drop_files(NEW, INBOX, 1);
        }
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
        assert_eq!(changes(&fake), [""; 0]);
        assert_eq!(row(&db, job, 1).await, SAME_ID);
        assert_eq!(row(&db, job, 2).await, "Migrated");
    }
}

/// The run ends in the first folder, after the look at all of them. Of the two entries of message 1 nobody knows
/// yet which one is its copy.
#[tokio::test]
async fn the_look_at_all_folders_stores_only_what_is_certain() {
    let entry = |n| Msg { n, ..msg(1) };
    let mail: &[(&[&str], _)] = &[(&["A"], msgs([3])), (&["B"], msgs([1, 2]))];
    let there: &[(&[&str], _)] = &[(&["B"], vec![entry(11), entry(12), msg(2)])];
    let (db, fake, job) = pair(mail, there).await;
    fake.fail("write 3", 1, error(ErrorClass::Fatal, "graph:test"));
    assert_eq!(reconcile(&db, &fake, job).await, JobStatus::Failed);
    let ids = ids_of_rows(&db, job).await;
    assert_eq!((&*ids[1], &ids[2][..4]), ("-", "put-"), "{ids:?}");
}

/// One message and two entries with its Message-ID. Only a whole one can be its copy.
#[tokio::test]
async fn a_message_with_two_entries_is_not_repaired() {
    for (there, stored) in [
        ([entry(11, msg(1)), entry(12, with_pdf())], "Migrated"),
        ([entry(11, msg(1)), entry(12, msg(1))], SAME_ID),
    ] {
        let there = &[(INBOX, there.to_vec())];
        let (db, fake, job) = pair(&[(INBOX, vec![with_pdf()])], there).await;
        reconcile(&db, &fake, job).await;
        assert_eq!(changes(&fake), [""; 0]);
        assert_eq!(row(&db, job, 1).await, stored);
    }
    // The row holds one of them since an earlier run.
    let (db, fake, job) = pair(&[(INBOX, vec![with_pdf()])], &[(INBOX, vec![with_pdf()])]).await;
    assert_at_rest(&db, &fake, job, "whole").await;
    fake.drop_files(NEW, INBOX, 1);
    fake.put(NEW, INBOX, vec![entry(11, msg(1))]);
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(changes(&fake), [""; 0]);
    assert_eq!(row(&db, job, 1).await, SAME_ID);
}

/// The first row failed and holds its copy, so the same message of the other folder needs one of its own.
#[tokio::test]
async fn the_copy_of_a_row_that_failed_is_not_given_to_another_folder() {
    let [one, two] = [with_pdf(), Msg { n: 2, ..with_pdf() }];
    let mail = [vec![one.clone()], vec![]];
    let (db, fake, job) = into_one(PAIR, mail, vec![one]).await;
    assert_at_rest(&db, &fake, job, "first").await;
    let id = ids_of_rows(&db, job).await.remove(0);
    fake.put(OLD, &["A?B"], vec![two]);
    // Its copy cannot be read for a moment.
    fake.fail("attachments_of 1", 1, invalid());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(changes(&fake), ["write 2"]);
    let held = ids_of_rows(&db, job).await;
    assert!(held[0] == id && held[1] != id, "{held:?}");
}

// What the program does not know of: a twin that it cannot read, or that goes to another folder.

fn unreadable() -> MailError {
    error(ErrorClass::Rejected, "imap:command-no")
}

/// The only entry is the copy of message 2, and message 1 has a file. In the first run the source shows only
/// message 1: it refuses the folder of the other one, or cannot read it.
#[tokio::test]
async fn a_file_is_not_added_while_a_twin_cannot_be_read() {
    for keeps_dates in [true, false] {
        for story in ["one folder", "first", "last", "one message of the last"] {
            let what = format!("{story}, dates {keeps_dates}");
            let [one, two] = direct_and_list();
            let day = if keeps_dates { 2 } else { 50 };
            let there = vec![entry(12, dated(two.clone(), day))];
            let (db, fake, job) = if story == "one folder" {
                let (db, fake, job) = pair(&[(INBOX, vec![one, two])], &[(INBOX, there)]).await;
                fake.fail("list_messages Inbox 2", 1, unreadable());
                (db, fake, job)
            } else {
                let [first, last] = PAIR;
                let folders = if story == "first" {
                    [last, first]
                } else {
                    PAIR
                };
                let (db, fake, job) = into_one(folders, [vec![one], vec![two]], there).await;
                let message = if story.contains("message") { " 2" } else { "" };
                let call = format!("list_messages {}{message}", folders[1]);
                fake.fail(&call, 1, unreadable());
                (db, fake, job)
            };
            assert_eq!(reconcile(&db, &fake, job).await, PARTIAL, "{what}");
            assert_eq!(changes(&fake), [""; 0], "{what}");
            assert_eq!(row(&db, job, 1).await, SAME_ID, "{what}");
            assert!(!ids_of_rows(&db, job).await.contains(&id_of(&fake, 12)));
            // All can be read now. With their dates the two are told apart.
            let (status, written) = if keeps_dates {
                (COMPLETED, vec!["write 1"])
            } else {
                (PARTIAL, vec![])
            };
            for _ in 0..2 {
                assert_eq!(reconcile(&db, &fake, job).await, status, "{what}");
                assert_eq!(changes(&fake), written, "{what}");
            }
            assert_eq!(contents(&fake, 12), [], "{what}");
        }
    }
}

/// The same for ever, and also after the message with the unknown identity has left the source.
#[tokio::test]
async fn a_twin_that_can_never_be_read_keeps_the_file_out_of_its_copy() {
    let [one, two] = direct_and_list();
    let there = vec![entry(12, two.clone())];
    let (db, fake, job) = pair(&[(INBOX, vec![one, two])], &[(INBOX, there)]).await;
    fake.fail("list_messages Inbox 2", usize::MAX, unreadable());
    for run in 1..=3 {
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL, "{run}");
        assert_eq!(changes(&fake), [""; 0], "{run}");
        assert_eq!(row(&db, job, 1).await, SAME_ID, "{run}");
        if run == 2 {
            fake.remove(OLD, INBOX, 2);
        }
    }
}

/// An unreadable message holds up no other one: a copy with the second of its message is repaired.
#[tokio::test]
async fn a_copy_with_the_second_of_its_message_is_repaired_beside_an_unreadable_one() {
    let mail: &[(&[&str], _)] = &[(INBOX, vec![with_pdf(), msg(2)])];
    let (db, fake, job) = pair(mail, &[(INBOX, msgs([1]))]).await;
    fake.fail("list_messages Inbox 2", 1, unreadable());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(changes(&fake), ["add_attachments 1"]);
    assert_eq!(row(&db, job, 1).await, "Migrated");
}

/// Message 2 goes to another folder, and its only copy lies here. That copy has its second: so message 1 is missing.
/// When the other folder comes first, message 2 has our copy already.
#[tokio::test]
async fn a_file_is_not_added_to_the_copy_of_a_twin_that_goes_to_another_folder() {
    for [one, two] in [
        [msg(1), twin(2, 1)],
        direct_and_list(),
        [
            with_pdf(),
            twin(2, 1).with("a.pdf", PDF, b"of the other one"),
        ],
    ] {
        for order in [["write 1", "write 2"], ["write 2", "write 1"]] {
            let mut mail: [(&[&str], _); 2] =
                [(&["A"], vec![one.clone()]), (&["B"], vec![two.clone()])];
            if order[0] == "write 2" {
                mail.reverse();
            }
            let (db, fake, job) = pair(&mail, &[(&["A"], vec![entry(12, two.clone())])]).await;
            let before = contents(&fake, 12);
            for _ in 0..2 {
                assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
                assert_eq!(changes(&fake), order);
            }
            assert_eq!(contents(&fake, 12), before);
        }
    }
}

/// The same, but the copy has no second that tells. It also is so once message 2 has left the source.
#[tokio::test]
async fn a_known_twin_of_another_folder_keeps_the_file_out_of_a_copy_without_its_date() {
    let [one, two] = direct_and_list();
    let mail: &[(&[&str], _)] = &[(INBOX, vec![one]), (&["Lists"], vec![two.clone()])];
    let there = vec![entry(12, dated(two, 50))];
    let (db, fake, job) = pair(mail, &[(INBOX, there)]).await;
    fake.fail("write 2", 1, invalid());
    for run in 1..=3 {
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL, "{run}");
        assert_eq!(changes(&fake), ["write 2"], "{run}");
        assert_eq!(row(&db, job, 1).await, SAME_ID, "{run}");
        assert_eq!(ids_of_rows(&db, job).await[0], "-", "{run}");
        if run == 1 {
            fake.remove(OLD, &["Lists"], 2);
        }
    }
    assert_eq!(contents(&fake, 12), []);
}

/// A half copy, from a write that was cut off, is no copy of message 2. Here it is one of its row only.
#[tokio::test]
async fn a_twin_of_another_folder_with_a_draft_has_no_copy() {
    let two = twin(2, 1);
    let mail: &[(&[&str], _)] = &[(INBOX, msgs([1])), (&["Lists"], vec![two.clone()])];
    let (db, fake, job) = pair(mail, &[(INBOX, vec![entry(12, two)])]).await;
    let failed = "create function failed() returns trigger language plpgsql as $$ begin
             new.status := 'Failed'; new.attempts := 1; new.dest_id := 'draft';
             new.error_code := 'graph:test'; return new; end $$;
         create trigger failed before insert on ledger for each row when (new.source_ref = '2')
             execute function failed()";
    sqlx::raw_sql(failed).execute(&db.pool).await.unwrap();
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(changes(&fake), ["write 1"]);
}

/// Nobody can read the folder of message 2, which goes to another folder than message 1. Then its copy can lie here.
#[tokio::test]
async fn a_file_is_not_added_while_any_folder_is_refused() {
    for is_first in [true, false] {
        let [one, two] = direct_and_list();
        let mut mail: [(&[&str], _); 2] = [(&["Lists"], vec![two.clone()]), (INBOX, vec![one])];
        if !is_first {
            mail.reverse();
        }
        let (db, fake, job) = pair(&mail, &[(INBOX, vec![entry(12, two)])]).await;
        fake.fail("list_messages Lists", 1, unreadable());
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
        assert_eq!(changes(&fake), [""; 0]);
        assert_eq!(row(&db, job, 1).await, SAME_ID);
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        let mut written = changes(&fake);
        written.sort();
        assert_eq!(written, ["write 1", "write 2"]);
        assert_eq!(contents(&fake, 12), []);
    }
}

/// The claim ends after the look at all folders. The only entry has not the second of message 1, and message 2 could
/// not be read. The next run would believe the id.
#[tokio::test]
async fn the_look_at_all_folders_stores_no_copy_that_can_be_of_a_twin() {
    for one in [with_pdf(), msg(1)] {
        let two = twin(2, 1);
        let mail: &[(&[&str], _)] = &[(&["A"], msgs([9])), (INBOX, vec![one, two.clone()])];
        let (db, fake, job) = pair(mail, &[(INBOX, vec![entry(12, two)])]).await;
        fake.fail("list_messages Inbox 2", 1, unreadable());
        fake.fail("write 9", 1, error(ErrorClass::Fatal, "graph:test"));
        assert_eq!(reconcile(&db, &fake, job).await, JobStatus::Failed);
        assert!(!ids_of_rows(&db, job).await.contains(&id_of(&fake, 12)));
        for _ in 0..2 {
            assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
            assert_eq!(changes(&fake), ["write 9", "write 9", "write 1"]);
        }
    }
}

#[tokio::test]
async fn the_look_at_all_folders_stores_a_lone_copy_without_its_date() {
    let there = Msg {
        received: msg(11).received,
        ..entry(11, msg(1))
    };
    let mail: &[(&[&str], _)] = &[(&["A"], msgs([9])), (INBOX, msgs([1]))];
    let (db, fake, job) = pair(mail, &[(INBOX, vec![there])]).await;
    fake.fail("write 9", 1, error(ErrorClass::Fatal, "graph:test"));
    assert_eq!(reconcile(&db, &fake, job).await, JobStatus::Failed);
    fake.move_to(NEW, INBOX, 11, &["Lists"]);
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["write 9", "write 9"]);
}

/// The person moved the copy of the tool, and a later run cannot repair it. The row keeps its id also in the runs
/// after that, or the message would be copied again.
#[tokio::test]
async fn a_moved_copy_keeps_its_id_when_a_twin_is_possible() {
    for story in ["mail to oneself", "refused", "unreadable"] {
        for is_away in [true, false] {
            let what = format!("{story}, server away {is_away}");
            let (db, fake) = (db().await, Fake::new());
            fake.put(OLD, &["A:B"], vec![with_pdf()]);
            fake.put(OLD, &["A?B"], msgs([6]));
            fake.put(NEW, TWO, vec![entry(11, with_pdf()), entry(16, msg(6))]);
            if story == "mail to oneself" {
                let sent = Msg {
                    n: 2,
                    ..dated(with_pdf(), 2)
                };
                fake.put(OLD, &["Sent"], vec![sent.clone()]);
                fake.put(NEW, &["Sent"], vec![entry(12, sent)]);
            }
            let job = ready(&db, &[A]).await;
            assert_at_rest(&db, &fake, job, &what).await;
            fake.move_to(NEW, TWO, 11, &["Projects"]);
            if !is_away {
                fake.drop_files(NEW, &["Projects"], 11);
            }
            for _ in 0..3 {
                match story {
                    "refused" => fake.fail("list_messages A?B", 1, unreadable()),
                    "unreadable" => {
                        fake.put(OLD, &["A:B"], msgs([7]));
                        fake.fail("list_messages A:B 7", 1, unreadable());
                    }
                    _ => {}
                }
                if is_away {
                    fake.fail("attachments_of 11", 1, invalid());
                }
                assert_eq!(reconcile(&db, &fake, job).await, PARTIAL, "{what}");
                assert_eq!(ids_of_rows(&db, job).await[0], id_of(&fake, 11), "{what}");
                assert_eq!(changes(&fake), [""; 0], "{what}");
                fake.heal();
                if story == "unreadable" {
                    fake.remove(OLD, &["A:B"], 7);
                }
            }
        }
    }
}

/// Both came in one second, so the second says nothing about whose copy it is.
#[tokio::test]
async fn a_message_keeps_its_copy_when_a_twin_of_its_second_is_not_copied_yet() {
    let two = Msg {
        received: msg(1).received,
        ..twin(2, 1)
    };
    let mail: &[(&[&str], _)] = &[(INBOX, msgs([1])), (&["Lists"], vec![two])];
    let (db, fake, job) = pair(mail, &[(INBOX, vec![entry(11, msg(1))])]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["write 2"]);
}

/// The tool stored the time of the `Date` field, so the copy in Inbox has the second of the message in Sent. That one
/// has a copy of its own, and nothing is missing.
#[tokio::test]
async fn mail_to_oneself_with_the_dates_of_the_date_field_stays_as_it_is() {
    for (other, is_first, is_refused) in [
        ("Sent", false, true),
        ("Lists", false, true),
        ("Sent", false, false),
        ("Sent", true, false),
    ] {
        let two = Msg {
            n: 2,
            ..dated(with_pdf(), 2)
        };
        let (one, there) = (vec![dated(with_pdf(), 3)], vec![entry(11, two.clone())]);
        let mut mail: [(&[&str], _); 2] = [(INBOX, one), (&[other], vec![two.clone()])];
        if is_first {
            mail.reverse();
        }
        let there: &[(&[&str], _)] = &[(INBOX, there), (&[other], vec![entry(12, two)])];
        let (db, fake, job) = pair(&mail, there).await;
        if is_refused {
            fake.fail(&format!("list_messages {other}"), 1, unreadable());
            assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
            assert_eq!(changes(&fake), [""; 0]);
        }
        for _ in 0..2 {
            assert_at_rest(&db, &fake, job, other).await;
        }
    }
}

/// Our own copy was whole. What the person took out of it stays out, also when he moved it and nobody knows its date.
#[tokio::test]
async fn our_moved_copy_is_left_alone_beside_an_unreadable_message() {
    let (db, fake, job) = copied(&[(INBOX, vec![with_pdf()])]).await;
    fake.move_to(NEW, INBOX, 1, &["Projects"]);
    fake.drop_files(NEW, &["Projects"], 1);
    fake.put(OLD, INBOX, msgs([2]));
    fake.fail("list_messages Inbox 2", 1, unreadable());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(row(&db, job, 1).await, "Migrated");
    assert_eq!(changes(&fake), ["write 1"]);
}

/// Two entries lie here: the copy of message 2 of the other folder, and one with no date that tells. The row that
/// fails must not hold the second one.
#[tokio::test]
async fn a_row_that_can_have_the_copy_of_a_twin_keeps_no_id_beside_another_entry() {
    let [one, two] = direct_and_list();
    let there = vec![entry(12, two.clone()), entry(11, dated(msg(1), 50))];
    let mail: &[(&[&str], _)] = &[(INBOX, vec![one]), (&["Lists"], vec![two])];
    let (db, fake, job) = pair(mail, &[(INBOX, there)]).await;
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(row(&db, job, 1).await, SAME_ID);
    assert_eq!(ids_of_rows(&db, job).await[0], "-");
    assert_eq!(changes(&fake), ["write 2"]);
}

/// The person deleted our copy of message 1, or moved the copy of the tool. The first leaves only the copy of the
/// twin, and of the second nobody knows the date.
#[tokio::test]
async fn a_copy_that_is_found_late_gets_no_file_while_a_twin_cannot_be_read() {
    let [one, two] = direct_and_list();
    for is_moved in [false, true] {
        let mail: &[(&[&str], _)] = &[(INBOX, vec![one.clone()])];
        let (db, fake, job) = if is_moved {
            let (db, fake, job) = pair(mail, &[(INBOX, vec![entry(12, one.clone())])]).await;
            assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
            fake.move_to(NEW, INBOX, 12, &["Projects"]);
            fake.keep_files(NEW, &["Projects"], 12, |_| false);
            (db, fake, job)
        } else {
            let (db, fake, job) = copied(mail).await;
            fake.remove(NEW, INBOX, 1);
            fake.put(NEW, INBOX, vec![entry(12, two.clone())]);
            (db, fake, job)
        };
        let before = changes(&fake);
        fake.put(OLD, INBOX, vec![two.clone()]);
        fake.fail("list_messages Inbox 2", 1, unreadable());
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL, "{is_moved}");
        assert_eq!(changes(&fake), before, "{is_moved}");
        assert_eq!(row(&db, job, 1).await, SAME_ID, "{is_moved}");
    }
}

/// The person moves a copy whose message stands once in its folder. Then nobody knows the date of the copy.
#[tokio::test]
async fn mail_to_oneself_stays_as_it_is() {
    let sent = Msg {
        n: 2,
        ..dated(with_pdf(), 2)
    };
    let mail: &[(&[&str], _)] = &[(INBOX, vec![with_pdf()]), (&["Sent"], vec![sent])];
    let (db, fake, job) = pair(mail, mail).await;
    assert_at_rest(&db, &fake, job, "at its place").await;
    fake.move_to(NEW, INBOX, 1, &["Projects"]);
    assert_at_rest(&db, &fake, job, "moved").await;
}

/// The tool copied message 1, and our own job did so too. The copy of its twin failed. Now the person sees two
/// equal ones and moves or deletes one. The other one is no copy of message 2.
#[tokio::test]
async fn a_copy_that_the_user_sorted_makes_no_room_for_the_twin() {
    for merged in [false, true] {
        for keeps_dates in [true, false] {
            for (story, sorted) in [("ours", 1), ("that of the tool", 11), ("ours is gone", 0)] {
                let what = format!("merged {merged}, dates {keeps_dates}, {story}");
                let [one, two] = at_once([msg(1), resized(twin(2, 1))]);
                let copy = if keeps_dates {
                    one.clone()
                } else {
                    dated(one.clone(), 50)
                };
                let (db, fake) = (db().await, Fake::new());
                let folders = if merged { PAIR } else { ["A:B"; 2] };
                fake.put(OLD, &[folders[0]], vec![two]);
                fake.put(OLD, &[folders[1]], vec![one]);
                fake.put(NEW, TWO, vec![entry(11, copy)]);
                let job = approved(&db, &[A]).await;
                fake.fail("write 2", 1, invalid());
                assert_eq!(run_to_end(&db, &fake, job).await, PARTIAL);
                if sorted == 0 {
                    fake.remove(NEW, TWO, 1);
                } else {
                    fake.move_to(NEW, TWO, sorted, &["Projects"]);
                }
                let status = reconcile(&db, &fake, job).await;
                let copies = fake.everything_at(NEW).into_iter();
                let has_two = copies.flat_map(|(_, all)| all).any(|copy| copy.n == 2);
                assert!(has_two || status == PARTIAL, "{what}");
            }
        }
    }
}

/// Two old mailboxes become one. What a row of the other mailbox holds is no less the copy of this message.
#[tokio::test]
async fn a_copy_that_a_row_of_another_mailbox_holds_is_not_made_again() {
    let (db, fake) = (db().await, Fake::new());
    let other = "b@old.example.com";
    fake.put(OLD, INBOX, msgs([1]));
    fake.put(other, INBOX, msgs([1]));
    fake.put(NEW, INBOX, vec![entry(11, msg(1))]);
    let job = ready(&db, &[A, (other, NEW)]).await;
    for _ in 0..2 {
        assert_at_rest(&db, &fake, job, "one copy for both").await;
    }
}

/// The copy of the row lies in another folder, and here is one more with its Message-ID.
#[tokio::test]
async fn a_moved_copy_is_not_repaired_when_another_entry_is_in_the_folder() {
    let whole = || vec![(INBOX, vec![with_pdf()])];
    let (db, fake, job) = pair(&whole(), &whole()).await;
    assert_at_rest(&db, &fake, job, "whole").await;
    fake.move_to(NEW, INBOX, 1, &["Projects"]);
    fake.drop_files(NEW, &["Projects"], 1);
    fake.put(NEW, INBOX, vec![entry(11, msg(1))]);
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(changes(&fake), [""; 0]);
}

/// The person moved the message at the source. The row that it had holds the id, but answers for nothing now.
#[tokio::test]
async fn the_id_of_a_row_whose_message_is_gone_is_free() {
    for merged in [true, false] {
        let folders = if merged { PAIR } else { ["Lists", "Inbox"] };
        let to: &[&str] = if merged { TWO } else { INBOX };
        let (db, fake) = (db().await, Fake::new());
        fake.put(OLD, &[folders[0]], vec![with_pdf()]);
        fake.put(OLD, &[folders[1]], msgs([3]));
        fake.put(
            NEW,
            if merged { TWO } else { &["Lists"] },
            vec![entry(11, with_pdf())],
        );
        let job = ready(&db, &[A]).await;
        fake.fail("attachments_of 11", usize::MAX, invalid());
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
        assert_eq!(ids_of_rows(&db, job).await[0], id_of(&fake, 11));
        fake.heal();
        fake.remove(OLD, &[folders[0]], 1);
        fake.put(OLD, &[folders[1]], vec![with_pdf()]);
        if !merged {
            fake.move_to(NEW, &["Lists"], 11, to);
        }
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(changes(&fake), ["write 3"], "{merged}");
    }
}

/// The same in one folder: of two equal messages the person deleted the one whose row holds the id.
#[tokio::test]
async fn the_id_of_a_row_that_is_gone_is_free_for_its_twin() {
    let (db, fake, job) = pair(
        &[(INBOX, vec![with_pdf()])],
        &[(INBOX, vec![entry(11, with_pdf())])],
    )
    .await;
    fake.fail("attachments_of 11", usize::MAX, invalid());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    let equal = Msg { n: 2, ..with_pdf() };
    fake.put(OLD, INBOX, vec![equal]);
    fake.fail("write 2", usize::MAX, invalid());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    let held = id_of(&fake, 11);
    assert_eq!(ids_of_rows(&db, job).await, [&held, "-"]);
    fake.heal();
    fake.remove(OLD, INBOX, 1);
    let before = changes(&fake);
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), before);
    assert_eq!(row(&db, job, 2).await, "Migrated");
}

/// Row 1 failed in this claim after a write that was cut off. Its half copy lies in the folder, and is no reason
/// to give the entry of the tool to its twin.
#[tokio::test]
async fn a_known_draft_is_no_copy_of_its_row() {
    for merged in [false, true] {
        let [one, two] = at_once([msg(1), resized(twin(2, 1))]);
        let (db, fake) = (db().await, Fake::new());
        let folders = if merged { PAIR } else { ["A:B"; 2] };
        fake.put(OLD, &[folders[0]], vec![two]);
        fake.put(OLD, &[folders[1]], vec![one.clone()]);
        fake.put(NEW, TWO, vec![entry(11, one.clone()), entry(12, one)]);
        let job = ready(&db, &[A]).await;
        let draft = id_of(&fake, 11);
        let failed = format!(
            "create function failed() returns trigger language plpgsql as $$ begin
                 new.status := 'Failed'; new.attempts := 1; new.dest_id := '{draft}';
                 new.error_code := 'graph:test'; return new; end $$;
             create trigger failed before insert on ledger for each row when (new.source_ref = '1')
                 execute function failed()"
        );
        sqlx::raw_sql(AssertSqlSafe(failed))
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL, "{merged}");
        assert_eq!(row(&db, job, 2).await, SAME_ID, "{merged}");
        assert_eq!(changes(&fake), [""; 0], "{merged}");
    }
}

/// The folder of the source vanishes between its listing and its turn. The done row still counts, so the second
/// entry of message 1 is not taken for the copy of message 2.
#[tokio::test]
async fn a_done_row_counts_when_its_folder_vanishes_during_the_run() {
    let mail: &[(&[&str], _)] = &[
        (&["A"], msgs([3])),
        (&["B"], msgs([4])),
        (&["C"], msgs([1])),
    ];
    let (db, fake, job) = pair(mail, mail).await;
    assert_at_rest(&db, &fake, job, "whole").await;
    fake.put(OLD, &["A"], msgs([5]));
    fake.put(OLD, &["B"], msgs([6]));
    fake.put(OLD, &["C"], vec![twin(2, 1)]);
    fake.put(NEW, &["C"], vec![entry(11, msg(1))]);
    // The first claim ends after this, and the next one asks the source for its folders again.
    fake.after_writes(1, |fake| fake.remove_folder(OLD, &["C"]));
    fake.fail("write 6", 1, away());
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(row(&db, job, 2).await, "Skipped engine:source-gone");
}

// The limits of the module comment: what happens then.

/// Both are whole, and the tool stored the time of the `Date` field: the second in which message 1 came. The same
/// picture comes from a tool that copied message 1 twice. One copy too many harms less than a missing message.
#[tokio::test]
async fn limit_a_message_with_the_date_of_the_other_one_is_there_twice() {
    let two = twin(2, 1);
    for (one, two) in [
        (msg(1), two.clone()),
        (with_pdf(), two.clone()),
        (with_pdf(), two.with("b.pdf", PDF, b"two")),
    ] {
        for turn in [false, true] {
            let mut there = vec![entry(11, one.clone()), entry(12, dated(two.clone(), 1))];
            if turn {
                there.reverse();
            }
            let mail = vec![one.clone(), two.clone()];
            let (db, fake, job) = pair(&[(INBOX, mail)], &[(INBOX, there)]).await;
            for _ in 0..2 {
                assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
                assert_eq!(changes(&fake), ["write 2"]);
            }
        }
    }
}

/// Nobody can read message 2, and its copy is the only one. It came in the second of message 1, or message 1 has
/// no file that the copy could lack.
#[tokio::test]
async fn limit_the_copy_of_an_unreadable_twin_counts_as_that_of_a_message() {
    let [direct, list] = at_once(direct_and_list());
    let with_other = twin(2, 1).with("b.pdf", PDF, b"two");
    for (one, two, changed) in [
        (direct, list, vec!["add_attachments 12"]),
        (msg(1), with_other, vec![]),
    ] {
        let there = vec![entry(12, two.clone())];
        let (db, fake, job) = pair(&[(INBOX, vec![one, two])], &[(INBOX, there)]).await;
        fake.fail("list_messages Inbox 2", 1, unreadable());
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
        assert_eq!(row(&db, job, 1).await, "Migrated");
        assert_eq!(changes(&fake), changed);
    }
}

/// Nobody can read message 1 in the first run. The tool lost its file, so its copy looks like that of message 2.
#[tokio::test]
async fn limit_a_message_can_hold_the_copy_that_looks_like_its_own() {
    for is_first in [false, true] {
        for deletes in [false, true] {
            let [one, two] = at_once(direct_and_list());
            let mut there = vec![entry(12, two.clone()), entry(11, twin(1, 1))];
            if is_first {
                there.reverse();
            }
            let (db, fake, job) = pair(&[(INBOX, vec![one, two])], &[(INBOX, there)]).await;
            fake.fail("list_messages Inbox 1", 1, unreadable());
            assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
            // Both copies are there, and the first one counts.
            assert_eq!(row(&db, job, 2).await, "Migrated");
            let held = id_of(&fake, if is_first { 11 } else { 12 });
            assert!(ids_of_rows(&db, job).await.contains(&held));
            if deletes {
                fake.remove(NEW, INBOX, 12);
            }
            for _ in 0..2 {
                let status = reconcile(&db, &fake, job).await;
                if deletes && is_first {
                    // The limit: message 2 is not there, and nobody is told.
                    assert_eq!(status, COMPLETED);
                    assert_eq!(changes(&fake), ["write 1"]);
                } else {
                    assert_eq!(status, PARTIAL);
                    assert_eq!(row(&db, job, 1).await, SAME_ID);
                    assert_eq!(changes(&fake), [""; 0]);
                }
            }
        }
    }
}

/// The other message goes to another folder, and its copy lies here. It cannot be read, or both came in one second.
#[tokio::test]
async fn limit_a_file_goes_into_the_copy_of_a_message_of_another_folder() {
    for is_unreadable in [true, false] {
        let [one, two] = if is_unreadable {
            direct_and_list()
        } else {
            at_once(direct_and_list())
        };
        let mail: &[(&[&str], _)] = &[(INBOX, vec![one]), (&["Lists"], vec![two.clone()])];
        let (db, fake, job) = pair(mail, &[(INBOX, vec![entry(12, two)])]).await;
        if is_unreadable {
            fake.fail("list_messages Lists 2", 1, unreadable());
            assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
        }
        for _ in 0..2 {
            assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
            assert_eq!(changes(&fake), ["add_attachments 12", "write 2"]);
        }
    }
}

/// The other message has its copy in its own folder, and a second one lies here. That looks like mail to oneself from
/// a tool that stored the time of the `Date` field.
#[tokio::test]
async fn limit_a_second_copy_of_a_message_of_another_folder_counts_here() {
    let two = twin(2, 1);
    let mail: &[(&[&str], _)] = &[(INBOX, msgs([1])), (&["Lists"], vec![two.clone()])];
    let there: &[(&[&str], _)] = &[
        (INBOX, vec![entry(11, two.clone())]),
        (&["Lists"], vec![entry(12, two)]),
    ];
    let (db, fake, job) = pair(mail, there).await;
    assert_at_rest(&db, &fake, job, "both copies are of message 2").await;
}

/// Without a second nothing tells whose copy it is. A rule that holds such rows back would leave mail to oneself open
/// in each mailbox with lost dates.
#[tokio::test]
async fn limit_the_only_copy_of_a_message_of_another_folder_counts_here_without_its_date() {
    for is_first in [false, true] {
        let two = twin(2, 1);
        let there = Msg {
            received: msg(12).received,
            ..entry(12, two.clone())
        };
        let mut mail: [(&[&str], _); 2] = [(INBOX, msgs([1])), (&["Lists"], vec![two])];
        if is_first {
            mail.reverse();
        }
        let (db, fake, job) = pair(&mail, &[(INBOX, vec![there])]).await;
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(changes(&fake), ["write 2"]);
        assert_at_rest(&db, &fake, job, "message 1 is not there").await;
    }
}

/// The tool stored the time of the `Date` field and gave the other folder another name, so nobody finds its copy.
#[tokio::test]
async fn limit_mail_to_oneself_is_there_twice_when_the_other_folder_has_another_name() {
    let two = twin(2, 1);
    let mail: &[(&[&str], _)] = &[(INBOX, msgs([1])), (&["Lists"], vec![two.clone()])];
    let there: &[(&[&str], _)] = &[
        (INBOX, vec![entry(11, dated(msg(1), 2))]),
        (&["Old lists"], vec![entry(12, two)]),
    ];
    let (db, fake, job) = pair(mail, there).await;
    for _ in 0..2 {
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(changes(&fake), ["write 1", "write 2"]);
    }
}

/// One twin is there twice and the other one not at all, and no date says so.
#[tokio::test]
async fn limit_a_second_copy_of_one_twin_counts_as_the_copy_of_the_other() {
    for (twins, there) in [
        // The tool lost the dates, or both came in one second.
        ([msg(1), twin(2, 1)], [dated(msg(1), 50), dated(msg(1), 51)]),
        (at_once([msg(1), twin(2, 1)]), [msg(1), msg(1)]),
    ] {
        let [one, two] = there;
        let there = vec![entry(11, one), entry(12, two)];
        let (db, fake, job) = pair(&[(INBOX, twins.to_vec())], &[(INBOX, there)]).await;
        assert_at_rest(&db, &fake, job, "both copies are of message 1").await;
    }
}

/// The tool stored the time of the `Date` field, and in that second the direct mail arrived, which it left out.
#[tokio::test]
async fn limit_a_twin_with_the_date_of_the_other_one_takes_its_place() {
    let copy = Msg {
        n: 12,
        ..dated(twin(2, 1), 1)
    };
    let (db, fake, job) = pair(&[(INBOX, vec![msg(1), twin(2, 1)])], &[(INBOX, vec![copy])]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["write 2"]);

    // A file tells them apart.
    let copy = Msg {
        n: 12,
        ..dated(twin(2, 1), 1)
    };
    let (db, fake, job) = pair(
        &[(INBOX, direct_and_list().to_vec())],
        &[(INBOX, vec![copy])],
    )
    .await;
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(row(&db, job, 1).await, SAME_ID);
    assert_eq!(changes(&fake), ["write 2"]);
    assert_eq!(contents(&fake, 12), []);
}

/// The other twin is not in this migration, so the only copy in the folder counts as that of message 1.
#[tokio::test]
async fn limit_a_twin_outside_the_migration_is_not_seen() {
    let copy = Msg {
        n: 12,
        ..twin(2, 1)
    };
    let (db, fake, job) = pair(&[(INBOX, vec![with_pdf()])], &[(INBOX, vec![copy])]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["add_attachments 12"]);
}

// The rest of the round.

/// Microsoft 365 answers 403 with `Fatal`. What needs no look into all folders is done before that. A message
/// without a copy does: the user can have moved it into the folder that nobody may read.
#[tokio::test]
async fn a_destination_folder_that_refuses_its_listing_does_not_hold_up_the_others() {
    for class in [ErrorClass::Rejected, ErrorClass::Fatal] {
        let source: &[(&[&str], _)] = &[(&["A"], vec![with_pdf()]), (&["B"], msgs([2]))];
        let there: &[(&[&str], _)] = &[(&["A"], msgs([1])), (&["B"], msgs([2]))];
        let (db, fake, job) = pair(source, there).await;
        let refused = error(class, "graph:403:ErrorAccessDenied");
        fake.fail("list_entries B", usize::MAX, refused);
        assert_eq!(reconcile(&db, &fake, job).await, JobStatus::Failed);
        assert_eq!(changes(&fake), ["add_attachments 1"]);
        assert_eq!(row(&db, job, 1).await, "Migrated");
        let why = code(&db, job).await;
        assert_eq!(why.as_deref(), Some("graph:403:ErrorAccessDenied"));
    }
}

#[tokio::test]
async fn files_that_nobody_can_tell_apart_are_not_added() {
    let one = |name, kind, bytes: &[u8]| msg(1).with(name, kind, bytes);
    let (small, large) = (picture(b'1', 9_000), picture(b'2', 90_000));
    let signed = format!(
        "Content-Type: multipart/signed; protocol=\"application/pgp-signature\"; boundary=s\r\n\r\n\
         --s\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n--m\r\n{HELLO}\r\n--m\r\n{A_PDF}\r\n--m--\r\n\
         --s\r\nContent-Type: application/pgp-signature; name=\"signature.asc\"\r\n\r\nabc\r\n--s--\r\n"
    );
    let notes = || one("notes.txt", "text/plain", b"my notes");
    let footer = || one("ATT00001.txt", "text/plain", b"footer of the list");
    let cases = [
        // The signature is there, and the file is not.
        (
            mime_mail(1, &signed),
            one("signature.asc", "application/pgp-signature", b"abc"),
        ),
        // The server gave its own name to the footer.
        (notes(), footer()),
        (notes().with("b.pdf", PDF, b"bbb"), footer()),
        // `a:b.pdf` got the name of the other file, which is lost.
        (
            one("a:b.pdf", PDF, &small).with("a_b.pdf", PDF, &large),
            one("a_b.pdf", PDF, &small),
        ),
    ];
    for (source, copy) in cases {
        let (db, fake, job) = pair(&[(INBOX, vec![source])], &[(INBOX, vec![copy])]).await;
        let before = fake.everything_at(NEW);
        let what = &before[0].1[0].files;
        assert_eq!(reconcile(&db, &fake, job).await, PARTIAL, "{what:?}");
        assert_eq!(row(&db, job, 1).await, DIFFER);
        assert_eq!(fake.everything_at(NEW), before);
    }
}

/// The server shows the name of the file and 0 bytes.
#[tokio::test]
async fn a_file_without_its_bytes_is_no_copy() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, INBOX, vec![with_pdf()]);
    fake.store_attachments_as(|file| file.size = Some(0));
    fake.put(NEW, INBOX, vec![msg(1).with("a.pdf", PDF, b"")]);
    let job = ready(&db, &[A]).await;
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(row(&db, job, 1).await, DIFFER);
    assert_eq!(changes(&fake), [""; 0]);
}

// ---------- mail that the user sorts ----------

/// Our copy is elsewhere, and an equal message of another tool lies in the own folder.
#[tokio::test]
async fn an_equal_message_is_not_the_copy_that_the_user_moved() {
    let (db, fake, job) = pair(&[(INBOX, vec![with_pdf(), msg(2)])], &[]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    fake.move_to(NEW, INBOX, 1, &["Projects"]);
    fake.put(NEW, INBOX, vec![Msg { n: 11, ..msg(1) }]);
    for run in 1..=2 {
        assert_at_rest(&db, &fake, job, &format!("run {run}")).await;
    }

    // Two source folders that become one.
    let (db, fake, job) = copied(&[(&["A:B"], msgs([1])), (&["A?B"], msgs([3]))]).await;
    fake.move_to(NEW, TWO, 1, &["Projects"]);
    fake.put(OLD, &["A?B"], vec![twin(2, 1)]);
    fake.put(
        NEW,
        TWO,
        vec![Msg {
            n: 12,
            ..twin(2, 1)
        }],
    );
    assert_at_rest(&db, &fake, job, "merged").await;
}

#[tokio::test]
async fn mail_that_the_user_sorts_during_a_first_check_is_not_copied_again() {
    for stops in [false, true] {
        let mail: &[(&[&str], _)] = &[(&["A"], msgs([1])), (&["B"], msgs([2, 3]))];
        let (db, fake, job) = pair(mail, &[(&["B"], msgs([2, 3]))]).await;
        fake.after_writes(1, move |fake| {
            for n in [2, 3] {
                fake.move_to(NEW, &["B"], n, &["Projects"]);
            }
            if stops {
                fake.fail("list_entries B", 1, away());
            }
        });
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        assert_eq!(changes(&fake), ["write 1"]);
        assert_eq!(fake.mail_in(NEW, &["B"]), [""; 0]);
        assert_eq!(counts(&db, job).await, [3, 1, 2, 0]);
        assert_at_rest(&db, &fake, job, "sorted").await;
    }
}

/// The pass before the first folder is broken off at its second folder.
#[tokio::test]
async fn the_look_at_all_folders_goes_on_after_a_stop() {
    let mail: &[(&[&str], _)] = &[(&["A"], msgs([1])), (&["B"], msgs([2]))];
    let (db, fake, job) = pair(mail, mail).await;
    let block = fake.block("list_entries B");
    fake.fail("list_entries B", 1, away());
    db.store.reconcile(db.me, job).await.unwrap();
    let look = async {
        block.reached().await;
        // The copy is known, and the row is open.
        assert_eq!(row(&db, job, 1).await, "Pending");
        assert_ne!(ids_of_rows(&db, job).await[0], "-");
        fake.move_to(NEW, &["A"], 1, &["Projects"]);
        drop(block);
    };
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), look);
    assert_eq!(status, COMPLETED);
    assert_eq!(changes(&fake), [""; 0]);
    assert_eq!(counts(&db, job).await, [2, 0, 2, 0]);
}

/// The id of a copy of the user stays in the row, and the next write must not take it for half a message.
#[tokio::test]
async fn a_copy_of_the_user_is_never_a_draft() {
    let (db, fake, job) = bare(with_pdf()).await;
    fake.fail("add_attachments 1", 1, invalid());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    let copy = fake.everything_at(NEW).remove(0).1.remove(0);
    fake.move_to(NEW, INBOX, 1, &["Drafts"]);
    let transient = error(ErrorClass::Transient { retry_after: None }, "graph:503");
    fake.fail("write 1", 1, transient);
    assert_eq!(rerun(&db, &fake, job).await, COMPLETED);
    assert_eq!(times(&fake, "write 1"), 2);
    let there = fake.everything_at(NEW);
    let drafts = there.iter().find(|(folder, _)| folder == "Drafts");
    assert_eq!(drafts.unwrap().1, [copy]);
}

// ---------- the database ----------

#[tokio::test]
async fn a_cancel_is_seen_while_whole_messages_are_stored() {
    let mail: &[(&[&str], _)] = &[(INBOX, msgs(1..=1_500))];
    let (db, fake, job) = pair(mail, mail).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    // So there are 1,500 ids to store. They go in groups of 1,000, and the first group has to wait.
    let old = "update ledger set dest_id = 'old ' || id";
    sqlx::query(old).execute(&db.pool).await.unwrap();
    let block = fake.block("list_entries Inbox");
    db.store.reconcile(db.me, job).await.unwrap();
    let cancel = async {
        block.reached().await;
        let mut lock = db.pool.begin().await.unwrap();
        let first = "select 1 from ledger where id = (select min(id) from ledger) for update";
        sqlx::query(first).execute(&mut *lock).await.unwrap();
        drop(block);
        let waits = "select exists (select 1 from pg_stat_activity
                     where datname = current_database() and wait_event_type = 'Lock')";
        while !sqlx::query_scalar::<_, bool>(waits)
            .fetch_one(&db.pool)
            .await
            .unwrap()
        {
            sleep(ms(5)).await;
        }
        db.store.cancel(db.me, job).await.unwrap();
        sleep(ms(200)).await;
        lock.rollback().await.unwrap();
    };
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), cancel);
    assert_eq!(status, JobStatus::Cancelled);
    let left = "select count(*) from ledger where dest_id like 'old %'";
    let left: i64 = sqlx::query_scalar(left).fetch_one(&db.pool).await.unwrap();
    assert!(left >= 500, "{left}");
}

/// As a plain join this takes many seconds as soon as PostgreSQL has its statistics.
#[tokio::test]
async fn the_ids_of_other_folders_are_read_at_once_in_a_large_mailbox() {
    let db = db().await;
    let job = ready(&db, &[A]).await;
    let fill = [
        "insert into folders (mailbox_id, source_path, native, role, dest_path)
         select m.id, jsonb_build_array('f' || g), 'f' || g, 'none', jsonb_build_array('f' || g)
         from mailboxes m, generate_series(1, 2) g where m.job_id = $1",
        "insert into ledger (mailbox_id, folder_id, run_no, identity_key, source_ref, status, dest_id,
             message_id, size_bytes)
         select f.mailbox_id, f.id, 1, 'mid:' || g || '@mail.example.com', '17:' || g, 'Migrated',
             repeat('A', 130) || f.id || '-' || g, g || '@mail.example.com', 5000
         from folders f join mailboxes m on m.id = f.mailbox_id, generate_series(1, 50000) g
         where m.job_id = $1",
    ];
    for fill in fill {
        sqlx::query(fill).bind(job).execute(&db.pool).await.unwrap();
    }
    sqlx::query("analyze").execute(&db.pool).await.unwrap();
    let mut c = db.pool.acquire().await.unwrap();
    let limit = "set statement_timeout = '2s'";
    sqlx::query(limit).execute(&mut *c).await.unwrap();
    let folder: i64 = sqlx::query_scalar("select min(id) from folders")
        .fetch_one(&mut *c)
        .await
        .unwrap();
    // Each folder has its own destination, or both have one.
    for merged in [vec![folder], vec![folder, folder + 1]] {
        let elsewhere = sqlx::query(include_str!("../src/sql/rows_elsewhere.sql")).bind(folder);
        let elsewhere = elsewhere.bind(merged).fetch_all(&mut *c).await;
        assert_eq!(elsewhere.unwrap().len(), 50_000);
    }
}

// ---------- folders ----------

#[tokio::test]
async fn a_folder_that_both_ends_have_no_more_is_not_made_again() {
    for restarts in [false, true] {
        let (db, fake, job) = copied(&[(&["A"], msgs([1])), (&["B"], msgs([2]))]).await;
        fake.remove_folder(OLD, &["B"]);
        fake.remove_folder(NEW, &["B"]);
        fake.remove(NEW, &["A"], 1);
        if restarts {
            fake.fail("list_entries A", 1, away());
        }
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
        let there = fake.everything_at(NEW);
        assert_eq!(there.len(), 1, "{there:?}");
        assert_eq!(at_new(&fake, &["A"]), ids([1]));
        assert_eq!(row(&db, job, 2).await, "Migrated");
        assert_eq!(folders(&db, job, "reconciled_run").await, "2 2");
    }
}

#[tokio::test]
async fn an_open_message_whose_folder_vanishes_during_the_run_does_not_stay_open() {
    // The folder is deleted, or it holds only folders now.
    let changes: [fn(&Fake); 2] = [
        |fake| fake.remove_folder(OLD, &["B"]),
        |fake| {
            fake.cannot_select(OLD, &["B"]);
            fake.remove(OLD, &["B"], 2);
        },
    ];
    for change in changes {
        let (db, fake, job) = pair(&[(&["A"], msgs([1])), (&["B"], msgs([2]))], &[]).await;
        let block = fake.block("list_entries A");
        fake.fail("list_entries A", 1, away());
        db.store.reconcile(db.me, job).await.unwrap();
        let vanish = async {
            block.reached().await;
            change(&fake);
            drop(block);
        };
        let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), vanish);
        assert_eq!(status, COMPLETED);
        assert_eq!(fake.everything_at(NEW).len(), 2);
        assert_eq!(at_new(&fake, &["A"]), ids([1]));
        assert_eq!(row(&db, job, 2).await, "Skipped engine:source-gone");
    }
}

#[tokio::test]
async fn a_folder_that_refuses_its_second_listing_is_left_out() {
    let (db, fake, job) = pair(&[(&["A"], msgs([1])), (&["B"], msgs([2]))], &[]).await;
    let block = fake.block("list_entries A");
    fake.fail("list_entries A", 1, away());
    db.store.reconcile(db.me, job).await.unwrap();
    let refuse = async {
        block.reached().await;
        let refused = error(ErrorClass::Rejected, "imap:command-no");
        fake.fail("list_messages B", 1, refused);
        drop(block);
    };
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), refuse);
    assert_eq!(status, PARTIAL);
    assert_eq!(changes(&fake), ["write 1"]);
    assert_eq!(row(&db, job, 2).await, "Failed imap:command-no");
    assert_eq!(folders(&db, job, "reconciled_run").await, "1 -");
}

#[tokio::test]
async fn mail_outside_the_dates_is_not_looked_at_again() {
    // After a restart the names come from a listing of their own.
    let calendar = Msg {
        kind: emaigrator_core::ItemKind::Calendar,
        ..msg(3).with("a.pdf", PDF, b"one")
    };
    let source = vec![with_pdf(), calendar];
    let (db, fake, job) = pair(&[(INBOX, source)], &[(INBOX, msgs([1, 3]))]).await;
    fake.fail("list_entries Inbox", 1, away());
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["add_attachments 1"]);
    assert_eq!(counts(&db, job).await, [1, 0, 1, 0]);
}

#[tokio::test]
async fn a_folder_of_2_500_messages_is_settled_whole() {
    let (db, fake, job) = pair(&[(INBOX, msgs(1..=2_500))], &[(INBOX, msgs(1..=2_499))]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["write 2500"]);
    assert_eq!(counts(&db, job).await, [2_500, 1, 2_499, 0]);
    // One look at all folders, one at the folder, one more for the one that is missing, and two in search of
    // a moved one. The check at the end has one of its own.
    assert_eq!(times(&fake, "list_entries Inbox"), 6);
}

#[tokio::test]
async fn the_log_of_the_repair_names_nobody() {
    let one = msg(1).with("Contract.pdf", PDF, b"one");
    let mut two = msg(2).with("Verdict.pdf", PDF, b"two");
    let text = String::from_utf8(two.raw).unwrap();
    let (start, end) = text.rsplit_once("\r\n\r\n").unwrap();
    two.raw = format!("{start}\r\n\r\n!{}", &end[1..]).into_bytes();
    let three = msg(3).with("Diagnosis.pdf", PDF, b"three");
    let (db, fake, job) = pair(
        &[
            (&["Salaries"], vec![one, two, three, msg(4)]),
            (&["Lawyer"], msgs([5])),
        ],
        &[(&["Salaries"], msgs(1..=3)), (&["Judge"], msgs([6]))],
    )
    .await;
    fake.crash("add_attachments 1");
    fake.fail("add_attachments 3", 1, invalid());
    fake.fail("list_entries Lawyer", 1, away());
    db.store.reconcile(db.me, job).await.unwrap();
    let log = Log::default();
    let guard = log.catch();
    let status = run_to_end(&db, &fake, job).await;
    drop(guard);
    assert_eq!(status, PARTIAL);
    let text = log.text();
    assert!(text.contains("engine:message-crashed"), "{text}");
    let names = [
        "Contract",
        "Verdict",
        "Diagnosis",
        "Salaries",
        "Lawyer",
        "Judge",
        "example.com",
        "Subject",
        "put-",
        "id-",
    ];
    for name in names {
        assert!(!text.contains(name), "{name}: {text}");
    }
}

// ---------- random mailboxes against a model ----------

/// The same numbers for the same seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mixed = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        usize::try_from((mixed ^ (mixed >> 27)) >> 33).unwrap() % sides
    }
}

/// The source folders of a random mailbox, and where their mail goes.
const PLACES: [(&str, &str); 4] = [
    ("Inbox", "Inbox"),
    ("A:B", "A_B"),
    ("A?B", "A_B"),
    ("C", "C"),
];

/// What makes two messages equal, whatever their numbers are.
type Content = (Vec<u8>, OffsetDateTime);

fn content(msg: &Msg) -> Content {
    (msg.raw.clone(), msg.received)
}

struct Random<'a> {
    dice: Dice,
    db: &'a Db,
    fake: Arc<Fake>,
    job: Uuid,
    /// The source: folder by message, and the message.
    source: BTreeMap<u32, (usize, Msg)>,
    /// Every message that was ever at the source. The copy of another tool has 1,000 more.
    known: BTreeMap<u32, Msg>,
    next: u32,
    /// Mail arrives at the source, or else it leaves. Never both: a new message takes the copy of an equal one
    /// that is gone, and rightly so.
    arrives: bool,
    /// So many at a time.
    copies: usize,
    /// Something goes wrong in each run.
    faults: bool,
    /// The source keeps the reference of a message that moves, and the user moves some.
    moves: bool,
    /// Our copies that the user took files out of.
    cut: HashSet<String>,
    /// Rows, and those of them that failed, over all runs.
    ended: [usize; 2],
}

/// Status, code and copy of a row.
type Ended = (String, String, String);

impl Random<'_> {
    /// Some names and some sizes are equal, the bytes are those of this message only.
    fn random_files(&mut self, n: u32, mut msg: Msg) -> Msg {
        for file in 0..self.dice.roll(4) {
            let name = ["a.pdf", "b.pdf"][self.dice.roll(2)];
            let size = [30, 40, 20_000, 60_000][self.dice.roll(4)];
            let mut bytes = format!("{n}/{file} ").into_bytes();
            bytes.resize(size, b'x');
            msg = msg.with(name, PDF, &bytes);
        }
        msg
    }

    fn arrive(&mut self) -> u32 {
        let (n, folder) = (self.next, self.dice.roll(PLACES.len()));
        self.next += 1;
        let new = match self.dice.roll(8) {
            // Without a Message-ID.
            0 => Msg {
                message_id: None,
                ..self.random_files(n, msg(n))
            },
            // Equal messages, in any folder.
            1 | 2 => {
                let like = 501 + u32::try_from(self.dice.roll(2)).unwrap();
                let files = b"01".iter().take(like as usize % 3);
                let files = files.fold(msg(like), |model, file| {
                    model.with(&format!("{file}.pdf"), PDF, &[*file; 50])
                });
                Msg { n, ..files }
            }
            // One Message-ID in this folder, other text and other files, and sometimes the same date.
            3..=5 => {
                let like = 601 + u32::try_from(folder).unwrap();
                let mut twin = self.random_files(n, twin(n, like));
                // Equal in date, size and files, nobody could tell them apart.
                twin.size = twin.size.map(|size| size + u64::from(n));
                match self.dice.roll(2) {
                    0 => twin,
                    _ => Msg {
                        received: msg(like).received,
                        ..twin
                    },
                }
            }
            _ => self.random_files(n, msg(n)),
        };
        self.known.insert(n, new.clone());
        self.fake.put(OLD, &[PLACES[folder].0], vec![new.clone()]);
        self.source.insert(n, (folder, new));
        n
    }

    /// The copy that another tool made of message n: whole, without some of its files, or with a new name.
    fn copy_of_another_tool(&mut self, n: u32) {
        let (folder, msg) = self.source[&n].clone();
        let to = PLACES[folder].1;
        let there = n + 1_000;
        self.fake.put(NEW, &[to], vec![Msg { n: there, ..msg }]);
        self.known.insert(there, self.known[&n].clone());
        let mask = [usize::MAX, usize::MAX, 0, 1, 2, 5][self.dice.roll(6)];
        self.fake
            .keep_files(NEW, &[to], there, |at| mask >> at & 1 == 1);
        if self.dice.roll(4) == 0 {
            self.fake
                .rename_file(NEW, &[to], there, &format!("renamed {n}.pdf"));
        }
    }

    /// By message of the source: status and code, and the id of its copy. One that the listing could not read has
    /// a second row, and its first one counts as gone.
    async fn ledger(&self) -> BTreeMap<u32, Ended> {
        let rows =
            "select string_agg(concat_ws(',', l.source_ref, l.status, coalesce(l.error_code, '-'),
                    coalesce(l.dest_id, '-')), ';'
                    order by l.error_code is distinct from 'engine:source-gone') from ledger l
                    join mailboxes m on m.id = l.mailbox_id where m.job_id = $1";
        let rows = ask(self.db, self.job, rows).await;
        let row = |row: &str| {
            let row: Vec<_> = row.split(',').map(str::to_owned).collect();
            let n = row[0].parse().unwrap();
            (n, (row[1].clone(), row[2].clone(), row[3].clone()))
        };
        rows.split(';').map(row).collect()
    }

    /// Folder and message by id.
    fn there(&self) -> BTreeMap<String, (String, Copy)> {
        let folders = self.fake.everything_at(NEW).into_iter();
        let copies = folders.flat_map(|(folder, copies)| {
            let copies = copies.into_iter();
            copies.map(move |copy| (copy.id.clone(), (folder.clone(), copy)))
        });
        copies.collect()
    }

    fn break_something(&mut self) {
        let (n, m) = (self.dice.roll(12) + 1, 1_001 + self.dice.roll(12));
        let (from, to) = PLACES[self.dice.roll(PLACES.len())];
        let call = match self.dice.roll(10) {
            0 => format!("write {n}"),
            1 => format!("answer to write {n}"),
            2 => format!("add_attachments {m}"),
            3 => format!("answer to add_attachments {m}"),
            4 => format!("attachments_of {m}"),
            5 => format!("list_entries {to}"),
            6 => format!("open {from} {n}"),
            7 => format!("list_messages {from}"),
            // A limit of the module comment: one of two with one second is not readable.
            8 if self.moves && !self.is_alone_or_away(n) => return,
            8 => format!("list_messages {from} {n}"),
            _ => return self.fake.stop_adding_after(self.dice.roll(3)),
        };
        let fault = match self.dice.roll(3) {
            0 => error(ErrorClass::Throttled { retry_after: None }, "graph:429"),
            1 => error(ErrorClass::Transient { retry_after: None }, "graph:503"),
            _ => away(),
        };
        self.fake.fail(&call, 1 + self.dice.roll(2), fault);
    }

    /// Runs the job. Then every message of the source has a whole copy of its own, or its row says why not
    /// and nothing of it was changed.
    async fn check(&mut self, what: &str) {
        let (before, held) = (self.there(), self.ledger_or_none().await);
        self.db.store.reconcile(self.db.me, self.job).await.unwrap();
        let settings = EngineSettings {
            copies_per_mailbox: self.copies,
            ..EngineSettings::default()
        };
        if self.faults {
            self.break_something();
            self.break_something();
        }
        if self.dice.roll(2) == 0 {
            self.sort_during_the_run();
        }
        run_to_end_with(self.db, &self.fake, self.job, settings).await;
        let (after, rows) = (self.there(), self.ledger().await);

        // No copy is gone, and none holds a byte of another message or one file twice.
        assert!(before.keys().all(|id| after.contains_key(id)), "{what}");
        for (_, copy) in after.values() {
            let mut own = files_of(&self.known[&copy.n]);
            for bytes in &copy.bytes {
                let at = own.iter().position(|own| own == bytes);
                assert!(at.is_some(), "{what}: {} {:?}", copy.n, copy.files);
                own.swap_remove(at.unwrap());
            }
        }
        let mut used = HashSet::new();
        for (n, (_, msg)) in &self.source {
            let (status, code, id) = &rows[n];
            self.ended[0] += 1;
            if status == "Failed" {
                self.ended[1] += 1;
                let known = ["engine:attachments-differ", "engine:same-message-id"];
                assert!(
                    self.faults || known.contains(&&**code),
                    "{what}: {n} {code}"
                );
                if let (Some(was), Some(is), false) = (before.get(id), after.get(id), self.faults) {
                    assert_eq!(was.1, is.1, "{what}: {n}");
                }
                // Our own copy never gets here, nor one that is whole or has no file, unless it has a twin. One
                // that left the source counts, because its copy stays.
                let twins = self.known.range(..1_000);
                let twins = twins.filter(|(_, other)| other.message_id == msg.message_id);
                assert!(
                    self.faults || twins.count() > 1 || code == known[0],
                    "{what}: {n}"
                );
                continue;
            }
            assert_eq!(status, "Migrated", "{what}: {n}");
            assert!(used.insert(id), "{what}: {id} answers for two");
            let copy = &after[id].1;
            let is_equal = |n: &u32| content(&self.known[n]) == content(msg);
            // Beside a message that nobody can read, two copies can look alike. Then its own one is there, and free.
            let is_free = |(at, other): &(String, Copy)| {
                is_equal(&other.n)
                    && *at == after[id].0
                    && other.message_id == copy.message_id
                    && other.files == copy.files
                    && self.known[&other.n].received == self.known[&copy.n].received
                    && rows.values().all(|(_, _, held)| *held != other.id)
            };
            assert!(
                is_equal(&copy.n) || self.faults && after.values().any(is_free),
                "{what}: {n} has {}",
                copy.n
            );
            if !self.cut.contains(id) {
                assert_eq!(copy.bytes.len(), files_of(msg).len(), "{what}: {n}");
            }
            // The row had a copy, and it is still there. When the message moved, an equal one that came to its folder
            // can have it: then each lies in the right folder.
            let had = held
                .get(n)
                .map(|(_, _, id)| id)
                .filter(|id| before.contains_key(*id));
            let has_equal = |had: &String| rows.iter().any(|(n, row)| row.2 == *had && is_equal(n));
            assert!(
                had.is_none_or(|had| had == id || self.moves && has_equal(had)),
                "{what}: {n}"
            );
        }
        let writes = after.keys().filter(|id| !before.contains_key(*id)).count();
        let new = after
            .keys()
            .filter(|id| !before.contains_key(*id) && !used.contains(id))
            .count();
        assert!(
            new == 0,
            "{what}: {new} of {writes} copies belong to nobody"
        );

        // Without a fault nothing is left to do.
        self.fake.heal();
        for run in 0..=usize::from(self.faults) {
            let now = (self.there(), changes(&self.fake), self.ledger().await);
            self.db.store.reconcile(self.db.me, self.job).await.unwrap();
            run_to_end(self.db, &self.fake, self.job).await;
            if run == usize::from(self.faults) {
                let then = (self.there(), changes(&self.fake), self.ledger().await);
                assert_eq!(then.1[now.1.len()..], [""; 0], "{what}");
                assert!(now.0 == then.0, "{what}: other copies");
                assert_eq!(now.2, then.2, "{what}");
            }
        }
    }

    async fn ledger_or_none(&self) -> BTreeMap<u32, Ended> {
        let rows = "select count(*)::text from ledger l join mailboxes m on m.id = l.mailbox_id where m.job_id = $1";
        if ask(self.db, self.job, rows).await == "0" {
            BTreeMap::new()
        } else {
            self.ledger().await
        }
    }

    /// The user moves a copy whose message has its Message-ID alone, so it is certain from the beginning.
    fn sort_during_the_run(&mut self) {
        let mut alone = Vec::new();
        for (id, (folder, copy)) in self.there() {
            let same = |msg: &&Msg| msg.message_id == copy.message_id;
            // One with files may need a repair, and this destination wants the right folder for it.
            let files = files_of(&self.known[&copy.n]);
            if copy.message_id.is_some()
                && files.is_empty()
                && self.known.values().filter(same).count() <= 2
            {
                alone.push((id, folder, copy.n));
            }
        }
        if !alone.is_empty() {
            let (_, folder, n) = alone.swap_remove(self.dice.roll(alone.len()));
            let to = ["Projects", "C"][self.dice.roll(2)];
            let write = 1 + self.dice.roll(2);
            let writes = self.fake.written().len();
            self.fake.after_writes(writes + write, move |fake| {
                fake.move_to(NEW, &[&folder], n, &[to]);
            });
        }
    }

    /// What the user does with the mail at both ends.
    async fn user(&mut self) {
        let rows = self.ledger().await;
        let held: HashSet<_> = rows
            .values()
            .filter(|row| row.0 == "Migrated")
            .map(|row| &row.2)
            .collect();
        for _ in 0..self.dice.roll(9) {
            if self.moves && self.dice.roll(3) == 0 {
                self.move_one(&rows);
                continue;
            }
            if self.dice.roll(3) == 0 {
                if self.arrives {
                    self.arrive();
                } else {
                    self.leave();
                }
                continue;
            }
            // Only copies that a row holds: of the others nobody can say whose they are once they have moved.
            let there = self.there().into_iter().filter(|(id, _)| held.contains(id));
            let there: Vec<_> = there.collect();
            if there.is_empty() {
                continue;
            }
            let (id, (folder, copy)) = &there[self.dice.roll(there.len())];
            // The first one of this number in its folder, because two can have it.
            let all = self.there();
            if all
                .values()
                .filter(|(at, other)| at == folder && other.n == copy.n)
                .count()
                > 1
            {
                continue;
            }
            match self.dice.roll(3) {
                0 => {
                    let to = ["Inbox", "A_B", "C", "Projects", "New"][self.dice.roll(5)];
                    self.fake.move_to(NEW, &[folder], copy.n, &[to]);
                }
                1 => {
                    self.fake.drop_files(NEW, &[folder], copy.n);
                    if id.starts_with("id-") {
                        self.cut.insert(id.clone());
                    }
                }
                _ => self.fake.remove(NEW, &[folder], copy.n),
            }
        }
    }

    /// The user moves a message at the source. Its copy stays where it is. One of several different ones with one
    /// Message-ID only when the ledger knows its copy: else it is a limit, as in `leave`.
    fn move_one(&mut self, rows: &BTreeMap<u32, Ended>) {
        let (at, to) = (self.dice.roll(12), self.dice.roll(PLACES.len()));
        let Some((&n, (from, msg))) = self.source.iter().nth(at) else {
            return;
        };
        let is_known = rows.get(&n).is_some_and(|row| row.0 == "Migrated");
        if *from != to && (is_known || self.is_alone(msg)) {
            self.fake
                .move_to(OLD, &[PLACES[*from].0], n, &[PLACES[to].0]);
            self.source.entry(n).and_modify(|it| it.0 = to);
        }
    }

    fn is_alone_or_away(&self, n: usize) -> bool {
        let found = u32::try_from(n).ok().and_then(|n| self.source.get(&n));
        found.is_none_or(|(_, msg)| self.is_alone(msg))
    }

    /// No different message has its Message-ID.
    fn is_alone(&self, msg: &Msg) -> bool {
        let mut known = self.known.values();
        let is_equal = |other| content(other) == content(msg);
        msg.message_id.is_none()
            || known.all(|other| other.message_id != msg.message_id || is_equal(other))
    }

    /// A message leaves the source. Not one of several different ones with one Message-ID: its copy stays, and
    /// one message and one entry are a match.
    fn leave(&mut self) {
        let found = self.source.iter().find(|(_, (_, msg))| self.is_alone(msg));
        if let Some((&n, &(folder, _))) = found {
            self.source.remove(&n);
            self.fake.remove(OLD, &[PLACES[folder].0], n);
        }
    }
}

/// The bytes of each file of a message.
fn files_of(msg: &Msg) -> Vec<Vec<u8>> {
    let raw = RawMessage(msg.raw.clone().into());
    let files: Vec<_> = (0..mime::attachments(&raw).len()).collect();
    let parts = mime::parts(&raw, &files).into_iter();
    parts.map(|part| part.bytes.to_vec()).collect()
}

const SEEDS: u64 = 150;

/// `ours`: the first copy was made by this job, else by another tool that finished only a part.
async fn random_mailboxes(ours: bool, faults: bool, moves: bool) {
    let db = db().await;
    let mut ended = [0, 0];
    for seed in 0..SEEDS {
        let fake = Fake::new();
        if moves {
            fake.keep_ids();
        }
        let job = if ours {
            approved(&db, &[A]).await
        } else {
            ready(&db, &[A]).await
        };
        let mut random = Random {
            dice: Dice(seed),
            db: &db,
            fake,
            job,
            source: BTreeMap::new(),
            known: BTreeMap::new(),
            next: 1,
            arrives: seed % 2 == 0,
            copies: if seed % 4 < 2 { 1 } else { 4 },
            faults,
            moves,
            cut: HashSet::new(),
            ended: [0, 0],
        };
        for _ in 0..=random.dice.roll(12) {
            random.arrive();
        }
        if ours {
            let status = run_to_end(random.db, &random.fake, job).await;
            assert_eq!(status, COMPLETED);
        } else {
            for n in random.source.keys().copied().collect::<Vec<_>>() {
                // Two of three.
                if random.dice.roll(3) > 0 {
                    random.copy_of_another_tool(n);
                }
            }
            random.check(&format!("seed {seed}, first run")).await;
        }
        for run in 2..=3 {
            random.user().await;
            random.check(&format!("seed {seed}, run {run}")).await;
        }
        ended = [ended[0] + random.ended[0], ended[1] + random.ended[1]];
    }
    // Else the model would be right about a program that gives up on everything.
    println!("rows {}, failed {}", ended[0], ended[1]);
    assert!(ended[1] * 5 < ended[0], "{ended:?}");
}

#[tokio::test]
async fn random_mailboxes_of_our_own_end_as_the_model_says() {
    random_mailboxes(true, false, false).await;
}

#[tokio::test]
async fn random_mailboxes_of_our_own_end_so_after_faults_too() {
    random_mailboxes(true, true, false).await;
}

#[tokio::test]
async fn random_mailboxes_of_another_tool_end_as_the_model_says() {
    random_mailboxes(false, false, false).await;
}

#[tokio::test]
async fn random_mailboxes_of_another_tool_end_so_after_faults_too() {
    random_mailboxes(false, true, false).await;
}

#[tokio::test]
async fn random_mailboxes_of_our_own_in_which_mail_moves_end_so_too() {
    random_mailboxes(true, false, true).await;
}

#[tokio::test]
async fn random_mailboxes_of_our_own_in_which_mail_moves_end_so_after_faults_too() {
    random_mailboxes(true, true, true).await;
}

#[tokio::test]
async fn random_mailboxes_of_another_tool_in_which_mail_moves_end_so_too() {
    random_mailboxes(false, false, true).await;
}

#[tokio::test]
async fn random_mailboxes_of_another_tool_in_which_mail_moves_end_so_after_faults_too() {
    random_mailboxes(false, true, true).await;
}

// ---------- messages with one Message-ID, against the truth ----------

/// The generator writes down whose copy each entry is: entry `1_000 * k + n` is one of message n. Nothing here
/// asks the program for it.
struct Twins {
    dice: Dice,
    fake: Arc<Fake>,
    /// The tool gave each copy its own date.
    loses_dates: bool,
    /// The folders of the source, and where each of them goes.
    folders: &'static [(&'static str, &'static str)],
    /// The folder of each message.
    at: BTreeMap<u32, usize>,
    /// Every message that was ever at the source, and when each entry counts as received.
    known: BTreeMap<u32, (u32, Msg)>,
    received: BTreeMap<u32, OffsetDateTime>,
    /// A run has seen them, and which of them are at the source no more.
    seen: HashSet<u32>,
    gone: HashSet<u32>,
    /// What the source cannot show, and whether that stays so.
    unseen: Unseen,
    is_for_ever: bool,
    /// Also makes the cases that the module comment names as limits.
    has_limits: bool,
    bad: Vec<String>,
    /// Rows, those that failed, and those of a clean group.
    ended: [usize; 3],
}

#[derive(Clone, Copy)]
enum Unseen {
    Nothing,
    Message(u32),
    Folder(&'static str),
}

/// The names of the files of an entry, and those of a message.
fn names_there(copy: &Copy) -> Vec<String> {
    let mut names: Vec<_> = copy.files.iter().flatten().cloned().collect();
    names.sort();
    names
}

fn names_of(text: &Msg) -> Vec<String> {
    let files = mime::attachments(&RawMessage(text.raw.clone().into()));
    let mut names: Vec<_> = files.into_iter().filter_map(|file| file.name).collect();
    names.sort();
    names
}

impl Twins {
    fn id(group: u32) -> Option<String> {
        msg(900 + group).message_id
    }

    /// One more message of this group. Its text is its own, or it is equal to an earlier one.
    fn arrive(&mut self, group: u32) -> u32 {
        let n = u32::try_from(self.known.len()).unwrap() + 1;
        let earlier = self.known.values().find(|(of, _)| *of == group);
        let new = match earlier {
            Some((_, earlier)) if self.dice.roll(8) == 0 => Msg {
                n,
                ..earlier.clone()
            },
            _ => {
                let mut new = twin(n, 900 + group);
                for file in 0..[0, 0, 1, 2][self.dice.roll(4)] {
                    let name = ["a.pdf", "b.pdf"][self.dice.roll(2)];
                    // The limit that a file with another name and nearly the same size counts as there.
                    let is_large = name == "b.pdf" && !self.has_limits;
                    let text = format!("{n}/{file}{}", " ".repeat(usize::from(is_large) * 9_000));
                    new = new.with(name, PDF, text.as_bytes());
                }
                let second = [0, 0, 5, 10][self.dice.roll(4)];
                new.received = msg(900 + group).received + time::Duration::seconds(second);
                // Two texts never have the same size here.
                new.size = new.size.map(|size| size * 100 + u64::from(n));
                new
            }
        };
        let folder = self.dice.roll(self.folders.len());
        self.fake
            .put(OLD, &[self.folders[folder].0], vec![new.clone()]);
        self.known.insert(n, (group, new));
        self.at.insert(n, folder);
        n
    }

    /// The destination folder of the message, also for an entry of it.
    fn home(&self, n: u32) -> &'static str {
        self.folders[self.at[&(n % 1_000)]].1
    }

    /// Where the entry lies.
    fn place(&self, n: u32) -> &'static str {
        let there = self.fake.everything_at(NEW).into_iter();
        let mut there = there.filter(|(_, copies)| copies.iter().any(|copy| copy.n == n));
        let (folder, _) = there.next().unwrap();
        let mut all = self.folders.iter().map(|(_, to)| *to);
        all.find(|to| *to == folder).unwrap()
    }

    fn delete(&self, n: u32) {
        self.fake.remove(NEW, &[self.place(n)], n);
    }

    /// An entry that is no work of ours: `kind` 1 and 2 are of the tool, 3 is of the person.
    fn store(&mut self, n: u32, kind: u32) {
        let (there, msg) = (1_000 * kind + n, self.known[&n].1.clone());
        let is_lost = match kind {
            3 => self.dice.roll(2) == 0,
            _ => self.loses_dates,
        };
        let received = if is_lost {
            common::msg(there).received
        } else {
            msg.received
        };
        self.received.insert(there, received);
        let entry = Msg {
            n: there,
            received,
            ..msg
        };
        // The person sorted some of them.
        let is_sorted = self.dice.roll(5) == 0;
        let to = match self.dice.roll(self.folders.len()) {
            any if is_sorted => self.folders[any].1,
            _ => self.home(n),
        };
        self.fake.put(NEW, &[to], vec![entry]);
        if kind < 3 && self.dice.roll(4) == 0 {
            self.strip(there);
        }
    }

    fn strip(&mut self, there: u32) {
        let keeps = self.dice.roll(3);
        let keeps = move |at| at + 1 == keeps;
        self.fake
            .keep_files(NEW, &[self.place(there)], there, keeps);
    }

    fn tool(&mut self, n: u32) {
        for (kind, sides, below) in [(1, 4, 3), (2, 6, 1), (3, 8, 1)] {
            if self.dice.roll(sides) < below {
                self.store(n, kind);
            }
        }
    }

    fn there(&self) -> BTreeMap<String, Copy> {
        let copies = self.fake.everything_at(NEW).into_iter();
        let copies = copies.flat_map(|(_, copies)| copies);
        copies.map(|copy| (copy.id.clone(), copy)).collect()
    }

    fn is_ours(copy: &Copy) -> bool {
        copy.n < 1_000
    }

    fn date(&self, copy: &Copy) -> OffsetDateTime {
        let own = || self.known[&(copy.n % 1_000)].1.received;
        self.received.get(&copy.n).copied().unwrap_or_else(own)
    }

    /// How many messages of the source, and how many of `copies`, have this text.
    fn count(
        &self,
        text: &Msg,
        copies: impl Fn(&Copy) -> bool,
        there: &BTreeMap<String, Copy>,
    ) -> usize {
        let same = |copy: &&Copy| content(&self.known[&(copy.n % 1_000)].1) == content(text);
        there
            .values()
            .filter(same)
            .filter(|copy| copies(copy))
            .count()
    }

    /// The limit that nobody can see: the copies look as if each message had its own, and one that is there twice
    /// has the place of one that is missing. Gives the entry too many.
    fn hidden(&self) -> Option<u32> {
        let there = self.there();
        let folders = self.folders.iter().map(|(_, to)| *to);
        for (group, to) in folders.flat_map(|to| (0..3).map(move |group| (group, to))) {
            let messages = self.known.iter().filter(|(n, _)| self.home(**n) == to);
            let messages = messages.filter(|(_, of)| of.0 == group);
            let messages: Vec<_> = messages.map(|(_, of)| &of.1).collect();
            let entries = there.values().filter(|copy| self.group(copy) == group);
            let entries: Vec<_> = entries.filter(|copy| self.place(copy.n) == to).collect();
            let seconds: HashSet<_> = messages.iter().map(|text| text.received).collect();
            let has_dates = entries
                .iter()
                .any(|copy| seconds.contains(&self.date(copy)));
            for second in seconds {
                let is_near = |date| !has_dates || date == second;
                let near = messages.iter().filter(|text| is_near(text.received));
                let near: Vec<_> = near.collect();
                let (mut missing, mut too_many) = (Vec::new(), Vec::new());
                let mut texts: Vec<_> = near.iter().map(|text| content(text)).collect();
                texts.sort();
                texts.dedup();
                for text in texts {
                    let same = near.iter().filter(|other| content(other) == text);
                    let same: Vec<_> = same.collect();
                    let is_own = |copy: &&&Copy| content(self.own(copy)) == text;
                    let has = entries.iter().filter(is_own).count();
                    missing.extend((has..same.len()).map(|_| names_of(same[0])));
                    let copies = entries.iter().filter(is_own);
                    let copies = copies.filter(|copy| is_near(self.date(copy)));
                    let mut copies: Vec<_> = copies.collect();
                    let whole = names_of(same[0]).len();
                    // Those that are whole first, and of them our own.
                    copies.sort_by_key(|copy| (whole - copy.files.len(), copy.n));
                    too_many.extend(copies.into_iter().skip(same.len()).copied());
                }
                let mut look: Vec<_> = too_many.iter().map(|copy| names_there(copy)).collect();
                look.sort();
                missing.sort();
                // Or a copy without one of its files looks like a third message: all of them say "complete".
                let mut wanted: Vec<_> = near.iter().map(|text| names_of(text)).collect();
                let has = entries.iter().filter(|copy| is_near(self.date(copy)));
                let mut has: Vec<_> = has.map(|copy| names_there(copy)).collect();
                wanted.sort();
                has.sort();
                let is_hidden = missing == look || (wanted == has && !too_many.is_empty());
                if !missing.is_empty() && is_hidden {
                    return Some(too_many[0].n);
                }
            }
        }
        None
    }

    /// The limits about a message of another folder whose copy lies in the folder of this one. Gives that entry.
    fn foreign(&self) -> Option<u32> {
        let there = self.there();
        let knows =
            |n: &u32| self.seen.contains(n) || !(self.gone.contains(n) || self.is_unseen(*n));
        let is_foreign = |entry: &&Copy| {
            let (to, own) = (self.place(entry.n), content(self.own(entry)));
            let owners = self.known.iter().filter(|(_, of)| content(&of.1) == own);
            let owners: Vec<_> = owners.map(|(n, _)| n).collect();
            if owners.iter().any(|n| self.home(**n) == to) {
                return false;
            }
            let is_known = owners.iter().any(|n| knows(n));
            let has_date = self.date(entry) == self.own(entry).received;
            // Of two copies the ledger knows one, and then this one is like mail to oneself.
            let same = |copy: &&Copy| copy.n > 1_000 && content(self.own(copy)) == own;
            let is_told = is_known && has_date && there.values().filter(same).count() == 1;
            let is_held = is_known || matches!(self.unseen, Unseen::Folder(_));
            let names = names_there(entry);
            let here = self.known.iter().filter(|(n, of)| {
                let is_open = !self.gone.contains(n) && !self.is_unseen(**n);
                of.0 == self.group(entry) && self.home(**n) == to && is_open
            });
            here.clone().any(|(_, (_, text))| {
                let files = names_of(text);
                let is_equal = |other: &Msg| content(other) == content(text);
                let whole = there.values().filter(|copy| {
                    let is_whole = copy.files.len() == files.len();
                    is_equal(self.own(copy)) && is_whole && self.place(copy.n) == to
                });
                let messages = here.clone().filter(|(_, (_, other))| is_equal(other));
                let looks_whole = files.iter().all(|name| names.contains(name));
                whole.count() < messages.count()
                    && (self.date(entry) == text.received || !is_told && (looks_whole || !is_held))
            })
        };
        there.values().find(is_foreign).map(|entry| entry.n)
    }

    fn group(&self, copy: &Copy) -> u32 {
        self.known[&(copy.n % 1_000)].0
    }

    fn own(&self, copy: &Copy) -> &Msg {
        &self.known[&(copy.n % 1_000)].1
    }

    /// The limit that an unsure pair is stored: once one of two copies that look alike is gone or lacks a file,
    /// the answer is that of the wrong message.
    fn is_like_another(&self, copy: &Copy) -> bool {
        let own = self.own(copy);
        let has_date = self.date(copy) == own.received;
        self.known.values().any(|(group, other)| {
            *group == self.group(copy)
                && content(other) != content(own)
                && (!has_date || other.received == own.received)
                && names_of(other) == names_of(own)
        })
    }

    fn is_unseen(&self, n: u32) -> bool {
        match self.unseen {
            Unseen::Nothing => false,
            Unseen::Message(one) => one == n,
            Unseen::Folder(folder) => {
                self.folders[self.at[&n]].0 == folder && !self.gone.contains(&n)
            }
        }
    }

    /// The limits about a message that the source does not show: its copy looks like that of another one.
    fn is_mistaken(&self) -> bool {
        let there = self.there();
        let (unseen, seen): (Vec<_>, Vec<_>) =
            self.known.iter().partition(|of| self.is_unseen(*of.0));
        let copies = |text: &Msg, to: &str| {
            let text = content(text);
            let here = there.values().filter(|copy| self.place(copy.n) == to);
            let own = here.filter(|copy| content(self.own(copy)) == text);
            own.collect::<Vec<_>>()
        };
        seen.iter().any(|(n, (group, text))| {
            let to = self.home(**n);
            let names = names_of(text);
            let whole = copies(text, to).into_iter();
            let whole = whole.filter(|copy| copy.files.len() == names.len());
            let equal = seen.iter().filter(|of| content(&of.1.1) == content(text));
            let equal = equal.filter(|(n, _)| self.home(**n) == to);
            let has_copy = whole.count() >= equal.count();
            let unseen = unseen.iter().filter(|(_, (of, _))| of == group);
            let unseen = unseen.filter(|(n, _)| self.home(**n) == to);
            !has_copy
                && unseen
                    .flat_map(|(_, (_, other))| copies(other, to))
                    .any(|copy| {
                        let there = names_there(copy);
                        self.date(copy) == text.received
                            || names.iter().all(|name| there.contains(name))
                    })
        })
    }

    /// The source refuses what it does not show, in this run.
    fn refuse(&mut self) {
        for (folder, _) in self.folders {
            let call = match self.unseen {
                Unseen::Folder(refused) if refused == *folder => format!("list_messages {folder}"),
                Unseen::Message(n) => format!("list_messages {folder} {n}"),
                _ => continue,
            };
            self.fake.fail(&call, usize::MAX, unreadable());
        }
    }

    /// Check 1: only the copy of a message whose Message-ID stands once gets files, and only its own. When the source
    /// does not show everything, the copy has the second of its message too.
    fn changed(
        &self,
        before: &BTreeMap<String, Copy>,
        after: &BTreeMap<String, Copy>,
        places: &HashMap<u32, &str>,
    ) -> Vec<String> {
        let mut bad = Vec::new();
        for (id, was) in before {
            let Some(is) = after.get(id) else {
                bad.push(format!("{} is gone", was.n));
                continue;
            };
            let (group, own) = &self.known[&(was.n % 1_000)];
            // An entry of an equal message is as good as one of its own.
            let place = places[&was.n];
            let mut equal = self
                .known
                .iter()
                .filter(|(_, of)| content(&of.1) == content(own));
            let is_at_home = equal.any(|(n, _)| self.home(*n) == place);
            let home = if is_at_home { place } else { self.home(was.n) };
            let twins = self.known.iter().filter(|(_, of)| of.0 == *group);
            let twins = twins.filter(|(n, _)| self.home(**n) == home);
            let is_sure = twins.clone().count() == 1 || self.date(was) == own.received;
            let own = files_of(own);
            let alone = is_sure
                && twins.filter(|(n, _)| !self.is_unseen(**n)).count() == 1
                && before
                    .values()
                    .filter(|copy| copy.message_id == Self::id(*group))
                    .filter(|copy| copy.n == was.n || places[&copy.n] == home)
                    .count()
                    == 1;
            let mut added = is.bytes.clone();
            for bytes in &was.bytes {
                added.retain(|one| one != bytes);
            }
            let is_own =
                added.iter().all(|bytes| own.contains(bytes)) && is.bytes.len() <= own.len();
            if was != is && !(alone && is_own) {
                bad.push(format!(
                    "{} has changed: {:?} {:?}",
                    was.n, was.files, is.files
                ));
            }
        }
        bad
    }

    async fn check(&mut self, db: &Db, job: Uuid, what: &str) {
        if !self.has_limits {
            if self.is_mistaken() || self.foreign().is_some() {
                self.unseen = Unseen::Nothing;
            }
            while let Some(entry) = self.hidden().or_else(|| self.foreign()) {
                self.delete(entry);
            }
        }
        self.refuse();
        let before = self.there();
        let places = before.values().map(|copy| (copy.n, self.place(copy.n)));
        let places: HashMap<_, _> = places.collect();
        let status = reconcile(db, &self.fake, job).await;
        self.fake.heal();
        let after = self.there();
        let seen = self.known.keys().filter(|n| !self.is_unseen(**n));
        self.seen.extend(seen.copied().collect::<Vec<_>>());
        let mut bad = self.changed(&before, &after, &places);
        let rows = self.rows(db, job, "Failed").await;
        let done = self.rows(db, job, "Migrated").await;
        for (n, (group, text)) in &self.known {
            if self.gone.contains(n) {
                continue;
            }
            let same = |(_, (_, other)): &(&u32, &(u32, Msg))| content(other) == content(text);
            let equal = self.known.iter().filter(same);
            let is_here = |copy: &Copy| self.place(copy.n) == self.home(*n);
            let ever = equal
                .clone()
                .filter(|(m, _)| self.home(**m) == self.home(*n));
            let ever = ever.count();
            let messages = equal.filter(|(n, _)| !self.gone.contains(n)).count();
            // 2. Completed: each message has a whole copy of its own.
            let is_whole = |copy: &Copy| copy.bytes.len() == files_of(text).len();
            if status == COMPLETED && self.count(text, is_whole, &after) < messages {
                bad.push(format!("{n} is not there"));
            }
            // The same for each row that is done. Of two folders that become one the warning can be at the wrong row.
            let merged = self.folders.iter().filter(|(_, to)| *to == self.home(*n));
            let is_done = merged.count() == 1 && done.contains(n) && !self.is_unseen(*n);
            if is_done && self.count(text, is_whole, &after) == 0 {
                bad.push(format!("{n} is done and not there"));
            }
            // 3. A whole copy with the date of its message, in the folder of it, is not made again.
            let has_date =
                |copy: &Copy| is_whole(copy) && self.date(copy) == text.received && is_here(copy);
            let had = self.count(text, has_date, &before);
            let new = |copy: &Copy| !before.contains_key(&copy.id) && is_here(copy);
            if self.count(text, new, &after) > ever.saturating_sub(had) {
                bad.push(format!("{n} is copied again"));
            }
            // And the program does not give up on everything: dates and files say all here.
            let mut seconds = HashSet::new();
            let twins = self.known.values().filter(|of| of.0 == *group);
            let is_clean = matches!(self.unseen, Unseen::Nothing)
                && twins
                    .map(|of| of.1.received)
                    .all(|date| seconds.insert(date))
                && before
                    .values()
                    .filter(|copy| copy.message_id == Self::id(*group))
                    .all(|copy| {
                        let own = &self.known[&(copy.n % 1_000)].1;
                        self.date(copy) == own.received
                            && copy.bytes.len() == files_of(own).len()
                            && self.home(copy.n) == places[&copy.n]
                    });
            self.ended[0] += 1;
            self.ended[1] += usize::from(rows.contains(n));
            self.ended[2] += usize::from(is_clean);
            if is_clean && rows.contains(n) {
                bad.push(format!("{n} is left alone"));
            }
        }
        let bad = bad.into_iter().map(|bad| format!("{what}: {bad}"));
        self.bad.extend(bad);
        if !self.is_for_ever {
            self.unseen = Unseen::Nothing;
        }
    }

    /// The messages whose row has this status.
    async fn rows(&self, db: &Db, job: Uuid, status: &str) -> HashSet<u32> {
        let rows = format!(
            "select coalesce(string_agg(l.source_ref, ' '), '') from ledger l
             join mailboxes m on m.id = l.mailbox_id where m.job_id = $1 and l.status = '{status}'"
        );
        let rows = ask(db, job, &rows).await;
        rows.split_whitespace()
            .map(|n| n.parse().unwrap())
            .collect()
    }

    /// Between two runs: mail arrives and leaves, and the person works in the new mailbox.
    fn meanwhile(&mut self) {
        for _ in 0..=self.dice.roll(3) {
            let some = 1 + u32::try_from(self.dice.roll(self.known.len())).unwrap();
            let there: Vec<_> = self.there().into_values().collect();
            let copy = (!there.is_empty()).then(|| &there[self.dice.roll(there.len())]);
            let copy = copy.filter(|copy| self.has_limits || !self.is_like_another(copy));
            match self.dice.roll(if self.is_split() { 7 } else { 5 }) {
                0 | 1 => {
                    let n = self.arrive(self.known[&some].0);
                    self.tool(n);
                }
                // Of mail that left before the program saw it nobody can say whose the copy is.
                2 if self.seen.contains(&some) && self.gone.insert(some) => {
                    let (folder, _) = self.folders[self.at[&some]];
                    self.fake.remove(OLD, &[folder], some);
                }
                // The person moves a message at the source. It comes with another number.
                5 if self.seen.contains(&some) && self.gone.insert(some) => {
                    let (group, text) = self.known[&some].clone();
                    self.fake
                        .remove(OLD, &[self.folders[self.at[&some]].0], some);
                    let n = u32::try_from(self.known.len()).unwrap() + 1;
                    let to = self.dice.roll(self.folders.len());
                    let text = Msg { n, ..text };
                    self.fake
                        .put(OLD, &[self.folders[to].0], vec![text.clone()]);
                    self.known.insert(n, (group, text));
                    self.at.insert(n, to);
                }
                6 => {
                    let to = self.folders[self.dice.roll(self.folders.len())].1;
                    if let Some(copy) = copy.filter(|copy| self.place(copy.n) != to) {
                        self.fake.move_to(NEW, &[self.place(copy.n)], copy.n, &[to]);
                    }
                }
                3 => {
                    if let Some(copy) = copy {
                        self.delete(copy.n);
                    }
                }
                _ => {
                    if let Some(copy) = copy.filter(|copy| !Self::is_ours(copy)) {
                        self.strip(copy.n);
                    }
                }
            }
        }
    }

    /// They go to more than one folder.
    fn is_split(&self) -> bool {
        self.folders.iter().any(|(_, to)| *to != self.folders[0].1)
    }
}

/// The folders of the source, and where each of them goes.
const ROUTES: [&[(&str, &str)]; 8] = [
    &[("Inbox", "Inbox")],
    &[("A:B", "A_B"), ("A?B", "A_B")],
    &[("A?B", "A_B"), ("A:B", "A_B"), ("A*B", "A_B")],
    &[("Work", "Work"), ("work", "Work")],
    &[("Inbox", "Inbox"), ("Lists", "Lists")],
    &[("Lists", "Lists"), ("Inbox", "Inbox")],
    &[("Sent", "Sent"), ("A:B", "A_B"), ("A?B", "A_B")],
    &[("A:B", "A_B"), ("Sent", "Sent"), ("A?B", "A_B")],
];

const TWINS: u64 = 250;

/// The wrong results. `part`: the four of them run beside each other.
async fn random_twins(part: u64, has_limits: bool) -> Vec<String> {
    let db = db().await;
    let (mut bad, mut ended) = (Vec::new(), [0; 3]);
    for seed in part * TWINS..(part + 1) * TWINS {
        let mut dice = Dice(seed);
        let folders = ROUTES[dice.roll(ROUTES.len())];
        let mut twins = Twins {
            loses_dates: dice.roll(3) == 0,
            dice,
            fake: Fake::new(),
            folders,
            at: BTreeMap::new(),
            known: BTreeMap::new(),
            received: BTreeMap::new(),
            seen: HashSet::new(),
            gone: HashSet::new(),
            unseen: Unseen::Nothing,
            is_for_ever: false,
            has_limits,
            bad: Vec::new(),
            ended: [0; 3],
        };
        for group in 0..3 {
            for _ in 0..[1, 2, 2, 3][twins.dice.roll(4)] {
                let n = twins.arrive(group);
                twins.tool(n);
            }
        }
        twins.is_for_ever = twins.dice.roll(3) == 0;
        twins.unseen = match twins.dice.roll(6) {
            0 => Unseen::Folder(folders[twins.dice.roll(folders.len())].0),
            1 => Unseen::Message(1 + u32::try_from(twins.dice.roll(twins.known.len())).unwrap()),
            _ => Unseen::Nothing,
        };
        // Our own job was here before, and some of its copies failed.
        let was_here = twins.dice.roll(4) == 0;
        let job = if was_here {
            let job = approved(&db, &[A]).await;
            for n in 1..=twins.known.len() {
                if twins.dice.roll(3) == 0 {
                    twins.fake.fail(&format!("write {n}"), 1, invalid());
                }
            }
            run_to_end(&db, &twins.fake, job).await;
            twins.fake.heal();
            job
        } else {
            ready(&db, &[A]).await
        };
        for run in 1..=2 {
            twins
                .check(&db, job, &format!("seed {seed}, run {run}"))
                .await;
            twins.meanwhile();
        }
        bad.append(&mut twins.bad);
        for (all, one) in ended.iter_mut().zip(twins.ended) {
            *all += one;
        }
    }
    let [rows, failed, clean] = ended;
    println!(
        "rows {rows}, failed {failed}, in a clean group {clean}, wrong {}",
        bad.len()
    );
    // None of a run in which the source does not show everything.
    assert!(clean * 8 > rows, "{ended:?}");
    bad
}

#[tokio::test]
async fn random_twins_against_the_truth_1() {
    assert_eq!(random_twins(0, false).await, [""; 0]);
}

#[tokio::test]
async fn random_twins_against_the_truth_2() {
    assert_eq!(random_twins(1, false).await, [""; 0]);
}

#[tokio::test]
async fn random_twins_against_the_truth_3() {
    assert_eq!(random_twins(2, false).await, [""; 0]);
}

#[tokio::test]
async fn random_twins_against_the_truth_4() {
    assert_eq!(random_twins(3, false).await, [""; 0]);
}

/// So the four above leave something out only where the module comment names a limit.
#[tokio::test]
async fn random_twins_meet_the_named_limits_with_the_switch() {
    assert_ne!(random_twins(0, true).await, [""; 0]);
}

/// WRK-27: the start of the window is inside, its end is not.
#[tokio::test]
async fn a_repair_copies_only_what_is_inside_the_window() {
    let (db, fake, job) = pair(&[(INBOX, msgs(1..=4))], &[]).await;
    let mut window = scope(&[A]);
    (window.since, window.before) = (Some(msg(2).received), Some(msg(4).received));
    db.store.set_scope(db.me, job, window).await.unwrap();
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(at_new(&fake, INBOX), ids(2..=3));
    assert_eq!(counts(&db, job).await, [2, 2, 0, 0]);
}

/// CORE-8: both ends clean a Message-ID in the same way.
#[tokio::test]
async fn an_id_in_other_letters_at_the_destination_is_the_same_message() {
    let id = "<M1@EXAMPLE.COM>";
    let there = Msg {
        message_id: Some(id.to_owned()),
        ..msg(1)
    };
    let (db, fake, job) = pair(&[(INBOX, msgs([1]))], &[(INBOX, vec![there])]).await;
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(at_new(&fake, INBOX), [id]);
    assert_eq!(changes(&fake), [""; 0]);
    assert_eq!(counts(&db, job).await, [1, 0, 1, 0]);
}
