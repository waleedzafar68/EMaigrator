//! A message that moves at the source is one message with one copy, when the source keeps its id.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::sync::Arc;

use common::{Db, Fake, Msg, approved, db, engine, finished, msg, run_to_end};
use emaigrator_core::{ErrorClass, ErrorCode, JobStatus, MailError, RetentionSettings};
use emaigrator_engine::{AuditFilter, Page, sweep};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const PAIR: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const OLD: &str = PAIR.0;
const NEW: &str = PAIR.1;
const COMPLETED: JobStatus = JobStatus::Completed;
const PARTIAL: JobStatus = JobStatus::Partial;
const FAILED: JobStatus = JobStatus::Failed;
const PDF: &str = "application/pdf";

fn error(class: ErrorClass, code: &str) -> MailError {
    let code = ErrorCode::new(code);
    MailError { class, code }
}

fn refused() -> MailError {
    error(ErrorClass::Rejected, "graph:400:ErrorInvalidRequest")
}

/// Ends the mailbox at once.
fn fatal() -> MailError {
    error(ErrorClass::Fatal, "graph:403:ErrorAccessDenied")
}

struct World {
    db: Db,
    fake: Arc<Fake>,
    job: Uuid,
}

/// A mailbox with these messages, each named by its folder, and an approved job.
async fn world(mail: &[(&str, u32)]) -> World {
    let (db, fake) = (db().await, Fake::new());
    fake.keep_ids();
    for &(folder, n) in mail {
        fake.put(OLD, &[folder], vec![msg(n)]);
    }
    let job = approved(&db, &[PAIR]).await;
    World { db, fake, job }
}

/// The same after its first run.
async fn copied(mail: &[(&str, u32)]) -> World {
    let world = world(mail).await;
    assert_eq!(world.end().await, COMPLETED);
    world
}

impl World {
    async fn end(&self) -> JobStatus {
        run_to_end(&self.db, &self.fake, self.job).await
    }

    /// Check and repair: it lists, copies what is new or lost, and checks.
    async fn again(&self) -> JobStatus {
        let (store, me) = (&self.db.store, self.db.me);
        store.reconcile(me, self.job).await.unwrap();
        self.end().await
    }

    /// Run again as a plain copy.
    async fn copy_again(&self) -> JobStatus {
        self.sql("update jobs set mode = 'migrate' where id = $1")
            .await;
        let (store, me) = (&self.db.store, self.db.me);
        store.rerun(me, self.job).await.unwrap();
        self.end().await
    }

    fn move_it(&self, from: &str, n: u32, to: &str) {
        self.fake.move_to(OLD, &[from], n, &[to]);
    }

    /// Folder and number of each copy.
    fn there(&self) -> Vec<String> {
        let folders = self.fake.everything_at(NEW).into_iter();
        let mut all: Vec<_> = folders
            .flat_map(|(folder, copies)| {
                let line = move |copy: common::Copy| format!("{folder} {}", copy.n);
                copies.into_iter().map(line)
            })
            .collect();
        all.sort();
        all
    }

    /// For each folder with a number: in the source, copied, there already, failed, found, missing.
    async fn folders(&self) -> Vec<String> {
        let results = self.db.store.results(self.db.me, self.job).await.unwrap().2;
        let mut lines = Vec::new();
        for folder in results.folders {
            let (counts, count) = (folder.counts, |n: Option<i32>| n.unwrap_or(-1));
            let numbers = [
                count(folder.source_count),
                counts.migrated,
                counts.skipped,
                counts.failed,
                count(folder.dest_found),
                count(folder.dest_missing),
            ];
            assert_eq!(counts.total, numbers[1] + numbers[2] + numbers[3]);
            if numbers != [0; 6] {
                lines.push(format!("{} {numbers:?}", folder.source));
            }
        }
        lines
    }

    async fn matched(&self) -> Option<bool> {
        let results = self.db.store.results(self.db.me, self.job).await;
        results.unwrap().2.matched
    }

    /// The lines of the CSV: number, from, to, status. A message that is gone is left out.
    async fn csv(&self) -> Vec<String> {
        let rows = (self.db.store).audit(
            self.db.me,
            self.job,
            AuditFilter::default(),
            Page::default(),
        );
        let mut rows = rows.await.unwrap();
        rows.retain(|row| {
            let code = row.error_code.as_ref().map(ErrorCode::as_str);
            code != Some("engine:source-gone")
        });
        let line = |row: &emaigrator_engine::AuditRow| {
            let id = row.message_id.as_deref().unwrap_or("?").split('@').next();
            format!("{} {}>{} {}", id.unwrap(), row.source, row.dest, row.status)
        };
        let mut lines: Vec<_> = rows.iter().map(line).collect();
        lines.sort();
        lines
    }

    async fn code(&self) -> Option<String> {
        let mailboxes = self.db.store.mailboxes(self.db.me, self.job).await.unwrap();
        let code = mailboxes[0].error_code.as_ref();
        code.map(|code| code.as_str().to_owned())
    }

    async fn sql(&self, sql: &str) {
        let query = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned())).bind(self.job);
        query.execute(&self.db.pool).await.unwrap();
    }

    /// How often the source was asked for the messages of the folder.
    fn lists_of(&self, folder: &str) -> usize {
        let name = format!("list_messages {folder}");
        let journal = self.fake.journal().into_iter();
        journal.filter(|call| *call == name).count()
    }
}

#[tokio::test]
async fn a_message_that_moved_has_one_copy_and_counts_where_it_is() {
    let world = copied(&[("A", 1), ("A", 2), ("B", 3)]).await;
    world.move_it("A", 1, "B");
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["A 1", "A 2", "B 3"]);
    assert_eq!(
        world.folders().await,
        ["A [1, 0, 1, 0, 1, 0]", "B [2, 0, 2, 0, 2, 0]"]
    );
    // Where the copy lies.
    let csv = ["m1 A>A Migrated", "m2 A>A Migrated", "m3 B>B Migrated"];
    assert_eq!(world.csv().await, csv);
    assert_eq!(
        (world.matched().await, world.code().await),
        (Some(true), None)
    );

    // And back again.
    world.move_it("B", 1, "A");
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["A 1", "A 2", "B 3"]);
    assert_eq!(
        world.folders().await,
        ["A [2, 0, 2, 0, 2, 0]", "B [1, 0, 1, 0, 1, 0]"]
    );
    assert_eq!(world.csv().await, csv);
}

/// An id of IMAP says nothing in another folder.
#[tokio::test]
async fn without_ids_that_stay_a_moved_message_is_copied_again() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["A"], vec![msg(1)]);
    // The same reference, and another message.
    fake.put(
        OLD,
        &["B"],
        vec![Msg {
            message_id: Some("other@example.com".into()),
            ..msg(1)
        }],
    );
    let job = approved(&db, &[PAIR]).await;
    let world = World { db, fake, job };
    assert_eq!(world.end().await, COMPLETED);
    assert_eq!(world.there(), ["A 1", "B 1"]);
    world.move_it("A", 1, "C");
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["A 1", "B 1", "C 1"]);
}

#[tokio::test]
async fn a_renamed_folder_is_moved_mail() {
    let world = copied(&[("A", 1), ("A", 2)]).await;
    world.fake.rename_folder(OLD, "A", "Z");
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["A 1", "A 2"]);
    assert_eq!(world.folders().await, ["Z [2, 0, 2, 0, 2, 0]"]);
    assert_eq!(
        (world.matched().await, world.code().await),
        (Some(true), None)
    );
}

/// Nobody wrote it yet, so it is a message of its new folder in every respect.
#[tokio::test]
async fn a_message_that_was_never_written_goes_to_its_new_folder() {
    let world = world(&[("A", 1), ("A", 2)]).await;
    world.fake.fail("open A 1", usize::MAX, refused());
    assert_eq!(world.end().await, PARTIAL);
    world.move_it("A", 1, "B");
    assert_eq!(world.copy_again().await, COMPLETED);
    assert_eq!(world.there(), ["A 2", "B 1"]);
    assert_eq!(
        world.folders().await,
        ["A [1, 0, 1, 0, 1, 0]", "B [1, 1, 0, 0, 1, 0]"]
    );
    assert_eq!(world.csv().await, ["m1 B>B Migrated", "m2 A>A Migrated"]);
}

#[tokio::test]
async fn a_message_whose_write_failed_goes_to_its_new_folder() {
    let world = world(&[("A", 1), ("A", 2)]).await;
    world.fake.fail("write 1", usize::MAX, refused());
    assert_eq!(world.end().await, PARTIAL);
    world.move_it("A", 1, "B");
    // It fails there too, and is counted there.
    assert_eq!(world.copy_again().await, PARTIAL);
    assert_eq!(
        world.folders().await,
        ["A [1, 0, 1, 0, 1, 0]", "B [1, 0, 0, 1, 0, 0]"]
    );
    assert_eq!(world.csv().await, ["m1 B>B Failed", "m2 A>A Migrated"]);
    world.fake.heal();
    assert_eq!(world.copy_again().await, COMPLETED);
    assert_eq!(world.there(), ["A 2", "B 1"]);
    assert_eq!(world.csv().await, ["m1 B>B Migrated", "m2 A>A Migrated"]);
}

/// The answer of the write was lost, so the ledger does not know that the copy is there.
#[tokio::test]
async fn a_copy_that_nobody_noted_is_found_after_the_move() {
    for repairs in [false, true] {
        let world = world(&[("A", 1), ("A", 2)]).await;
        world.fake.fail("answer to write 1", usize::MAX, fatal());
        assert_eq!(world.end().await, FAILED);
        world.fake.heal();
        world.move_it("A", 1, "B");
        let status = if repairs {
            world.again().await
        } else {
            world.copy_again().await
        };
        assert_eq!(status, COMPLETED);
        assert_eq!(world.there(), ["A 1", "A 2"], "{repairs}");
        assert_eq!(world.csv().await, ["m1 A>A Migrated", "m2 A>A Migrated"]);
        assert_eq!(world.matched().await, Some(true));
    }
}

/// The listing has set the mark, then the run stops.
#[tokio::test]
async fn a_stop_between_the_mark_and_the_copy_makes_no_second_copy() {
    let world = world(&[("A", 1), ("A", 2)]).await;
    world.fake.fail("write 1", usize::MAX, refused());
    assert_eq!(world.end().await, PARTIAL);
    world.move_it("A", 1, "B");
    world.fake.fail("open B 1", usize::MAX, fatal());
    assert_eq!(world.copy_again().await, FAILED);
    world.fake.heal();
    // Moved on in between.
    world.move_it("B", 1, "C");
    world.fake.fail("answer to write 1", usize::MAX, fatal());
    assert_eq!(world.copy_again().await, FAILED);
    world.fake.heal();
    world.move_it("C", 1, "A");
    assert_eq!(world.copy_again().await, COMPLETED);
    assert_eq!(world.there(), ["A 2", "C 1"]);
    assert_eq!(world.csv().await, ["m1 C>C Migrated", "m2 A>A Migrated"]);
    // This run has made sure of it.
    assert_eq!(world.folders().await, ["A [2, 1, 1, 0, 2, 0]"]);
}

/// Listed in one folder, moved, and listed in the next one, all in one run.
#[tokio::test]
async fn an_id_that_two_listings_show_is_one_message() {
    for was_written in [false, true] {
        let world = world(&[("A", 1), ("A", 2), ("B", 3)]).await;
        if was_written {
            world.fake.fail("write 1", usize::MAX, refused());
            assert_eq!(world.end().await, PARTIAL);
            world.fake.heal();
            world.db.store.rerun(world.db.me, world.job).await.unwrap();
        }
        let block = world.fake.block("list_messages B");
        let stop = CancellationToken::new();
        let run = tokio::spawn(engine(&world.db, &world.fake).run(stop.clone()));
        block.reached().await;
        world.move_it("A", 1, "B");
        drop(block);
        assert_eq!(finished(&world.db, world.job).await, COMPLETED);
        stop.cancel();
        run.await.unwrap().unwrap();
        assert_eq!(world.there(), ["A 2", "B 1", "B 3"], "{was_written}");
        let folders = world.folders().await;
        assert!(folders[0].starts_with("A [1, "), "{folders:?}");
        assert!(folders[1].starts_with("B [2, "), "{folders:?}");
        assert_eq!(
            (world.matched().await, world.code().await),
            (Some(true), None)
        );
    }
}

/// At Microsoft 365 a draft keeps its id when it is sent.
#[tokio::test]
async fn a_draft_that_was_sent_is_another_message() {
    let world = copied(&[("Drafts", 1), ("Sent", 2)]).await;
    world.move_it("Drafts", 1, "Sent");
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["Drafts 1", "Sent 1", "Sent 2"]);
    // The sent one moves as any other message.
    world.move_it("Sent", 1, "B");
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["Drafts 1", "Sent 1", "Sent 2"]);
    let csv = [
        "m1 Drafts>Drafts Migrated",
        "m1 Sent>Sent Migrated",
        "m2 Sent>Sent Migrated",
    ];
    assert_eq!(world.csv().await, csv);
}

/// Nobody wrote the draft yet, so only the sent mail is left.
#[tokio::test]
async fn a_draft_that_is_sent_before_its_copy_is_one_message() {
    let world = world(&[("Drafts", 1), ("Sent", 2)]).await;
    world.fake.fail("open Drafts 1", usize::MAX, refused());
    assert_eq!(world.end().await, PARTIAL);
    world.move_it("Drafts", 1, "Sent");
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["Sent 1", "Sent 2"]);
    assert_eq!(world.folders().await, ["Sent [2, 1, 1, 0, 2, 0]"]);
}

/// The row of a message that moved is not free for an equal one that comes to its first folder.
#[tokio::test]
async fn an_equal_message_does_not_take_the_row_of_a_moved_one() {
    // B is listed before A.
    let world = copied(&[("B", 9), ("A", 1)]).await;
    world.move_it("A", 1, "B");
    let twin = Msg { n: 2, ..msg(1) };
    world.fake.put(OLD, &["A"], vec![twin]);
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["A 1", "A 2", "B 9"]);
    assert_eq!(
        world.folders().await,
        ["A [1, 1, 0, 0, 1, 0]", "B [2, 0, 2, 0, 2, 0]"]
    );
    assert_eq!(world.matched().await, Some(true));
}

#[tokio::test]
async fn a_lost_copy_of_a_moved_message_goes_where_the_message_is() {
    let world = copied(&[("A", 1), ("A", 2), ("B", 3)]).await;
    world.fake.rename_folder(OLD, "A", "Z");
    world.fake.remove(NEW, &["A"], 1);
    // The plain copy only tells.
    assert_eq!(world.copy_again().await, PARTIAL);
    assert_eq!(
        world.folders().await,
        ["B [1, 0, 1, 0, 1, 0]", "Z [2, 0, 2, 0, 1, 1]"]
    );
    assert_eq!(
        world.code().await.as_deref(),
        Some("engine:missing-at-destination")
    );
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["A 2", "B 3", "Z 1"]);
    let csv = ["m1 Z>Z Migrated", "m2 A>A Migrated", "m3 B>B Migrated"];
    assert_eq!(world.csv().await, csv);
    // It stays so, also when the message moves on.
    world.move_it("Z", 1, "B");
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["A 2", "B 3", "Z 1"]);
    assert_eq!(world.csv().await, csv);
}

/// A message moves after the copy and before the check: nothing is new, and nothing is missing.
#[tokio::test]
async fn a_move_before_the_check_is_no_change() {
    for (from, to) in [("A", "B"), ("B", "A"), ("A", "New")] {
        let world = world(&[("A", 1), ("B", 2)]).await;
        let n = if from == "A" { 1 } else { 2 };
        world
            .fake
            .after_writes(2, move |fake| fake.move_to(OLD, &[from], n, &[to]));
        assert_eq!(world.end().await, COMPLETED, "{from} {to}");
        assert_eq!(
            (world.matched().await, world.code().await),
            (Some(true), None)
        );

        // Its copy is lost in the same moment: it is missing, whichever folder comes first.
        let world = self::world(&[("A", 1), ("B", 2)]).await;
        world.fake.after_writes(2, move |fake| {
            fake.move_to(OLD, &[from], n, &[to]);
            fake.remove(NEW, &[from], n);
        });
        assert_eq!(world.end().await, PARTIAL, "{from} {to}");
        assert_eq!(
            world.code().await.as_deref(),
            Some("engine:missing-at-destination")
        );
    }
}

/// The check stops after the folder with the message, and goes on with the one of its row.
#[tokio::test]
async fn a_check_that_goes_on_knows_what_moved() {
    let world = world(&[("A", 1), ("B", 2)]).await;
    world.fake.after_writes(2, |fake| {
        fake.move_to(OLD, &["B"], 2, &["A"]);
        fake.remove(NEW, &["B"], 2);
        let away = error(ErrorClass::Unavailable, "graph:connect-failed");
        fake.fail("list_messages B", 5, away);
    });
    assert_eq!(world.end().await, PARTIAL);
    assert!(world.fake.sign_ins().len() > 1, "it never stopped");
    assert_eq!(
        world.code().await.as_deref(),
        Some("engine:missing-at-destination")
    );
}

/// Mail that came after the listing is new, and a draft that was sent then too.
#[tokio::test]
async fn new_mail_before_the_check_is_told() {
    let world = world(&[("A", 1), ("Drafts", 2), ("Sent", 3)]).await;
    world
        .fake
        .after_writes(3, |fake| fake.put(OLD, &["A"], vec![msg(4)]));
    assert_eq!(world.end().await, COMPLETED);
    assert_eq!(world.code().await.as_deref(), Some("engine:source-changed"));
    let world = self::world(&[("A", 1), ("Drafts", 2), ("Sent", 3)]).await;
    world
        .fake
        .after_writes(3, |fake| fake.move_to(OLD, &["Drafts"], 2, &["Sent"]));
    assert_eq!(world.end().await, COMPLETED);
    assert_eq!(world.code().await.as_deref(), Some("engine:source-changed"));
}

/// Nobody can see the message in there. Its copy stays, and the folder has its error.
#[tokio::test]
async fn a_message_in_a_refused_folder_keeps_its_copy() {
    let world = copied(&[("A", 1), ("A", 2), ("B", 3)]).await;
    world.move_it("A", 1, "B");
    world.fake.fail("list_messages B", usize::MAX, refused());
    assert_eq!(world.again().await, PARTIAL);
    assert_eq!(world.there(), ["A 1", "A 2", "B 3"]);
    assert_eq!(
        (world.matched().await, world.code().await.is_some()),
        (None, true)
    );
    world.fake.heal();
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["A 1", "A 2", "B 3"]);
    assert_eq!(
        world.folders().await,
        ["A [1, 0, 1, 0, 1, 0]", "B [2, 0, 2, 0, 2, 0]"]
    );
}

#[tokio::test]
async fn a_moved_message_that_cannot_be_read_is_one_message() {
    let unreadable = "list_messages B 1";
    // It is copied, so nothing is left to do.
    let world = copied(&[("A", 1), ("B", 3)]).await;
    world.move_it("A", 1, "B");
    world.fake.fail(unreadable, usize::MAX, refused());
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.folders().await, ["B [2, 0, 2, 0, 2, 0]"]);

    // Not copied, and not readable in either folder: one failure, then one copy.
    let world = self::world(&[("A", 1), ("B", 3)]).await;
    world.fake.fail("list_messages A 1", usize::MAX, refused());
    assert_eq!(world.end().await, PARTIAL);
    world.move_it("A", 1, "B");
    world.fake.fail(unreadable, usize::MAX, refused());
    assert_eq!(world.again().await, PARTIAL);
    assert_eq!(world.folders().await, ["B [2, 0, 1, 1, 1, 0]"]);
    world.fake.heal();
    world.move_it("B", 1, "C");
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["B 3", "C 1"]);
    assert_eq!(
        world.folders().await,
        ["B [1, 0, 1, 0, 1, 0]", "C [1, 1, 0, 0, 1, 0]"]
    );
}

/// They have one Message-ID, and each has its own time and its own file.
fn twin(n: u32) -> Msg {
    let own = msg(1).with(&format!("{n}.pdf"), PDF, format!("file {n}").as_bytes());
    Msg {
        n,
        received: msg(n).received,
        ..own
    }
}

/// Two messages with one Message-ID and other files. One of them moves, and the copy of the other one lost its file.
/// Both count for B now, so nobody can say from the Message-ID alone whose copy it is.
#[tokio::test]
async fn a_moved_message_counts_among_those_of_its_new_folder() {
    let (db, fake) = (db().await, Fake::new());
    fake.keep_ids();
    fake.put(OLD, &["A"], vec![twin(1)]);
    fake.put(OLD, &["B"], vec![twin(2), msg(3)]);
    let job = common::ready(&db, &[PAIR]).await;
    let world = World { db, fake, job };
    // Another tool has made the copies.
    world.fake.put(NEW, &["A"], vec![twin(1)]);
    world.fake.put(NEW, &["B"], vec![twin(2), msg(3)]);
    world.db.store.reconcile(world.db.me, job).await.unwrap();
    assert_eq!(world.end().await, COMPLETED);
    world.move_it("A", 1, "B");
    world.fake.drop_files(NEW, &["B"], 2);
    assert_eq!(world.again().await, PARTIAL);
    assert_eq!(world.fake.added(), []);
    assert_eq!(world.folders().await, ["B [3, 0, 2, 1, 2, 0]"]);
    assert_eq!(world.there(), ["A 1", "B 2", "B 3"]);
}

/// Another tool copied only one of two messages with one Message-ID and one time, and not whole. The other one leaves the
/// folder before anybody wrote it. The copy can still be its copy, so the message that stays does not get it.
#[tokio::test]
async fn a_message_that_leaves_before_its_copy_is_still_known_in_its_first_folder() {
    let (db, fake) = (db().await, Fake::new());
    fake.keep_ids();
    let second = Msg {
        received: msg(1).received,
        ..twin(2)
    };
    fake.put(OLD, &["A"], vec![twin(1), second]);
    let job = common::ready(&db, &[PAIR]).await;
    let world = World { db, fake, job };
    world.fake.put(NEW, &["A"], vec![twin(1)]);
    world.fake.drop_files(NEW, &["A"], 1);
    assert_eq!(world.again().await, PARTIAL);
    assert_eq!(world.folders().await, ["A [2, 0, 0, 2, 0, 0]"]);
    world.move_it("A", 1, "C");
    assert_eq!(world.again().await, PARTIAL);
    assert_eq!(world.fake.added(), []);
    assert_eq!(world.there(), ["A 1", "C 1"]);
    assert_eq!(
        world.folders().await,
        ["A [1, 0, 0, 1, 0, 0]", "C [1, 1, 0, 0, 1, 0]"]
    );
}

/// Its copy is lost and cannot be written again. It counts as failed in its new folder, whatever its first folder shows, until
/// its new folder shows it no more.
#[tokio::test]
async fn a_moved_message_that_failed_belongs_to_its_new_folder_alone() {
    let world = copied(&[("A", 1), ("A", 2), ("B", 3)]).await;
    world.move_it("A", 1, "B");
    world.fake.remove(NEW, &["A"], 1);
    world.fake.fail("open B 1", usize::MAX, refused());
    assert_eq!(world.again().await, PARTIAL);
    // Nobody can read the new folder.
    world.fake.fail("list_messages B", usize::MAX, refused());
    assert_eq!(world.again().await, PARTIAL);
    let refused_folder = "B [-1, 0, 1, 1, -1, -1]";
    assert_eq!(
        world.folders().await,
        ["A [1, 0, 1, 0, 1, 0]", refused_folder]
    );
    // It is deleted there, and nobody can read the first folder.
    world.fake.heal();
    world.fake.remove(OLD, &["B"], 1);
    world.fake.fail("list_messages A", usize::MAX, refused());
    assert_eq!(world.again().await, PARTIAL);
    assert_eq!(
        world.folders().await,
        ["A [-1, 0, 1, 0, -1, -1]", "B [1, 0, 1, 0, 1, 0]"]
    );
}

/// The run ended before the new copy was written, and then the new folder refuses its listing: its open mail fails with it.
#[tokio::test]
async fn a_refused_folder_fails_the_open_mail_that_moved_there() {
    let world = copied(&[("A", 1), ("B", 2)]).await;
    world.move_it("A", 1, "B");
    world.fake.remove(NEW, &["A"], 1);
    world.fake.fail("open B 1", usize::MAX, fatal());
    assert_eq!(world.again().await, FAILED);
    world.fake.heal();
    world.fake.fail("list_messages B", usize::MAX, refused());
    assert_eq!(world.again().await, PARTIAL);
    assert_eq!(world.there(), ["B 2"]);
    assert_eq!(world.folders().await, ["B [-1, 0, 1, 1, -1, -1]"]);
    world.fake.heal();
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["B 1", "B 2"]);
}

/// Its copy is lost and must be written again, and the folder in which it is now shows it and does not give it.
#[tokio::test]
async fn a_moved_message_that_the_source_does_not_give_fails_where_it_is() {
    let world = copied(&[("A", 1), ("B", 2)]).await;
    world.move_it("A", 1, "B");
    world.fake.remove(NEW, &["A"], 1);
    let gone = error(ErrorClass::Gone, "graph:404:ErrorItemNotFound");
    world.fake.fail("open B 1", usize::MAX, gone);
    assert_eq!(world.again().await, PARTIAL);
    assert_eq!(world.folders().await, ["B [2, 0, 1, 1, 1, 0]"]);
    assert_eq!(world.csv().await, ["m1 B>B Failed", "m2 B>B Migrated"]);
    world.fake.heal();
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["B 1", "B 2"]);
}

/// The copy of another tool is lost after the move, and the run ends before a new one is there. Then the row was never
/// written and has no copy, and the message goes back.
#[tokio::test]
async fn a_mark_goes_when_the_message_comes_back_without_a_copy() {
    for back in ["A", "B", "C"] {
        let (db, fake) = (db().await, Fake::new());
        fake.keep_ids();
        fake.put(OLD, &["A"], vec![msg(1)]);
        let job = common::ready(&db, &[PAIR]).await;
        let world = World { db, fake, job };
        world.fake.put(NEW, &["A"], vec![msg(1)]);
        assert_eq!(world.again().await, COMPLETED);
        world.move_it("A", 1, "B");
        assert_eq!(world.again().await, COMPLETED);
        world.fake.remove(NEW, &["A"], 1);
        world.fake.fail("open B 1", usize::MAX, fatal());
        assert_eq!(world.again().await, FAILED);
        world.fake.heal();
        world.move_it("B", 1, back);
        assert_eq!(world.again().await, COMPLETED);
        assert_eq!(world.there(), [format!("{back} 1")]);
        let folders = world.folders().await;
        assert_eq!(folders, [format!("{back} [1, 1, 0, 0, 1, 0]")]);
        let csv = [format!("m1 {back}>{back} Migrated")];
        assert_eq!(world.csv().await, csv);
    }
}

/// The copy of a sent draft, or of a message that somebody deleted in both mailboxes: `open` still finds the message by its
/// id. A plain copy leaves it alone too.
#[tokio::test]
async fn a_message_that_left_its_folder_is_not_copied_into_it_again() {
    let world = copied(&[("Drafts", 1), ("Sent", 2)]).await;
    world.move_it("Drafts", 1, "Sent");
    assert_eq!(world.again().await, COMPLETED);
    world.fake.remove(NEW, &["Drafts"], 1);
    for _ in 0..2 {
        assert_eq!(world.again().await, COMPLETED);
        assert_eq!(world.there(), ["Sent 1", "Sent 2"]);
        assert_eq!(world.folders().await, ["Sent [2, 0, 2, 0, 2, 0]"]);
        assert_eq!(world.matched().await, Some(true));
    }

    let mail = [
        ("Inbox", 1),
        ("Inbox", 2),
        ("Inbox", 3),
        ("Inbox", 4),
        ("Trash", 5),
    ];
    let world = self::world(&mail).await;
    world
        .sql("update jobs set exclude_folders = '[[\"Trash\"]]' where id = $1")
        .await;
    assert_eq!(world.end().await, COMPLETED);
    for n in 1..4 {
        world.move_it("Inbox", n, "Trash");
        world.fake.remove(NEW, &["Inbox"], n);
    }
    assert_eq!(world.copy_again().await, COMPLETED);
    assert_eq!(world.there(), ["Inbox 4"]);
    let before = world.lists_of("Inbox");
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["Inbox 4"]);
    assert_eq!(world.folders().await, ["Inbox [1, 0, 1, 0, 1, 0]"]);
    // The listing, one look for all three, and the check.
    assert_eq!(world.lists_of("Inbox") - before, 3);
    // Back again, it is a message like any other.
    world.move_it("Trash", 1, "Inbox");
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["Inbox 1", "Inbox 4"]);
}

/// The folder was listed, and then it refuses the look that says whether the message is still there. Nobody copies it
/// unseen, and the folder has its error.
#[tokio::test]
async fn a_folder_that_refuses_the_second_look_gets_no_copy() {
    let world = copied(&[("A", 1), ("A", 2), ("B", 3)]).await;
    world.fake.remove(NEW, &["A"], 1);
    let first = world.fake.block("list_messages A");
    let refuse = async {
        first.reached().await;
        let second = world.fake.block("list_messages A");
        drop(first);
        second.reached().await;
        world.fake.fail("list_messages A", usize::MAX, refused());
        drop(second);
    };
    let (end, ()) = tokio::join!(world.again(), refuse);
    assert_eq!(
        (end, world.there()),
        (PARTIAL, vec!["A 2".into(), "B 3".into()])
    );
    let failed = "select error_code from folders where error_code is not null";
    let failed: Vec<String> = sqlx::query_scalar(failed)
        .fetch_all(&world.db.pool)
        .await
        .unwrap();
    assert_eq!(failed, ["graph:400:ErrorInvalidRequest"]);
    world.fake.heal();
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["A 1", "A 2", "B 3"]);
}

/// "Delete my data", and the end of the time for which the ledger is kept. The folders go in any order.
#[tokio::test]
async fn the_data_of_a_job_with_moved_mail_can_be_deleted() {
    let old = "update jobs set finished_at = now() - interval '400 days' where id = $1";
    let left = "select (select count(*) from ledger) + (select count(*) from folders) + (select count(*) from credentials)";
    for (from, n, to) in [("A", 1, "B"), ("B", 2, "A")] {
        for by_the_user in [true, false] {
            let world = copied(&[("A", 1), ("B", 2), ("A", 3), ("B", 4)]).await;
            world.move_it(from, n, to);
            world.move_it(from, n + 2, to);
            // The copy of one of them is written in the new folder, and then the message goes back.
            world.fake.remove(NEW, &[from], n);
            assert_eq!(world.again().await, COMPLETED);
            world.move_it(to, n, from);
            assert_eq!(world.again().await, COMPLETED);
            let marks = "select count(moved_to) || ' ' || count(copied_to) from ledger";
            let marks: String = sqlx::query_scalar(marks)
                .fetch_one(&world.db.pool)
                .await
                .unwrap();
            assert_eq!(marks, "1 1");
            if by_the_user {
                let (store, me) = (&world.db.store, world.db.me);
                store.delete_data(me, world.job).await.unwrap();
            } else {
                world.sql(old).await;
                let settings = RetentionSettings::default();
                sweep(&world.db.store, settings).await.unwrap();
            }
            let left = sqlx::query_scalar::<_, i64>(left);
            assert_eq!(left.fetch_one(&world.db.pool).await.unwrap(), 0);
        }
    }
}

/// The draft was sent, and somebody deleted its copy. The check stops after the folder that shows it now, and goes on
/// with the drafts.
#[tokio::test]
async fn a_check_that_goes_on_does_not_miss_the_copy_of_a_sent_draft() {
    let world = copied(&[("Sent", 2), ("Drafts", 1)]).await;
    world.move_it("Drafts", 1, "Sent");
    assert_eq!(world.again().await, COMPLETED);
    world.fake.remove(NEW, &["Drafts"], 1);
    for stops in [false, true] {
        let drafts = world.fake.block("list_messages Drafts");
        let sent_in = world.fake.sign_ins().len();
        let person = async {
            drafts.reached().await;
            let sent = world.fake.block("list_messages Sent");
            drop(drafts);
            sent.reached().await;
            if stops {
                let away = error(ErrorClass::Unavailable, "graph:connect-failed");
                world.fake.fail("list_messages Drafts", 5, away);
            }
            drop(sent);
        };
        let (end, ()) = tokio::join!(world.copy_again(), person);
        // Both ends of the claim, and the second look of the check at the destination.
        let went_on = world.fake.sign_ins().len() - sent_in > 3;
        assert_eq!((end, went_on), (COMPLETED, stops));
        assert_eq!(
            world.folders().await,
            ["Drafts [0, 0, 1, 0, 0, 0]", "Sent [2, 0, 2, 0, 2, 0]"]
        );
    }
}

/// Another tool copied both, and the repair fills in nothing. One copy is lost later, so the folder is read once more, and
/// the message of the other copy moves away at that moment. It keeps its row, or the next run would copy it again.
#[tokio::test]
async fn the_copy_of_another_tool_is_known_after_its_message_moved() {
    let (db, fake) = (db().await, Fake::new());
    fake.keep_ids();
    let own = |n| msg(n).with("a.pdf", PDF, b"abc");
    fake.put(OLD, &["Inbox"], vec![own(1), own(2)]);
    fake.put(OLD, &["B"], vec![own(3)]);
    fake.put(NEW, &["Inbox"], vec![own(1), own(2)]);
    let job = approved(&db, &[PAIR]).await;
    let world = World { db, fake, job };
    world.sql("update jobs set mode = 'reconcile'").await;
    assert_eq!(world.end().await, COMPLETED);
    world.fake.remove(NEW, &["Inbox"], 2);
    let listing = world.fake.block("list_messages Inbox");
    let person = async {
        listing.reached().await;
        let repair = world.fake.block("list_messages Inbox");
        drop(listing);
        repair.reached().await;
        world.move_it("Inbox", 1, "B");
    };
    let (end, ()) = tokio::join!(world.again(), person);
    assert_eq!(end, COMPLETED);
    assert_eq!(world.again().await, COMPLETED);
    assert_eq!(world.there(), ["B 3", "Inbox 1", "Inbox 2"]);
}

/// The person drags a copied message into another folder, and its copy is lost. It is no draft, wherever it lies: when it
/// moves on before the check, it is missing.
#[tokio::test]
async fn mail_that_lay_in_the_drafts_for_a_while_is_missed_like_any_other() {
    for place in ["Drafts", "C"] {
        let world = copied(&[
            ("Inbox", 1),
            ("Inbox", 2),
            ("B", 3),
            ("C", 4),
            ("Drafts", 5),
        ])
        .await;
        world.move_it("Inbox", 1, place);
        world.fake.remove(NEW, &["Inbox"], 1);
        let listing = world.fake.block("list_messages Inbox");
        let person = async {
            listing.reached().await;
            let check = world.fake.block("list_messages Inbox");
            drop(listing);
            check.reached().await;
            world.move_it(place, 1, "B");
        };
        let (end, ()) = tokio::join!(world.copy_again(), person);
        let missing = Some("engine:missing-at-destination");
        assert_eq!(
            (end, world.code().await.as_deref()),
            (PARTIAL, missing),
            "{place}"
        );
        assert_eq!(world.matched().await, Some(false), "{place}");
        // Only a repair writes a copy again.
        let end = world.copy_again().await;
        assert_eq!(
            (end, world.code().await.as_deref()),
            (PARTIAL, missing),
            "{place}"
        );
        assert_eq!(world.again().await, COMPLETED);
        assert_eq!(world.there(), ["B 1", "B 3", "C 4", "Drafts 5", "Inbox 2"]);
    }
}

/// Its row has the key of its number. It keeps it, although the other row of its folder is free for a while.
#[tokio::test]
async fn a_message_that_comes_back_keeps_its_row() {
    for repairs in [true, false] {
        let world = copied(&[("A", 1), ("B", 3)]).await;
        world.move_it("A", 1, "B");
        assert_eq!(world.copy_again().await, COMPLETED);
        world.move_it("B", 1, "A");
        let twin = Msg { n: 2, ..msg(1) };
        world.fake.put(OLD, &["A"], vec![twin]);
        let end = if repairs {
            world.again().await
        } else {
            world.copy_again().await
        };
        assert_eq!(end, COMPLETED);
        assert_eq!(world.there(), ["A 1", "A 2", "B 3"]);
    }
}

/// The copy is lost twice, and each time the message lies in the other folder. The third time it is there and stays.
#[tokio::test]
async fn the_csv_names_the_folder_of_the_last_write() {
    let world = copied(&[("Quux", 1)]).await;
    for (from, to, is_lost) in [
        ("Quux", "Zork", true),
        ("Zork", "Quux", true),
        ("Quux", "Zork", false),
    ] {
        world.move_it(from, 1, to);
        if is_lost {
            world.fake.remove(NEW, &[from], 1);
        }
        assert_eq!(world.again().await, COMPLETED);
        let (at, not) = if is_lost { (to, from) } else { (from, to) };
        assert_eq!(world.there(), [format!("{at} 1")]);
        assert_eq!(world.csv().await, [format!("m1 {at}>{at} Migrated")]);
        for (text, count) in [(at, 1), (not, 0)] {
            let filter = AuditFilter {
                search: Some(text.to_owned()),
                ..AuditFilter::default()
            };
            let (store, me) = (&world.db.store, world.db.me);
            let rows = store.audit(me, world.job, filter, Page::default()).await;
            assert_eq!(rows.unwrap().len(), count, "{text}, moved to {to}");
        }
    }
}
