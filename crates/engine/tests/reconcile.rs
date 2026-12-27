//! Check and repair: the two live mailboxes decide what is copied and what is added.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
    time::Duration,
};

use common::{
    Block, Db, Fake, Log, Msg, approved, db, engine, engine_with, finished, msg, ready, run_to_end,
    run_to_end_with,
};
use emaigrator_core::{
    EngineSettings, ErrorClass, ErrorCode, JobStatus, MailError, MailboxStatus, Mode,
};
use emaigrator_engine::{AuditFilter, Mailbox, Page};
use sqlx::AssertSqlSafe;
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
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), ["write 3"]);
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

/// Every kind of message: 1 is lost, 2 and 4 lack their file, the user moved 4, 3 and 5 are complete, another
/// tool copied 6 without its file, and 7 is new and has no Message-ID.
async fn every_kind() -> (Db, Arc<Fake>, Uuid) {
    let file = |n| msg(n).with("a.pdf", PDF, b"one");
    let (db, fake, job) = copied(&[
        (&["A"], vec![msg(1), file(2), file(3)]),
        (&["B"], vec![file(4), msg(5)]),
    ])
    .await;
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
        at(2, "A", 1),
        at(3, "A", 1),
        at(4, "Projects", 1),
        at(5, "B", 0),
        at(6, "A", 1),
        at(7, "A", 0),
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
        assert_eq!(counts(&db, job).await[0], 7, "{what}");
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
        assert_eq!(once(&fake), 7, "{what}");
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
    fake.fail("list_entries Inbox 2", 1, away());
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

fn with_pdf() -> Msg {
    msg(1).with("a.pdf", PDF, b"one")
}

#[tokio::test]
async fn a_signed_or_encrypted_message_is_never_changed() {
    for (name, kind) in [
        ("smime.p7s", "application/pkcs7-signature"),
        ("smime.p7m", "application/pkcs7-mime"),
        ("signature.asc", "application/pgp-signature"),
        ("version.txt", "application/pgp-encrypted"),
    ] {
        let sealed = with_pdf().with(name, kind, b"sealed");
        let (db, fake, job) = bare(sealed).await;
        assert_eq!(reconcile(&db, &fake, job).await, COMPLETED, "{kind}");
        assert_eq!(changes(&fake), [""; 0], "{kind}");
        assert_eq!(times(&fake, "attachments_of 1"), 0, "{kind}");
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
    let mail = (1..=21).map(|n| msg(n).with("a.pdf", PDF, b"one"));
    let (db, fake, job) = copied(&[(INBOX, mail.collect())]).await;
    fake.drop_files(NEW, INBOX, 21);
    fake.fail("add_attachments 21", usize::MAX, away());
    three_attempts(&db, job).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Failed);
    let why = code(&db, job).await;
    assert_eq!(why.as_deref(), Some("engine:unreachable"));
}

#[tokio::test]
async fn a_finished_folder_gives_the_attempts_back() {
    let folders: Vec<_> = (0..12).map(|n| format!("F{n}")).collect();
    let folders: Vec<_> = folders.iter().map(|name| [name.as_str()]).collect();
    let mail: Vec<(&[&str], _)> = (1..)
        .zip(&folders)
        .map(|(n, f)| (&f[..], msgs([n])))
        .collect();
    let (db, fake, job) = copied(&mail).await;
    for [folder] in &folders {
        fake.fail(&format!("list_entries {folder}"), 1, away());
    }
    three_attempts(&db, job).await;
    assert_eq!(run_to_end(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake).len(), 12);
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
    let done = [1, 2].map(|n| msg(n).with("a.pdf", PDF, b"one"));
    let (db, fake, job) = copied(&[(INBOX, [done.to_vec(), msgs([3])].concat())]).await;
    // 1 is lost, the repair of 2 fails, 3 is whole, 4 came with another tool and without its file.
    fake.remove(NEW, INBOX, 1);
    fake.drop_files(NEW, INBOX, 2);
    fake.fail("add_attachments 2", 1, invalid());
    let more = vec![msg(4).with("a.pdf", PDF, b"one"), msg(5)];
    fake.put(OLD, INBOX, more);
    fake.put(NEW, INBOX, msgs([4]));
    let block = fake.block("write 5");
    db.store.reconcile(db.me, job).await.unwrap();
    let look = shown(&db, job, block, [5, 1, 2, 1]);
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), look);
    assert_eq!(status, PARTIAL);
    assert_eq!(counts(&db, job).await, [5, 2, 2, 1]);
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
    let twin = Msg { n: 2, ..msg(1) };
    let (db, fake, job) = pair(&[(INBOX, vec![with_pdf(), twin])], &[(INBOX, msgs([1]))]).await;
    fake.fail("add_attachments 1", 1, invalid());
    fake.fail("write 2", 1, away());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    assert_eq!(times(&fake, "write 2"), 2);
    assert_eq!(at_new(&fake, INBOX), ids([1, 1]));
    assert_eq!(counts(&db, job).await, [2, 1, 0, 1]);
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

#[tokio::test]
async fn a_message_that_vanishes_at_the_source_changes_nothing() {
    // Its copy lacks a file, or there is no copy.
    let vanished = error(ErrorClass::Gone, "imap:message-gone");
    let (db, fake, job) = bare(with_pdf()).await;
    fake.fail("open Inbox 1", 1, vanished.clone());
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake), [""; 0]);
    assert_eq!(row(&db, job, 1).await, "Migrated");

    let (db, fake, job) = copied(&[(INBOX, msgs([1, 2]))]).await;
    fake.remove(NEW, INBOX, 1);
    fake.fail("open Inbox 1", 1, vanished);
    assert_eq!(reconcile(&db, &fake, job).await, COMPLETED);
    assert_eq!(changes(&fake).len(), 2);
    assert_eq!(row(&db, job, 1).await, "Skipped engine:source-gone");
}

#[tokio::test]
async fn a_failed_repair_of_our_own_copy_leaves_no_id_of_a_draft() {
    let (db, fake, job) = copied(&[(INBOX, vec![with_pdf()])]).await;
    fake.drop_files(NEW, INBOX, 1);
    fake.fail("add_attachments 1", 1, invalid());
    assert_eq!(reconcile(&db, &fake, job).await, PARTIAL);
    // The next write would take it for half a message, and remove it.
    assert_eq!(ids_of_rows(&db, job).await, ["-"]);
    fake.move_to(NEW, INBOX, 1, &["Projects"]);
    assert_eq!(rerun(&db, &fake, job).await, COMPLETED);
    assert_eq!(fake.files_of(NEW, &["Projects"], 1), names(&["a.pdf"]));
    assert_eq!(
        changes(&fake),
        ["write 1", "add_attachments 1", "add_attachments 1"]
    );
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
    // One look at the folder, one more for the one that is missing, and two in search of a moved one.
    assert_eq!(times(&fake, "list_entries Inbox"), 5);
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

/// Message n with the Message-ID and the files of `like`, or without a Message-ID.
fn random_message(n: u32, like: Option<u32>) -> Msg {
    let model = msg(like.unwrap_or(n));
    let files = like.unwrap_or(n) % 3;
    let model = (0..files).fold(model, |model, file| {
        model.with(&format!("{file}.pdf"), PDF, b"one")
    });
    Msg {
        n,
        message_id: like.and(model.message_id.clone()),
        ..model
    }
}

struct Random<'a> {
    dice: Dice,
    db: &'a Db,
    fake: Arc<Fake>,
    job: Uuid,
    /// The source: folder by message, and what the message is like.
    source: BTreeMap<u32, (usize, Option<u32>)>,
    next: u32,
    /// Mail arrives at the source, or else it leaves. Never both: a new message takes the copy of an equal one
    /// that is gone, and rightly so.
    arrives: bool,
    /// So many at a time.
    copies: usize,
}

impl Random<'_> {
    fn arrive(&mut self) -> u32 {
        let (n, folder) = (self.next, self.dice.roll(PLACES.len()));
        self.next += 1;
        let like = self.dice.roll(6);
        let like = (like < 4).then(|| 501 + u32::try_from(like).unwrap());
        self.source.insert(n, (folder, like));
        let new = vec![random_message(n, like)];
        self.fake.put(OLD, &[PLACES[folder].0], new);
        n
    }

    /// By message of the source the id of its copy, as the ledger has it.
    async fn held(&self) -> BTreeMap<u32, String> {
        let held =
            "select string_agg(l.source_ref || ' ' || coalesce(l.dest_id, '-'), ',') from ledger l
                    join mailboxes m on m.id = l.mailbox_id where m.job_id = $1";
        let held = ask(self.db, self.job, held).await;
        let pair = |row: &str| {
            let (n, id) = row.split_once(' ').unwrap();
            (n.parse().unwrap(), id.to_owned())
        };
        held.split(',').map(pair).collect()
    }

    /// Runs the job and compares: so many messages more, nothing gone, and every message of the source has a
    /// whole copy of its own.
    async fn check(&self, writes: usize, what: &str) {
        let there = |fake: &Fake| {
            let folders = fake.everything_at(NEW).into_iter();
            let copies = folders.flat_map(|(folder, copies)| {
                let copies = copies.into_iter();
                copies.map(move |copy| (copy.id.clone(), (folder.clone(), copy)))
            });
            copies.collect::<BTreeMap<_, _>>()
        };
        let before = there(&self.fake);
        self.db.store.reconcile(self.db.me, self.job).await.unwrap();
        let settings = EngineSettings {
            copies_per_mailbox: self.copies,
            ..EngineSettings::default()
        };
        let status = run_to_end_with(self.db, &self.fake, self.job, settings).await;
        assert_eq!(status, COMPLETED, "{what}");
        let after = there(&self.fake);
        for (id, (folder, _)) in &before {
            assert_eq!(&after[id].0, folder, "{what}");
        }
        assert_eq!(after.len(), before.len() + writes, "{what}");
        let (held, mut used) = (self.held().await, HashSet::new());
        for (n, (_, like)) in &self.source {
            let id = &held[n];
            assert!(used.insert(id), "{what}: {id} answers for two");
            let copy = &after[id].1;
            let wanted = random_message(*n, *like);
            assert_eq!(copy.message_id, wanted.message_id, "{what}");
            let mut files = copy.files.clone();
            files.sort();
            let wanted: Vec<_> = (0..like.unwrap_or(*n) % 3)
                .map(|file| Some(format!("{file}.pdf")))
                .collect();
            assert_eq!(files, wanted, "{what}: {n}");
        }
        assert_at_rest(self.db, &self.fake, self.job, what).await;
    }

    /// What the user does with the mail at both ends. Returns how many copies are missing then.
    async fn user(&mut self) -> usize {
        let held = self.held().await;
        let (mut missing, mut removed) = (0, HashSet::new());
        for _ in 0..self.dice.roll(9) {
            if self.dice.roll(3) == 0 {
                if self.arrives {
                    self.arrive();
                    missing += 1;
                } else if let Some((&n, &(folder, _))) = self.source.first_key_value() {
                    self.source.remove(&n);
                    self.fake.remove(OLD, &[PLACES[folder].0], n);
                }
                continue;
            }
            let there = self.fake.everything_at(NEW).into_iter();
            let there = there.flat_map(|(folder, copies)| {
                let copies = copies.into_iter();
                copies.map(move |copy| (folder.clone(), copy))
            });
            let there: Vec<_> = there.collect();
            if there.is_empty() {
                continue;
            }
            let (folder, copy) = &there[self.dice.roll(there.len())];
            match self.dice.roll(3) {
                0 => {
                    let to = ["Inbox", "A_B", "C", "Projects", "New"][self.dice.roll(5)];
                    self.fake.move_to(NEW, &[folder], copy.n, &[to]);
                }
                1 => self.fake.drop_files(NEW, &[folder], copy.n),
                _ => {
                    self.fake.remove(NEW, &[folder], copy.n);
                    removed.insert(copy.id.clone());
                }
            }
        }
        let lost = held
            .iter()
            .filter(|(n, id)| self.source.contains_key(n) && removed.contains(*id));
        missing + lost.count()
    }
}

/// `ours`: the first copy was made by this job, else by another tool that finished only a part.
async fn random_mailboxes(ours: bool) {
    let db = db().await;
    for seed in 0..40 {
        let fake = Fake::new();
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
            next: 1,
            arrives: seed % 2 == 0,
            copies: if seed % 4 < 2 { 1 } else { 4 },
        };
        for _ in 0..=random.dice.roll(12) {
            random.arrive();
        }
        if ours {
            let status = run_to_end(random.db, &random.fake, job).await;
            assert_eq!(status, COMPLETED);
        } else {
            let mut writes = 0;
            for (n, (folder, like)) in random.source.clone() {
                // Every second one, some of them without files.
                if random.dice.roll(2) == 0 {
                    let mut copy = random_message(n + 1_000, like);
                    if random.dice.roll(3) == 0 {
                        copy.raw = msg(like.unwrap_or(n)).raw;
                    }
                    random.fake.put(NEW, &[PLACES[folder].1], vec![copy]);
                    // Without a Message-ID nobody can know it.
                    writes += usize::from(like.is_none());
                } else {
                    writes += 1;
                }
            }
            random
                .check(writes, &format!("seed {seed}, first run"))
                .await;
        }
        for run in 2..=3 {
            let missing = random.user().await;
            random
                .check(missing, &format!("seed {seed}, run {run}"))
                .await;
        }
    }
}

#[tokio::test]
async fn random_mailboxes_of_our_own_end_as_the_model_says() {
    random_mailboxes(true).await;
}

#[tokio::test]
async fn random_mailboxes_of_another_tool_end_as_the_model_says() {
    random_mailboxes(false).await;
}
