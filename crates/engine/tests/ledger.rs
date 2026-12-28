#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use common::{Db, db};
use emaigrator_core::{
    Attempt, DestId, ErrorCode, Folder, FolderPath, FolderRole, IdentityKey, MigrationKey,
    SourceRef,
};
use emaigrator_engine::{
    Counts,
    ledger::{self, FolderRow, KnownRow, NewRow, Numbers, Outcome},
};
use sqlx::{Connection, Postgres, pool::PoolConnection};
use uuid::Uuid;

/// Message-ID, reference, size.
type Mail<'a> = (&'a str, &'a str, u64);

fn at(text: &str) -> SourceRef {
    SourceRef(text.to_owned())
}

fn path(text: &str) -> FolderPath {
    FolderPath(text.split('/').map(str::to_owned).collect())
}

fn mail((id, reference, size): Mail) -> NewRow {
    NewRow {
        identity: IdentityKey::from_message_id(id).unwrap(),
        at: at(reference),
        message_id: Some(id.to_owned()),
        size: Some(size),
        date: None,
        subject: None,
    }
}

fn unreadable() -> ErrorCode {
    ErrorCode::new("imap:unreadable")
}

fn counts(total: i32, migrated: i32, skipped: i32, failed: i32) -> Counts {
    Counts {
        total,
        migrated,
        skipped,
        failed,
    }
}

/// One mailbox and its folder. Holds one of the two connections of the pool.
struct TestBox {
    c: PoolConnection<Postgres>,
    mailbox: Uuid,
    folder: i64,
}

/// A new job with one mailbox and the folder `Inbox`.
async fn mailbox(db: &Db) -> TestBox {
    let job = db.store.create_job(db.tenant, None).await.unwrap().id;
    let mailbox = Uuid::now_v7();
    sqlx::query(
        "insert into mailboxes (id, job_id, position, source_account, dest_account)
         values ($1, $2, 0, 'a@old.example.com', 'a@new.example.com')",
    )
    .bind(mailbox)
    .bind(job)
    .execute(&db.pool)
    .await
    .unwrap();
    let mut this = TestBox {
        c: db.pool.acquire().await.unwrap(),
        mailbox,
        folder: 0,
    };
    this.folder = this.save("Inbox", "Inbox").await.id;
    this
}

impl TestBox {
    async fn save(&mut self, source: &str, dest: &str) -> FolderRow {
        self.save_as(source, dest, FolderRole::Inbox).await
    }

    async fn save_as(&mut self, source: &str, dest: &str, role: FolderRole) -> FolderRow {
        let folder = Folder {
            path: path(source),
            native: source.to_owned(),
            role,
            selectable: true,
            hidden: false,
            count: None,
        };
        ledger::save_folder(&mut self.c, self.mailbox, &folder, &path(dest))
            .await
            .unwrap()
    }

    /// What the runner does with one listing that gives the entries of `bad` as unreadable. The answer is that of `close_gone`.
    async fn list_rows(
        &mut self,
        run: i32,
        chunk: usize,
        bad: &[&str],
        mut all: Vec<NewRow>,
    ) -> u64 {
        let (c, folder) = (&mut *self.c, self.folder);
        let mut numbers = Numbers::default();
        for reference in bad {
            numbers.unreadable(&at(reference));
            ledger::seed_failed(c, self.mailbox, folder, run, &at(reference), &unreadable())
                .await
                .unwrap();
        }
        while !all.is_empty() {
            let later = all.split_off(chunk.min(all.len()));
            let chunk = std::mem::replace(&mut all, later);
            ledger::seed_chunk(c, self.mailbox, folder, run, &mut numbers, chunk)
                .await
                .unwrap();
        }
        while ledger::seed_rest(c, self.mailbox, folder, run, &mut numbers)
            .await
            .unwrap()
        {}
        ledger::close_gone(c, folder, run).await.unwrap()
    }

    async fn list_with(&mut self, run: i32, chunk: usize, bad: &[&str], all: &[Mail<'_>]) -> u64 {
        let all = all.iter().copied().map(mail).collect();
        self.list_rows(run, chunk, bad, all).await
    }

    async fn list(&mut self, run: i32, chunk: usize, all: &[Mail<'_>]) -> u64 {
        self.list_with(run, chunk, &[], all).await
    }

    /// Ids and references of the first page of open rows.
    async fn open(&mut self) -> Vec<(i64, String)> {
        ledger::open_rows(&mut self.c, self.mailbox, self.folder, 0)
            .await
            .unwrap()
            .into_iter()
            .map(|row| (row.id, row.at.0))
            .collect()
    }

    async fn write(&mut self, row: i64) -> Option<Attempt> {
        ledger::begin_write(&mut self.c, row).await.unwrap()
    }

    async fn finish(&mut self, row: i64, run: i32, outcome: Outcome<'_>) -> bool {
        ledger::finish_row(&mut self.c, row, run, outcome)
            .await
            .unwrap()
    }

    /// Every open row ends Migrated.
    async fn copy(&mut self, run: i32) {
        loop {
            let open = self.open().await;
            if open.is_empty() {
                return;
            }
            for (row, _) in open {
                self.write(row).await.unwrap();
                let id = DestId(format!("dest-{row}"));
                assert!(self.finish(row, run, Outcome::Migrated(&id, None)).await);
            }
        }
    }

    /// Occurrence, reference and status of every row of the folder.
    async fn rows(&mut self) -> Vec<(i32, String, String)> {
        sqlx::query_as(
            "select occurrence, source_ref, status from ledger where folder_id = $1
             order by identity_key, occurrence",
        )
        .bind(self.folder)
        .fetch_all(&mut *self.c)
        .await
        .unwrap()
    }

    /// Status, error code and destination id of one row.
    async fn row(&mut self, id: i64) -> (String, Option<String>, Option<String>) {
        sqlx::query_as("select status, error_code, dest_id from ledger where id = $1")
            .bind(id)
            .fetch_one(&mut *self.c)
            .await
            .unwrap()
    }

    async fn counts(&mut self, run: i32) -> Counts {
        ledger::counts(&mut self.c, self.mailbox, run)
            .await
            .unwrap()
    }

    async fn seed_failed(&mut self, run: i32, reference: &str) {
        let reference = at(reference);
        ledger::seed_failed(
            &mut self.c,
            self.mailbox,
            self.folder,
            run,
            &reference,
            &unreadable(),
        )
        .await
        .unwrap();
    }
}

fn row(occurrence: i32, reference: &str, status: &str) -> (i32, String, String) {
    (occurrence, reference.to_owned(), status.to_owned())
}

#[tokio::test]
async fn g25_same_message_in_two_folders_gets_two_rows() {
    let db = db().await;
    let mut m = mailbox(&db).await;
    let inbox = m.folder;
    let archive = m.save("Archive", "Old/Archive").await.id;
    for run in 1..=2 {
        for (folder, reference) in [(inbox, "1:1"), (archive, "2:1")] {
            m.folder = folder;
            m.list(run, 1000, &[("<m1@example.com>", reference, 10)])
                .await;
        }
        assert_eq!(m.counts(run).await.total, 2);
    }

    let mut keys = Vec::new();
    for folder in ledger::folders(&mut m.c, m.mailbox).await.unwrap() {
        let open = ledger::open_rows(&mut m.c, m.mailbox, folder.id, 0)
            .await
            .unwrap();
        assert_eq!(open.len(), 1);
        keys.push(MigrationKey::new(
            &open[0].identity,
            &folder.source,
            open[0].occurrence,
        ));
    }
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0], keys[1]);
    assert_eq!(
        keys[0],
        MigrationKey::new(
            &IdentityKey::from_message_id("m1@example.com").unwrap(),
            &path("Inbox"),
            1
        )
    );

    // The destination of a folder never moves.
    let again = m.save("Archive", "Elsewhere").await;
    assert_eq!((again.id, again.dest), (archive, path("Old/Archive")));
    assert_eq!(again.role, FolderRole::Inbox);
    assert_eq!(again.enumerated_run, None);
    sqlx::query("update folders set backfilled = 3")
        .execute(&mut *m.c)
        .await
        .unwrap();
    ledger::folder_listed(&mut m.c, archive, 2).await.unwrap();
    ledger::mailbox_listed(&mut m.c, m.mailbox, 2)
        .await
        .unwrap();
    let folders = ledger::folders(&mut m.c, m.mailbox).await.unwrap();
    assert_eq!(
        folders.iter().map(|f| f.enumerated_run).collect::<Vec<_>>(),
        [None, Some(2)]
    );
    let repairs: Vec<i32> = sqlx::query_scalar("select backfilled from folders order by id")
        .fetch_all(&mut *m.c)
        .await
        .unwrap();
    assert_eq!(repairs, [3, 0]);
    let run: Option<i32> = sqlx::query_scalar("select enumerated_run from mailboxes where id = $1")
        .bind(m.mailbox)
        .fetch_one(&mut *m.c)
        .await
        .unwrap();
    assert_eq!(run, Some(2));

    // Every role comes back as it was.
    m = mailbox(&db).await;
    let roles = [
        (FolderRole::Inbox, "inbox"),
        (FolderRole::Sent, "sent"),
        (FolderRole::Drafts, "drafts"),
        (FolderRole::Trash, "trash"),
        (FolderRole::Junk, "junk"),
        (FolderRole::Archive, "archive"),
        (FolderRole::Outbox, "outbox"),
        (FolderRole::All, "all"),
        (FolderRole::Flagged, "flagged"),
        (FolderRole::Important, "important"),
        (FolderRole::None, "none"),
    ];
    for (role, word) in roles {
        let saved = m.save_as("Inbox", "Inbox", role).await;
        assert_eq!((saved.id, saved.role), (m.folder, role));
        let stored: String = sqlx::query_scalar("select role from folders where id = $1")
            .bind(m.folder)
            .fetch_one(&mut *m.c)
            .await
            .unwrap();
        assert_eq!(stored, word);
    }
}

#[tokio::test]
async fn g45_second_run_counts_old_mail_as_skipped() {
    let db = db().await;
    let mut m = mailbox(&db).await;
    let names: Vec<_> = (1..=12)
        .map(|n| (format!("<m{n}@example.com>"), format!("1:{n}")))
        .collect();
    let all: Vec<Mail> = names
        .iter()
        .map(|(id, at)| (id.as_str(), at.as_str(), 10))
        .collect();
    m.list(1, 1000, &all[..10]).await;
    m.copy(1).await;
    assert_eq!(m.counts(1).await, counts(10, 10, 0, 0));

    m.list(2, 1000, &all).await;
    assert_eq!(m.open().await.len(), 2);
    m.copy(2).await;
    assert_eq!(m.counts(2).await, counts(12, 2, 10, 0));
}

#[tokio::test]
async fn core_new_1_very_long_message_id_loses_no_row() {
    let db = db().await;
    let mut m = mailbox(&db).await;
    let long = format!("<{}@example.com>", "x".repeat(6000));
    let all = [
        ("<m1@example.com>", "1:1", 10),
        (long.as_str(), "1:2", 10),
        ("<m3@example.com>", "1:3", 10),
    ];
    m.list(1, 1000, &all).await;
    let open = ledger::open_rows(&mut m.c, m.mailbox, m.folder, 0)
        .await
        .unwrap();
    assert_eq!(open.len(), 3);
    assert!(open[1].identity.as_str().starts_with("midh:"));
    assert_eq!(open[1].message_id, None);
    assert_eq!(open[2].message_id.as_deref(), Some("<m3@example.com>"));

    let nul = NewRow {
        subject: Some("a\0b".to_owned()),
        ..mail(("<m\u{0}4@example.com>", "1:4", 10))
    };
    ledger::seed_chunk(
        &mut m.c,
        m.mailbox,
        m.folder,
        1,
        &mut Numbers::default(),
        vec![nul],
    )
    .await
    .unwrap();
    let open = ledger::open_rows(&mut m.c, m.mailbox, m.folder, 0)
        .await
        .unwrap();
    assert_eq!(open.len(), 4);
    assert_eq!(open[3].message_id.as_deref(), Some("<m4@example.com>"));
    assert_eq!(open[3].subject.as_deref(), Some("ab"));
    assert_eq!(open[3].size, Some(10));
}

#[tokio::test]
async fn core_new_3_done_row_never_changes() {
    let db = db().await;
    let mut m = mailbox(&db).await;
    m.list(1, 1000, &[("<m1@example.com>", "1:1", 10)]).await;
    let row = m.open().await[0].0;
    assert_eq!(m.write(row).await, Some(Attempt::First));
    let dest = DestId("dest-1".to_owned());
    assert!(m.finish(row, 1, Outcome::Migrated(&dest, None)).await);

    let done = ("Migrated".to_owned(), None, Some("dest-1".to_owned()));
    let bad = ErrorCode::new("graph:400:bad");
    assert!(!m.finish(row, 1, Outcome::Failed(&bad)).await);
    assert_eq!(m.row(row).await, done);
    assert_eq!(m.write(row).await, None);
    assert_eq!(m.row(row).await, done);

    // Only the repair opens it again. An open row keeps its draft.
    ledger::reopen_row(&mut m.c, row, 2).await.unwrap();
    assert_eq!(m.row(row).await, ("Pending".to_owned(), None, None));
    assert_eq!(m.write(row).await, Some(Attempt::Repeat { draft: None }));
    let draft = DestId("draft-1".to_owned());
    ledger::note_draft(&mut m.c, row, &draft, None)
        .await
        .unwrap();
    ledger::reopen_row(&mut m.c, row, 2).await.unwrap();
    assert_eq!(
        m.write(row).await,
        Some(Attempt::Repeat { draft: Some(draft) })
    );
}

/// A note is no failure: it changes no count and opens no row.
#[tokio::test]
async fn mail_new_16_a_note_stays_with_a_message_that_arrived() {
    let db = db().await;
    let mut m = mailbox(&db).await;
    let ids: Vec<_> = (1..=5).map(|n| format!("<m{n}@example.com>")).collect();
    let refs: Vec<_> = (1..=5).map(|n| format!("1:{n}")).collect();
    let all: Vec<Mail> = ids
        .iter()
        .zip(&refs)
        .map(|(id, at)| (&**id, &**at, 10))
        .collect();
    m.list(1, 1000, &all).await;
    let rows: Vec<i64> = m.open().await.into_iter().map(|(id, _)| id).collect();
    let (draft, dest) = (DestId("draft".to_owned()), DestId("dest".to_owned()));
    let (date, label) = (
        ErrorCode::new("gmail:date-from-header"),
        ErrorCode::new("gmail:label-replaced"),
    );
    let done = |code: Option<&ErrorCode>| {
        let code = code.map(|code| code.as_str().to_owned());
        ("Migrated".to_owned(), code, Some("dest".to_owned()))
    };
    for &row in &rows {
        assert_eq!(m.write(row).await, Some(Attempt::First));
        ledger::note_draft(&mut m.c, row, &draft, Some(&date))
            .await
            .unwrap();
        // The next try knows the draft and leaves the note.
        let draft = Some(draft.clone());
        assert_eq!(m.write(row).await, Some(Attempt::Repeat { draft }));
        assert_eq!(m.row(row).await.1.as_deref(), Some(date.as_str()));
    }

    // The note of the draft, a later one, a draft without one, a refusal, and a copy that the next run finds.
    assert!(m.finish(rows[0], 1, Outcome::Migrated(&dest, None)).await);
    assert!(
        m.finish(rows[1], 1, Outcome::Migrated(&dest, Some(&label)))
            .await
    );
    ledger::note_draft(&mut m.c, rows[2], &draft, None)
        .await
        .unwrap();
    assert!(m.finish(rows[2], 1, Outcome::Migrated(&dest, None)).await);
    let refused = ErrorCode::new("gmail:400:invalidArgument");
    assert!(m.finish(rows[3], 1, Outcome::Failed(&refused)).await);
    assert_eq!(m.row(rows[3]).await.1.as_deref(), Some(refused.as_str()));
    assert_eq!(m.counts(1).await, counts(5, 3, 0, 1));

    m.list(2, 1000, &all).await;
    let open: Vec<i64> = m.open().await.into_iter().map(|(id, _)| id).collect();
    assert_eq!(open, rows[3..]);
    let found = [(rows[3], dest.clone()), (rows[4], dest.clone())];
    ledger::adopt(&mut m.c, m.folder, 2, &found).await.unwrap();
    let codes = [Some(&date), Some(&label), None, None, Some(&date)];
    for (row, code) in rows.into_iter().zip(codes) {
        assert_eq!(m.row(row).await, done(code));
    }
    assert_eq!(m.counts(2).await, counts(5, 1, 4, 0));
}

#[tokio::test]
async fn wrk_new_5_failed_row_is_tried_again_in_the_next_run() {
    let db = db().await;
    let mut m = mailbox(&db).await;
    let all = [("<m1@example.com>", "1:1", 10)];
    m.list(1, 1000, &all).await;
    let row = m.open().await[0].0;
    m.write(row).await.unwrap();
    let bad = ErrorCode::new("graph:400:bad");
    assert!(m.finish(row, 1, Outcome::Failed(&bad)).await);
    assert_eq!(m.counts(1).await, counts(1, 0, 0, 1));
    assert_eq!(m.open().await, []);

    m.list(2, 1000, &all).await;
    assert_eq!(m.row(row).await, ("Pending".to_owned(), None, None));
    assert_eq!(m.write(row).await, Some(Attempt::Repeat { draft: None }));
}

#[tokio::test]
async fn wrk_new_11_vanished_message_ends_as_skipped() {
    let db = db().await;
    let mut m = mailbox(&db).await;
    let all = [
        ("<m1@example.com>", "1:1", 10),
        ("<m2@example.com>", "1:2", 10),
        ("<m3@example.com>", "1:3", 10),
    ];
    m.list(1, 1000, &all).await;
    let third = m.open().await[2].0;
    assert_eq!(m.list(2, 1000, &all[..2]).await, 1);
    let gone = Some("engine:source-gone".to_owned());
    assert_eq!(m.row(third).await, ("Skipped".to_owned(), gone, None));
    assert_eq!(m.open().await.len(), 2);
    m.list(3, 1000, &all).await;
    assert_eq!(m.row(third).await, ("Pending".to_owned(), None, None));

    m = mailbox(&db).await;
    for (run, bad, status) in [
        (1, &["9:1"][..], "Failed"),
        (2, &[], "Skipped"),
        (3, &["9:1"], "Failed"),
    ] {
        m.list_with(run, 1000, bad, &[]).await;
        assert_eq!(m.rows().await, [row(1, "9:1", status)], "run {run}");
    }
}

#[tokio::test]
async fn wrk_new_12_seed_error_is_not_swallowed() {
    let db = db().await;
    let mut m = mailbox(&db).await;
    let rows = |numbers: [u32; 3], uid: u32| -> Vec<(u32, NewRow)> {
        numbers
            .into_iter()
            .zip(uid..)
            .map(|(number, uid)| {
                let id = format!("<m{uid}@example.com>");
                (number, mail((&id, &format!("1:{uid}"), 10)))
            })
            .collect()
    };
    let mut tx = m.c.begin().await.unwrap();
    ledger::seed(&mut tx, m.mailbox, m.folder, 1, &rows([1, 1, 1], 1))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = m.c.begin().await.unwrap();
    ledger::seed(&mut tx, m.mailbox, m.folder, 1, &rows([1, 0, 1], 4))
        .await
        .unwrap_err();
    tx.rollback().await.unwrap();
    assert_eq!(m.rows().await.len(), 3);
}

const ID: &str = "<same@example.com>";

#[tokio::test]
async fn a_deleted_twin_does_not_hide_a_new_one() {
    let db = db().await;
    for chunk in [1000, 1] {
        let mut m = mailbox(&db).await;
        m.list(1, chunk, &[(ID, "9:1", 10), (ID, "9:2", 10)]).await;
        m.copy(1).await;
        m.list(2, chunk, &[(ID, "9:2", 10), (ID, "9:3", 99)]).await;
        assert_eq!(
            m.rows().await,
            [
                row(1, "9:1", "Migrated"),
                row(2, "9:2", "Migrated"),
                row(3, "9:3", "Pending")
            ]
        );
        let open = m.open().await;
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].1, "9:3");
    }
}

#[tokio::test]
async fn a_message_that_comes_back_gets_its_old_row() {
    let db = db().await;
    let twins = [(ID, "9:1", 10), (ID, "9:2", 20)];
    let later = [(ID, "9:2", 20), (ID, "9:9", 10)];

    let mut m = mailbox(&db).await;
    m.list(1, 1000, &twins).await;
    m.copy(1).await;
    m.list(2, 1000, &later).await;
    assert_eq!(
        m.rows().await,
        [row(1, "9:9", "Migrated"), row(2, "9:2", "Migrated")]
    );

    // `9:1` is still there, only unreadable.
    m = mailbox(&db).await;
    m.list(1, 1000, &twins).await;
    m.copy(1).await;
    m.list_with(2, 1000, &["9:1"], &later).await;
    assert_eq!(
        m.rows().await,
        [
            row(1, "9:1", "Migrated"),
            row(2, "9:2", "Migrated"),
            row(3, "9:9", "Pending")
        ]
    );

    // A row that ended as gone comes last.
    m = mailbox(&db).await;
    m.list(1, 1000, &[(ID, "9:1", 10), (ID, "9:2", 10)]).await;
    m.list(2, 1000, &[(ID, "9:2", 10)]).await;
    m.copy(2).await;
    m.list(3, 1000, &[(ID, "2:2", 10)]).await;
    assert_eq!(
        m.rows().await,
        [row(1, "9:1", "Skipped"), row(2, "2:2", "Migrated")]
    );
    assert_eq!(m.open().await, []);

    // An unknown size is the same only as another unknown size.
    let sized = |reference, size| NewRow {
        size,
        ..mail((ID, reference, 0))
    };
    for (stored, listed, number) in [(None, Some(10), 8), (Some(10), None, 8), (None, None, 7)] {
        let known = [KnownRow {
            identity: IdentityKey::from_message_id(ID).unwrap(),
            occurrence: 7,
            at: at("9:1"),
            size: stored,
            gone: false,
            moved: false,
        }];
        let mut numbers = Numbers::default();
        let chunk = vec![sized("9:9", listed)];
        assert!(numbers.take(chunk, &known).is_empty());
        let numbered = numbers.rest(&known);
        assert_eq!(numbered.len(), 1);
        assert_eq!(numbered[0].0, number, "{stored:?} {listed:?}");
    }

    // Else the new message would take the row of the copied one, and never be copied.
    for chunk in [1000, 1] {
        m = mailbox(&db).await;
        m.list(1, chunk, &[(ID, "9:1", 10)]).await;
        m.copy(1).await;
        let later = vec![sized("9:3", None), sized("9:2", Some(10))];
        m.list_rows(2, chunk, &[], later).await;
        assert_eq!(
            m.rows().await,
            [row(1, "9:2", "Migrated"), row(2, "9:3", "Pending")]
        );
    }

    // A later listing fills in an unknown size, and none takes a known one away.
    m = mailbox(&db).await;
    for (run, listed, stored) in [
        (1, None, None),
        (2, Some(10), Some(10)),
        (3, None, Some(10)),
    ] {
        m.list_rows(run, 1000, &[], vec![sized("9:1", listed)])
            .await;
        let open = ledger::open_rows(&mut m.c, m.mailbox, m.folder, 0)
            .await
            .unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].size, stored, "run {run}");
    }
}

#[tokio::test]
async fn a_changed_uidvalidity_adds_no_row() {
    let db = db().await;
    for chunk in [1000, 1, 3] {
        let mut m = mailbox(&db).await;
        let other = "<other@example.com>";
        m.list(
            1,
            chunk,
            &[
                (ID, "1:1", 10),
                (ID, "1:2", 10),
                (other, "1:3", 10),
                (ID, "1:4", 7),
            ],
        )
        .await;
        m.copy(1).await;
        m.list(
            2,
            chunk,
            &[
                (ID, "2:1", 10),
                (ID, "2:2", 10),
                (other, "2:3", 10),
                (ID, "2:4", 7),
            ],
        )
        .await;
        assert_eq!(
            m.rows().await,
            [
                row(1, "2:3", "Migrated"),
                row(1, "2:1", "Migrated"),
                row(2, "2:2", "Migrated"),
                row(3, "2:4", "Migrated")
            ],
            "chunks of {chunk}"
        );
        assert_eq!(m.counts(2).await, counts(4, 0, 4, 0));
    }
}

#[tokio::test]
async fn numbers_go_on_across_chunks() {
    let db = db().await;
    let mut m = mailbox(&db).await;
    let references = |validity: u32| -> Vec<String> {
        (1..=1001).map(|uid| format!("{validity}:{uid}")).collect()
    };
    let expect = |references: &[String], status: &str| -> Vec<_> {
        (1..)
            .zip(references)
            .map(|(number, at)| row(number, at, status))
            .collect()
    };

    let first = references(1);
    let all: Vec<Mail> = first.iter().map(|at| (ID, at.as_str(), 10)).collect();
    m.list(1, 1000, &all).await;
    assert_eq!(m.rows().await, expect(&first, "Pending"));

    // Open rows come in pages of 1,000.
    let page = m.open().await;
    assert_eq!(page.len(), 1000);
    let rest = ledger::open_rows(&mut m.c, m.mailbox, m.folder, page[999].0)
        .await
        .unwrap();
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].occurrence, 1001);

    m.copy(1).await;
    let second = references(2);
    let all: Vec<Mail> = second.iter().map(|at| (ID, at.as_str(), 10)).collect();
    m.list(2, 1000, &all).await;
    assert_eq!(m.rows().await, expect(&second, "Migrated"));

    // `rest` numbers exactly the messages of `waiting`: `rows` holds only their identities.
    let known = [KnownRow {
        identity: IdentityKey::from_message_id(ID).unwrap(),
        occurrence: 1,
        at: at("1:1"),
        size: Some(10),
        gone: false,
        moved: false,
    }];
    let mut numbers = Numbers::default();
    numbers.take(all.into_iter().map(mail).collect(), &known);
    for left in [1000, 1, 0] {
        assert_eq!(numbers.waiting().len(), left);
        assert_eq!(numbers.rest(&known).len(), left);
    }
}

#[tokio::test]
async fn a_reference_that_comes_twice_counts_once() {
    let db = db().await;
    let twice = [(ID, "9:1", 10), (ID, "9:1", 10)];
    for chunk in [1000, 1] {
        let mut m = mailbox(&db).await;
        for run in 1..=2 {
            m.list(run, chunk, &twice).await;
            assert_eq!(m.rows().await, [row(1, "9:1", "Pending")], "run {run}");
        }
    }
}

#[tokio::test]
async fn adopted_mail_counts_as_already_there() {
    let db = db().await;
    let mut m = mailbox(&db).await;
    m.list(
        1,
        1000,
        &[(ID, "1:1", 10), (ID, "1:2", 10), (ID, "1:3", 10)],
    )
    .await;
    let open = m.open().await;
    m.write(open[1].0).await.unwrap();
    let found: Vec<_> = open
        .iter()
        .map(|(row, _)| (*row, DestId(format!("there-{row}"))))
        .collect();
    let adopted = ledger::adopt(&mut m.c, m.folder, 1, &found).await.unwrap();
    assert_eq!(adopted, 3);
    assert_eq!(m.counts(1).await, counts(3, 1, 2, 0));
    for (id, dest) in found {
        assert_eq!(
            m.row(id).await,
            ("Migrated".to_owned(), None, Some(dest.0.clone()))
        );
    }
}

#[tokio::test]
async fn a_refused_folder_fails_only_its_open_rows() {
    let db = db().await;
    let mut m = mailbox(&db).await;
    let all = [
        ("<m1@example.com>", "1:1", 10),
        ("<m2@example.com>", "1:2", 10),
        ("<m3@example.com>", "1:3", 10),
    ];
    m.list(1, 1000, &all).await;
    let ids: Vec<i64> = m.open().await.into_iter().map(|(id, _)| id).collect();
    m.write(ids[0]).await.unwrap();
    let dest = DestId("dest-1".to_owned());
    assert!(m.finish(ids[0], 1, Outcome::Migrated(&dest, None)).await);
    m.write(ids[1]).await.unwrap();
    let draft = DestId("draft-2".to_owned());
    ledger::note_draft(&mut m.c, ids[1], &draft, None)
        .await
        .unwrap();

    let code = ErrorCode::new("imap:command-no");
    ledger::folder_refused(&mut m.c, m.folder, 2, &code)
        .await
        .unwrap();
    let failed = |dest: Option<&str>| {
        let code = Some("imap:command-no".to_owned());
        ("Failed".to_owned(), code, dest.map(str::to_owned))
    };
    assert_eq!(
        m.row(ids[0]).await,
        ("Migrated".to_owned(), None, Some("dest-1".to_owned()))
    );
    assert_eq!(m.row(ids[1]).await, failed(Some("draft-2")));
    assert_eq!(m.row(ids[2]).await, failed(None));
    assert_eq!(m.counts(2).await, counts(3, 0, 1, 2));
    let error = ledger::folder_error(&mut m.c, m.mailbox).await.unwrap();
    assert_eq!(error, Some(code.clone()));
    let folders = ledger::folders(&mut m.c, m.mailbox).await.unwrap();
    assert_eq!(folders[0].error, Some(code));

    ledger::clear_folder_errors(&mut m.c, m.mailbox)
        .await
        .unwrap();
    let error = ledger::folder_error(&mut m.c, m.mailbox).await.unwrap();
    assert_eq!(error, None);
    m.list(3, 1000, &all).await;
    assert_eq!(m.open().await.len(), 2);
    assert_eq!(
        m.write(ids[1]).await,
        Some(Attempt::Repeat { draft: Some(draft) })
    );
}

#[tokio::test]
async fn an_unreadable_entry_is_a_failure_only_while_it_is_one() {
    let db = db().await;
    let one = [(ID, "9:1", 10)];

    let mut m = mailbox(&db).await;
    m.seed_failed(1, "9:1").await;
    assert_eq!(m.rows().await, [row(1, "9:1", "Failed")]);
    m.list(1, 1000, &one).await;
    assert_eq!(m.rows().await, [row(1, "9:1", "Pending")]);

    m = mailbox(&db).await;
    m.list(1, 1000, &one).await;
    m.copy(1).await;
    m.list_with(2, 1000, &["9:1"], &[]).await;
    assert_eq!(m.rows().await, [row(1, "9:1", "Migrated")]);
    assert_eq!(m.counts(2).await.failed, 0);

    m = mailbox(&db).await;
    m.list(1, 1000, &one).await;
    m.list_with(1, 1000, &["9:1"], &[]).await;
    assert_eq!(m.rows().await, [row(1, "9:1", "Pending")]);

    // Another listing of the run already ended the row as gone. The entry is there after all.
    m = mailbox(&db).await;
    m.list(1, 1000, &one).await;
    assert_eq!(m.list(2, 1000, &[]).await, 1);
    m.list_with(2, 1000, &["9:1"], &[]).await;
    assert_eq!(
        m.rows().await,
        [row(1, "9:1", "Skipped"), row(1, "9:1", "Failed")]
    );
    let code: Option<String> = sqlx::query_scalar(
        "select error_code from ledger where folder_id = $1 and status = 'Failed'",
    )
    .bind(m.folder)
    .fetch_one(&mut *m.c)
    .await
    .unwrap();
    assert_eq!(code.as_deref(), Some("imap:unreadable"));

    // One listing gives the entry both ways, because its pages moved. The message counts.
    m = mailbox(&db).await;
    m.list_with(1, 1000, &["9:1"], &one).await;
    assert_eq!(m.rows().await, [row(1, "9:1", "Pending")]);

    // The same while the message waits for its number.
    m = mailbox(&db).await;
    m.list(1, 1000, &one).await;
    m.copy(1).await;
    let mut numbers = Numbers::default();
    let chunk = vec![mail((ID, "2:1", 10))];
    ledger::seed_chunk(&mut m.c, m.mailbox, m.folder, 2, &mut numbers, chunk)
        .await
        .unwrap();
    numbers.unreadable(&at("2:1"));
    m.seed_failed(2, "2:1").await;
    let mut more = true;
    while more {
        more = ledger::seed_rest(&mut m.c, m.mailbox, m.folder, 2, &mut numbers)
            .await
            .unwrap();
    }
    assert_eq!(m.rows().await, [row(1, "2:1", "Migrated")]);
}

/// Which copies other messages with this Message-ID have. Each question of the runner that looks for them is asked here.
#[tokio::test]
async fn ids_are_held_per_destination_folder() {
    let db = db().await;
    // The second mailbox has the same folders and ids, and changes no answer.
    let mut boxes = [mailbox(&db).await, mailbox(&db).await];
    let mut rows = Vec::new();
    for this in &mut boxes {
        let mut folders = Vec::new();
        for (source, dest) in [("A", "D"), ("B", "D"), ("C", "E")] {
            let folder = this.save(source, dest).await.id;
            ledger::folder_dest(&mut this.c, folder, dest)
                .await
                .unwrap();
            folders.push(folder);
        }
        for folder in ledger::folders(&mut this.c, this.mailbox).await.unwrap() {
            let own = folders
                .contains(&folder.id)
                .then(|| folder.dest.to_string());
            assert_eq!(folder.dest_ref, own);
        }
        // The first one is Failed.
        let list: [(usize, &str, &str); 7] = [
            (0, "<1@x>", ""),
            (0, "<1@x>", "5:1:D"),
            (0, "<2@x>", "5:2:D"),
            (1, "<1@x>", "5:3:D"),
            (2, "<1@x>", "5:1:E"),
            (2, "<3@x>", "5:2:E"),
            (2, "<4@x>", ""),
        ];
        for (at, folder) in folders.iter().copied().enumerate() {
            this.folder = folder;
            let own = list.iter().enumerate().filter(|(_, row)| row.0 == at);
            let own: Vec<_> = own.map(|(n, row)| (n.to_string(), row)).collect();
            let mails: Vec<_> = own.iter().map(|(at, row)| (row.1, &**at, 9)).collect();
            this.list(1, 100, &mails).await;
            let open = this.open().await;
            for ((row, _), (_, (.., id))) in open.iter().zip(&own) {
                this.write(*row).await.unwrap();
                let id = DestId((*id).to_owned());
                let too_big = ErrorCode::new("imap:too-big");
                let end = match &*id.0 {
                    "" => Outcome::Failed(&too_big),
                    _ => Outcome::Migrated(&id, None),
                };
                assert!(this.finish(*row, 1, end).await);
            }
            rows.push(open.into_iter().map(|row| row.0).collect::<Vec<_>>());
        }
        this.folder = folders[0];
    }
    let [this, _] = &mut boxes;
    let (a, c) = (rows[0].clone(), rows[2].clone());
    let taken = async |this: &mut TestBox, row| {
        let ids = ledger::taken_ids(&mut this.c, row).await.unwrap();
        ids.into_iter().map(|id| id.0).collect::<Vec<_>>()
    };
    assert_eq!(taken(this, a[0]).await, ["5:1:D", "5:3:D", "5:1:E"]);
    assert_eq!(taken(this, a[1]).await, ["5:3:D", "5:1:E"]);
    assert_eq!(taken(this, c[0]).await, ["5:1:D", "5:3:D"]);
    assert_eq!(taken(this, c[2]).await, Vec::<String>::new());

    // The source shows the second message of A in C now. Its copy still lies in D, and its id says so.
    let folder = |n: i64| this.folder + n;
    let (from, to) = (folder(0), folder(2));
    let moves = "update ledger set moved_to = $1 where id = $2";
    let second = sqlx::query(moves).bind(to).bind(a[1]);
    second.execute(&mut *this.c).await.unwrap();
    assert_eq!(taken(this, a[0]).await, ["5:1:D", "5:3:D", "5:1:E"]);

    // For A, which has one destination with B: what the other rows hold, whether their message is there, and whether their copy is.
    let elsewhere = async |this: &mut TestBox, folders: &[i64]| {
        let rows = sqlx::query_as::<_, (String, bool, bool)>(ELSEWHERE);
        let rows = rows.bind(folders[0]).bind(folders);
        rows.fetch_all(&mut *this.c).await.unwrap()
    };
    let merged = [from, from + 1];
    let row = |id: &str, is_merged, lies_here| (id.to_owned(), is_merged, lies_here);
    assert_eq!(
        elsewhere(this, &merged).await,
        [
            row("5:1:D", false, true),
            row("5:3:D", true, true),
            row("5:1:E", false, false),
        ]
    );
    // It is written again, for the folder where it is now.
    let again = "update ledger set copied_to = moved_to, dest_id = '5:9:E' where id = $1";
    let again = sqlx::query(again).bind(a[1]);
    again.execute(&mut *this.c).await.unwrap();
    assert_eq!(
        elsewhere(this, &merged).await[0],
        row("5:9:E", false, false)
    );

    // A message that came from another folder is one of C too, and C had none with its Message-ID.
    let one =
        "update ledger set identity_key = 'mid:2@x' where dest_id = '5:3:D' and mailbox_id = $1";
    let one = sqlx::query(one).bind(this.mailbox);
    one.execute(&mut *this.c).await.unwrap();
    assert_eq!(taken(this, a[2]).await, ["5:3:D"]);
    let moves = sqlx::query(moves).bind(to).bind(a[2]);
    moves.execute(&mut *this.c).await.unwrap();
    let there = elsewhere(this, &[to]).await;
    assert!(there.contains(&row("5:3:D", false, false)), "{there:?}");

    // A message that failed holds no copy.
    let fails = "update ledger set status = 'Failed' where dest_id = '5:3:D' and mailbox_id = $1";
    let fails = sqlx::query(fails).bind(this.mailbox);
    fails.execute(&mut *this.c).await.unwrap();
    assert_eq!(taken(this, a[2]).await, Vec::<String>::new());
}

/// `rows_elsewhere`, and of its columns those of the test.
const ELSEWHERE: &str = concat!(
    "with e as (",
    include_str!("../src/sql/rows_elsewhere.sql"),
    ") select dest_id, \"is_merged!\", \"lies_here!\" from e where dest_id is not null order by id"
);
