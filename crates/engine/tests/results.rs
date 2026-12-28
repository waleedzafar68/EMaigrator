//! What the results page shows: whether both mailboxes match, the counts, the folders, the failures.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{fmt::Write as _, sync::Arc};

use common::{Db, Fake, approved, awaiting, db, msg, ready, run_to_end, tenant};
use emaigrator_core::{Access, ErrorClass, ErrorCode, JobStatus, MailError};
use emaigrator_engine::{
    AuditFilter, Counts, Job, LEASE, Mailbox, Page, Results, StoreError, queue,
};
use sqlx::AssertSqlSafe;
use time::OffsetDateTime;
use tokio::task::JoinSet;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const B: (&str, &str) = ("b@old.example.com", "y@new.example.com");
const OLD: &str = A.0;
const NEW: &str = A.1;
const INBOX: &[&str] = &["Inbox"];
const CHANGED: Option<&str> = Some("engine:source-changed");
const NOT_CHECKED: Option<&str> = Some("engine:not-checked");
const MISSING: Option<&str> = Some("engine:missing-at-destination");
const REFUSED: Option<&str> = Some("imap:command-no");
const TOO_LARGE: &str = "graph:413";
const GONE: Option<&str> = Some("engine:source-gone");

/// One row of `ledger`: status, run, code.
type Message = (&'static str, i32, Option<&'static str>);

#[derive(Clone, Debug, Default)]
struct Dir {
    verified: Option<i32>,
    /// `source_count`, `dest_found`, `dest_missing`, whatever run they are of.
    numbers: Option<[i32; 3]>,
    error: Option<&'static str>,
    messages: Vec<Message>,
}

#[derive(Clone, Debug)]
struct Pair {
    status: &'static str,
    started: bool,
    enumerated: Option<i32>,
    code: Option<&'static str>,
    /// `total`, `migrated`, `skipped`, `failed`.
    counts: [i32; 4],
    dirs: Vec<Dir>,
}

#[derive(Clone, Debug)]
struct Case {
    status: &'static str,
    run: i32,
    deleted: bool,
    pairs: Vec<Pair>,
}

fn is_over(status: &str) -> bool {
    ["Completed", "Partial", "Failed", "Cancelled"].contains(&status)
}

fn counts([total, migrated, skipped, failed]: [i32; 4]) -> Counts {
    Counts {
        total,
        migrated,
        skipped,
        failed,
    }
}

fn text(value: Option<&str>) -> String {
    value.map_or_else(|| "null".to_owned(), |value| format!("'{value}'"))
}

fn number(value: Option<i32>) -> String {
    value.map_or_else(|| "null".to_owned(), |value| value.to_string())
}

/// Stores the cases as jobs of the tenant. Folder n of a mailbox is `["Fn"]`, copied to `["Dn"]`.
async fn insert(db: &Db, cases: &[Case]) -> Vec<Uuid> {
    let (mut sql, mut ids) = (String::new(), vec![]);
    for case in cases {
        let (job, tenant, Case { status, run, .. }) = (Uuid::now_v7(), db.tenant.get(), case);
        let ended = if is_over(status) { "now()" } else { "null" };
        let deleted = if case.deleted { "now()" } else { "null" };
        writeln!(
            sql,
            "insert into jobs (id, tenant_id, status, run_no, finished_at, data_deleted_at)
             values ('{job}', '{tenant}', '{status}', {run}, {ended}, {deleted});"
        )
        .unwrap();
        for (position, pair) in case.pairs.iter().enumerate() {
            let (id, [total, migrated, skipped, failed]) = (Uuid::now_v7(), pair.counts);
            let started = if pair.started { "now()" } else { "null" };
            writeln!(
                sql,
                "insert into mailboxes (id, job_id, position, source_account, dest_account, status, enumerated_run, error_code,
                                        total, migrated, skipped, failed, started_at)
                 values ('{id}', '{job}', {position}, '{position}@old', '{position}@new', '{}', {}, {}, {total}, {migrated},
                         {skipped}, {failed}, {started});",
                pair.status,
                number(pair.enumerated),
                text(pair.code)
            )
            .unwrap();
            for (n, dir) in pair.dirs.iter().enumerate() {
                let [source, found, missing] = dir
                    .numbers
                    .map_or([None; 3], |all| all.map(Some))
                    .map(number);
                writeln!(
                    sql,
                    "insert into folders (mailbox_id, source_path, native, dest_path, error_code, verified_run, source_count,
                                          dest_found, dest_missing)
                     values ('{id}', '[\"F{n}\"]', 'n', '[\"D{n}\"]', {}, {}, {source}, {found}, {missing});",
                    text(dir.error),
                    number(dir.verified)
                )
                .unwrap();
                for (key, (status, run, code)) in dir.messages.iter().enumerate() {
                    writeln!(
                        sql,
                        "insert into ledger (mailbox_id, folder_id, identity_key, source_ref, status, run_no, error_code)
                         values ('{id}', currval('folders_id_seq'), '{key}', '{key}', '{status}', {run}, {});",
                        text(*code)
                    )
                    .unwrap();
                }
            }
        }
        ids.push(job);
    }
    let made = sqlx::raw_sql(AssertSqlSafe(sql));
    made.execute(&db.pool).await.unwrap();
    ids
}

async fn results(db: &Db, job: Uuid) -> (Job, Vec<Mailbox>, Results) {
    db.store.results(db.me, job).await.unwrap()
}

async fn matched(db: &Db, case: Case) -> Option<bool> {
    let job = insert(db, &[case]).await[0];
    results(db, job).await.2.matched
}

/// The four counts of these messages in this run. One that vanished before its copy is in none.
fn tally(messages: &[Message], run: i32) -> [i32; 4] {
    let mut four = [0; 4];
    for (status, of_run, code) in messages {
        if *code == GONE {
            continue;
        }
        four[0] += 1;
        match *status {
            "Migrated" if *of_run == run => four[1] += 1,
            "Migrated" | "Skipped" => four[2] += 1,
            "Failed" => four[3] += 1,
            _ => {}
        }
    }
    four
}

/// A mailbox with one folder, as run 1 leaves it.
fn ended(status: &'static str, code: Option<&'static str>, dir: Dir) -> Pair {
    Pair {
        status,
        started: true,
        enumerated: Some(1),
        code,
        counts: tally(&dir.messages, 1),
        dirs: vec![dir],
    }
}

fn job(status: &'static str, pairs: Vec<Pair>) -> Case {
    Case {
        status,
        run: 1,
        deleted: false,
        pairs,
    }
}

/// Every line of the table in the plan of the check, in its order: in source now, found, missing, already there,
/// failed, how the mailbox ended, and what the page says.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one entry for each line of the table"
)]
async fn g55_matched_follows_the_truth_table() {
    let db = db().await;
    let counted = |numbers| Dir {
        verified: Some(1),
        numbers: Some(numbers),
        ..Dir::default()
    };
    let whole = || ended("Completed", None, counted([10, 10, 0]));
    let nothing = Dir::default();
    let refused = Dir {
        error: REFUSED,
        ..Dir::default()
    };
    let table = [
        (
            "everything arrived",
            counted([10, 10, 0]),
            0,
            0,
            "Completed",
            None,
            Some(true),
        ),
        (
            "second run, nothing new",
            counted([10, 10, 0]),
            10,
            0,
            "Completed",
            None,
            Some(true),
        ),
        (
            "one copy was lost",
            counted([10, 9, 1]),
            0,
            0,
            "Partial",
            MISSING,
            Some(false),
        ),
        (
            "one was refused",
            counted([10, 9, 0]),
            0,
            1,
            "Partial",
            None,
            Some(false),
        ),
        (
            "one arrived",
            counted([11, 10, 0]),
            0,
            0,
            "Completed",
            CHANGED,
            Some(false),
        ),
        (
            "one arrived, one went",
            counted([10, 10, 0]),
            0,
            0,
            "Completed",
            CHANGED,
            Some(false),
        ),
        (
            "one was deleted after its copy",
            counted([9, 10, 0]),
            0,
            0,
            "Completed",
            None,
            Some(true),
        ),
        (
            "one was deleted at both ends",
            counted([9, 9, 0]),
            0,
            0,
            "Completed",
            None,
            Some(true),
        ),
        (
            "one vanished before its copy",
            counted([9, 9, 0]),
            0,
            0,
            "Completed",
            None,
            Some(true),
        ),
        (
            "empty folder",
            counted([0, 0, 0]),
            0,
            0,
            "Completed",
            None,
            Some(true),
        ),
        ("cancelled", nothing.clone(), 0, 0, "Cancelled", None, None),
        (
            "the source refused the folder",
            refused,
            0,
            0,
            "Partial",
            REFUSED,
            None,
        ),
        (
            "a destination folder was not read",
            nothing,
            0,
            0,
            "Partial",
            NOT_CHECKED,
            None,
        ),
    ];
    for (line, mut dir, already, failed, status, code, expected) in table {
        let total = if line == "empty folder" { 0 } else { 10 };
        dir.messages = vec![("Migrated", 1, None); total - already - failed];
        if line == "one vanished before its copy" {
            dir.messages[0] = ("Skipped", 1, GONE);
        }
        dir.messages.extend(vec![("Skipped", 1, None); already]);
        dir.messages
            .extend(vec![("Failed", 1, Some(TOO_LARGE)); failed]);
        let error = dir.error;
        let case = job(status, vec![ended(status, code, dir)]);
        let id = insert(&db, &[case]).await[0];
        let (_, _, found) = results(&db, id).await;
        assert_eq!(found.matched, expected, "{line}");
        let shown = found.folders[0].error.as_ref().map(ErrorCode::as_str);
        assert_eq!(shown, error, "{line}");
    }

    assert_eq!(matched(&db, job("Running", vec![whole()])).await, None);
    // A code that has no line of its own.
    let odd = ended(
        "Completed",
        Some("engine:worker-gave-up"),
        counted([10, 10, 0]),
    );
    assert_eq!(matched(&db, job("Completed", vec![odd])).await, Some(false));
    // The include list fits none of its folders.
    let without = Pair {
        dirs: vec![],
        ..whole()
    };
    let both = job("Completed", vec![whole(), without.clone()]);
    assert_eq!(matched(&db, both).await, Some(true));
    // Nor any other folder of the job: nothing was compared.
    let nothing = job("Completed", vec![without.clone(), without]);
    assert_eq!(matched(&db, nothing).await, None);

    let id = insert(&db, &[job("Completed", vec![whole()])]).await[0];
    assert_eq!(results(&db, id).await.2.matched, Some(true));
    db.store.delete_data(db.me, id).await.unwrap();
    assert_eq!(results(&db, id).await.2.matched, None);
}

/// `SplitMix64`: the same cases in every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        usize::try_from((z ^ (z >> 31)) % sides as u64).unwrap()
    }

    fn pick<T: Clone>(&mut self, of: &[T]) -> T {
        of[self.roll(of.len())].clone()
    }

    /// Mostly the first.
    fn usual<T: Clone>(&mut self, of: &[T]) -> T {
        if self.roll(10) < 7 {
            of[0].clone()
        } else {
            self.pick(of)
        }
    }

    fn case(&mut self) -> Case {
        const JOB: [&str; 9] = [
            "Completed",
            "Partial",
            "Failed",
            "Cancelled",
            "Running",
            "Paused",
            "Draft",
            "PreFlight",
            "AwaitingApproval",
        ];
        const PAIR: [&str; 6] = [
            "Completed",
            "Partial",
            "Failed",
            "Cancelled",
            "Running",
            "Pending",
        ];
        let run = i32::try_from(self.roll(3)).unwrap() + 1;
        let runs = [Some(run), Some(run - 1), None];
        let deleted = self.roll(15) == 0;
        let pairs = (0..=self.roll(3)).map(|_| {
            let dirs = if deleted {
                0
            } else {
                self.usual(&[1, 0, 2, 3])
            };
            let dirs = (0..dirs).map(|_| {
                let verified = self.usual(&runs);
                let missing = self.usual(&[0, 0, 1, 3]);
                Dir {
                    verified,
                    numbers: verified
                        .filter(|_| self.roll(40) > 0)
                        .map(|_| [self.pick(&[0, 9, 10]), self.pick(&[0, 9]), missing]),
                    error: self.usual(&[None, REFUSED]),
                    messages: (0..self.roll(5)).map(|_| self.message(run)).collect(),
                }
            });
            let dirs = dirs.collect();
            let failed = self.usual(&[0, 0, 2]);
            Pair {
                status: self.usual(&PAIR),
                started: self.usual(&[true, false]),
                enumerated: self.usual(&runs),
                code: self.usual(&[None, CHANGED, MISSING, NOT_CHECKED, REFUSED]),
                counts: [20 + failed, 7, 13, failed],
                dirs,
            }
        });
        let pairs = pairs.collect();
        Case {
            status: self.usual(&JOB),
            run,
            deleted,
            pairs,
        }
    }

    fn message(&mut self, run: i32) -> Message {
        let status = self.pick(&[
            "Migrated", "Migrated", "Skipped", "Failed", "Pending", "Writing",
        ]);
        let code = match status {
            "Failed" => Some(self.pick(&[TOO_LARGE, "imap:timeout"])),
            "Skipped" => self.pick(&[GONE, None]),
            _ => None,
        };
        (status, self.pick(&[run, run - 1]), code)
    }
}

/// The table in the plan of the check, in words: nobody knows before every mailbox was compared to its end in this run.
/// After that one fault anywhere is a no.
fn says(case: &Case) -> Option<bool> {
    let now = Some(case.run);
    let no_folder = case.pairs.iter().all(|pair| pair.dirs.is_empty());
    if !is_over(case.status) || case.deleted || no_folder {
        return None;
    }
    let mut good = true;
    for pair in &case.pairs {
        if !["Completed", "Partial"].contains(&pair.status) || pair.enumerated != now {
            return None;
        }
        for dir in &pair.dirs {
            if dir.error.is_some() || dir.verified != now {
                return None;
            }
            good &= dir.numbers.is_some_and(|[.., missing]| missing == 0);
        }
        good &= pair.status == "Completed" && pair.code.is_none() && pair.counts[3] == 0;
    }
    Some(good)
}

#[tokio::test]
async fn random_jobs_get_the_answer_of_the_table_and_the_numbers_of_their_run() {
    let db = db().await;
    let mut dice = Dice(63);
    let cases: Vec<_> = (0..4000).map(|_| dice.case()).collect();
    let mut seen = [0; 3];
    for part in cases.chunks(200) {
        let ids = insert(&db, part).await;
        for (case, id) in part.iter().zip(ids) {
            let (_, mailboxes, found) = results(&db, id).await;
            let expected = says(case);
            assert_eq!(found.matched, expected, "{case:?}");
            seen[expected.map_or(2, usize::from)] += 1;

            let sum = |at: usize| case.pairs.iter().map(|pair| pair.counts[at]).sum();
            assert_eq!(found.counts, counts([0, 1, 2, 3].map(sum)), "{case:?}");

            // A run says nothing of a mailbox that it has not started.
            let pairs = case.pairs.iter().zip(&mailboxes);
            let dirs = pairs.filter(|(pair, _)| pair.started);
            let dirs = dirs.flat_map(|(pair, mailbox)| {
                let dirs = pair.dirs.iter().enumerate();
                dirs.map(move |(n, dir)| (mailbox.id, n, dir))
            });
            let dirs: Vec<_> = dirs.collect();
            assert_eq!(found.folders.len(), dirs.len(), "{case:?}");
            for (shown, (mailbox, n, dir)) in found.folders.iter().zip(&dirs) {
                assert_eq!(shown.mailbox, *mailbox);
                assert_eq!(shown.source.segments(), [format!("F{n}")]);
                assert_eq!(shown.dest.segments(), [format!("D{n}")]);
                let is_now = dir.verified == Some(case.run);
                let live = [shown.source_count, shown.dest_found, shown.dest_missing];
                let counted = dir.numbers.filter(|_| is_now);
                assert_eq!(
                    live,
                    counted.map_or([None; 3], |all| all.map(Some)),
                    "{case:?}"
                );
                let error = shown.error.as_ref().map(ErrorCode::as_str);
                assert_eq!(error, dir.error, "{case:?}");
                let expected = counts(tally(&dir.messages, case.run));
                assert_eq!(shown.counts, expected, "{case:?}");
            }

            let messages = dirs.iter().flat_map(|(.., dir)| &dir.messages);
            let codes: Vec<_> = messages
                .filter(|row| row.0 == "Failed")
                .map(|row| row.2)
                .collect();
            let mut failures: Vec<_> = [TOO_LARGE, "imap:timeout"]
                .map(|code| {
                    (
                        code,
                        codes.iter().filter(|found| **found == Some(code)).count(),
                    )
                })
                .into_iter()
                .filter(|(_, count)| *count > 0)
                .collect();
            failures.sort_by_key(|(code, count)| (std::cmp::Reverse(*count), *code));
            let shown = found.failures.iter();
            let shown: Vec<_> = shown
                .map(|(code, count)| (code.as_str(), usize::try_from(*count).unwrap()))
                .collect();
            assert_eq!(shown, failures, "{case:?}");
        }
    }
    assert!(seen.iter().all(|count| *count > 200), "{seen:?}");
}

/// A person who deletes the old mailbox must never read the tick of one run beside the numbers of another.
#[tokio::test]
async fn every_part_is_of_the_same_moment() {
    let db = db().await;
    let id = approved(&db, &[A]).await;
    let begin = "update jobs set status = 'Running', run_no = run_no + 1, finished_at = null;
                 update mailboxes set status = 'Pending', started_at = null, total = 0, migrated = 0;";
    let end = "update mailboxes set status = 'Completed', started_at = now(), total = 1, migrated = 1, enumerated_run = j.run_no from jobs j;
               update folders set verified_run = j.run_no, source_count = 1, dest_found = 1, dest_missing = 0 from jobs j;
               update ledger set run_no = j.run_no from jobs j;
               update jobs set status = 'Completed', finished_at = now();";
    let first = "insert into folders (mailbox_id, source_path, native, dest_path) select id, '[\"F\"]', 'n', '[\"D\"]' from mailboxes;
                 insert into ledger (mailbox_id, folder_id, identity_key, source_ref, status, run_no)
                 select mailbox_id, id, 'k', 'r', 'Migrated', 0 from folders;";
    sqlx::raw_sql(first).execute(&db.pool).await.unwrap();

    let mut readers = JoinSet::new();
    for _ in 0..2 {
        let (store, me) = (db.store.clone(), db.me);
        readers.spawn(async move {
            let mut seen = [0, 0];
            while seen.iter().any(|count| *count < 100) {
                let (job, mailboxes, found) = store.results(me, id).await.unwrap();
                let over = job.status == JobStatus::Completed;
                seen[usize::from(over)] += 1;
                let now = i32::from(over);
                assert_eq!(found.matched, over.then_some(true));
                assert_eq!(found.counts, counts([now, now, 0, 0]));
                assert_eq!(mailboxes[0].counts, found.counts);
                assert_eq!(found.folders.len(), usize::from(over));
                for folder in found.folders {
                    assert_eq!(folder.source_count, Some(1));
                    assert_eq!(folder.counts.migrated, 1);
                }
            }
        });
    }
    let write = async {
        loop {
            for change in [begin, end] {
                let mut tx = db.pool.begin().await.unwrap();
                sqlx::raw_sql(change).execute(&mut *tx).await.unwrap();
                tx.commit().await.unwrap();
            }
        }
    };
    tokio::select! {
        () = write => {}
        _ = readers.join_all() => {}
    }
}

#[tokio::test]
async fn sums_over_int4_are_cut_and_no_error() {
    let db = db().await;
    let most = Pair {
        counts: [i32::MAX, i32::MAX - 1, 1, 0],
        ..ended("Completed", None, Dir::default())
    };
    let id = insert(&db, &[job("Completed", vec![most.clone(), most])]).await[0];
    let (_, _, found) = results(&db, id).await;
    assert_eq!(found.counts, counts([i32::MAX, i32::MAX, 2, 0]));
}

#[tokio::test]
async fn results_of_another_tenant_and_of_no_job_are_not_found() {
    let db = db().await;
    let id = insert(&db, &[job("Completed", vec![])]).await[0];
    // Without a mailbox there is nothing that could match.
    assert_eq!(results(&db, id).await.2.matched, None);
    let other = Access::Tenant(tenant(&db.pool).await);
    for (access, id) in [(other, id), (db.me, Uuid::now_v7())] {
        let hidden = db.store.results(access, id).await;
        assert!(matches!(hidden, Err(StoreError::NotFound)), "{hidden:?}");
    }
}

const fn four(of: Counts) -> [i32; 4] {
    [of.total, of.migrated, of.skipped, of.failed]
}

/// What the page says: status, matched, and the four counts. Those of the job are the sums over its folders.
async fn shown(db: &Db, job: Uuid) -> (JobStatus, Option<bool>, [i32; 4]) {
    let (job, _, found) = results(db, job).await;
    let sum = found.folders.iter().fold([0; 4], |mut sum, folder| {
        for (sum, count) in sum.iter_mut().zip(four(folder.counts)) {
            *sum += count;
        }
        sum
    });
    let counts = four(found.counts);
    if job.data_deleted_at.is_none() {
        assert_eq!(sum, counts, "the folders and the job");
        let failed: i64 = found.failures.iter().map(|(_, count)| count).sum();
        assert_eq!(failed, i64::from(counts[3]), "the reasons and the job");
    }
    (job.status, found.matched, counts)
}

/// Each reason and each folder is there, however many there are, also a reason that is a fault of the program.
#[tokio::test]
async fn every_reason_and_every_folder_is_shown() {
    let db = db().await;
    let codes = [
        (TOO_LARGE, 3),
        ("engine:message-crashed", 2),
        ("imap:timeout", 1),
    ];
    let failed = codes.map(|(code, count)| vec![("Failed", 1, Some(code)); count]);
    let mut dirs: Vec<_> = failed
        .map(|messages| Dir {
            messages,
            ..Dir::default()
        })
        .into();
    dirs.resize(120, Dir::default());
    let pair = Pair {
        counts: [6, 0, 0, 6],
        dirs,
        ..ended("Partial", None, Dir::default())
    };
    let id = insert(&db, &[job("Partial", vec![pair])]).await[0];
    let (_, _, counts) = shown(&db, id).await;
    assert_eq!(counts, [6, 0, 0, 6]);
    let found = results(&db, id).await.2;
    assert_eq!(found.folders.len(), 120);
    let reasons = found.failures.iter();
    let reasons: Vec<_> = reasons
        .map(|(code, count)| (code.as_str(), usize::try_from(*count).unwrap()))
        .collect();
    assert_eq!(reasons, codes);
}

/// The check looks at one folder after the other, so the answer is as old as the first look.
#[tokio::test]
async fn the_answer_is_as_old_as_the_first_look_of_this_run() {
    let db = db().await;
    let dir = |verified| Dir {
        verified,
        numbers: verified.map(|_| [0; 3]),
        ..Dir::default()
    };
    let pair = |dirs| Pair {
        dirs,
        ..ended("Completed", None, Dir::default())
    };
    // The folders of an earlier run and of no run were not compared now.
    let case = Case {
        run: 2,
        ..job(
            "Partial",
            vec![
                pair(vec![dir(Some(2)), dir(Some(1))]),
                pair(vec![dir(Some(2)), dir(None)]),
            ],
        )
    };
    let never = Case {
        run: 3,
        ..case.clone()
    };
    let goes_on = Case {
        status: "Running",
        ..case.clone()
    };
    let ids = insert(&db, &[case, never, goes_on]).await;
    // Oldest first: of run 1, then the second mailbox, then the first.
    let times = "update folders f set verified_at = case when f.verified_run = 1 then timestamptz '2027-01-31 08:00Z'
                     when m.position = 1 then '2027-01-31 09:00Z' else '2027-01-31 10:00Z' end
                 from mailboxes m where m.id = f.mailbox_id and f.verified_run is not null";
    sqlx::raw_sql(times).execute(&db.pool).await.unwrap();
    let checked = async |id| {
        results(&db, id)
            .await
            .2
            .checked_at
            .map(OffsetDateTime::unix_timestamp)
    };
    // 2027-01-31 09:00 UTC.
    assert_eq!(checked(ids[0]).await, Some(1_801_386_000));
    assert_eq!(checked(ids[1]).await, None);
    assert_eq!(checked(ids[2]).await, Some(1_801_386_000));
    db.store.delete_data(db.me, ids[0]).await.unwrap();
    assert_eq!(checked(ids[0]).await, None);
}

/// What each kind of run leaves for the reader.
#[tokio::test]
async fn the_four_counts_after_each_kind_of_run() {
    use JobStatus::{Cancelled, Completed, Failed, Partial};
    let (db, fake) = (db().await, Fake::new());
    let error = |class, code| MailError {
        class,
        code: ErrorCode::new(code),
    };
    let run = async |job| run_to_end(&db, &fake, job).await;
    let again = async |job| {
        db.store.rerun(db.me, job).await.unwrap();
        // Before a worker takes it, this run has seen nothing: no count, no folder, no reason.
        assert_eq!(shown(&db, job).await.2, [0; 4]);
        run(job).await;
        shown(&db, job).await
    };
    let first = async |numbers: std::ops::RangeInclusive<u32>, fault: Option<(&str, MailError)>| {
        for folder in [(OLD, INBOX), (NEW, INBOX)] {
            fake.put(folder.0, folder.1, vec![]);
            fake.remove_folder(folder.0, folder.1);
        }
        fake.put(OLD, INBOX, numbers.map(msg).collect());
        if let Some((call, error)) = fault {
            fake.fail(call, 1, error);
        }
        let job = approved(&db, &[A]).await;
        run(job).await;
        (job, shown(&db, job).await)
    };

    let (job, now) = first(1..=4, None).await;
    assert_eq!(now, (Completed, Some(true), [4, 4, 0, 0]));
    assert_eq!(again(job).await, (Completed, Some(true), [4, 0, 4, 0]));
    // Deleted at the source since: the source holds 3, and "already there" goes on to count 4.
    fake.remove(OLD, INBOX, 1);
    assert_eq!(again(job).await, (Completed, Some(true), [4, 0, 4, 0]));
    assert_eq!(results(&db, job).await.2.folders[0].source_count, Some(3));
    // Cancelled before any worker took it: this run has seen nothing.
    db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(shown(&db, job).await.2, [0; 4]);
    db.store.cancel(db.me, job).await.unwrap();
    assert_eq!(shown(&db, job).await, (Cancelled, None, [0; 4]));
    db.store.rerun(db.me, job).await.unwrap();
    run(job).await;
    db.store.delete_data(db.me, job).await.unwrap();
    assert_eq!(shown(&db, job).await, (Completed, None, [4, 0, 4, 0]));
    assert!(results(&db, job).await.2.folders.is_empty());

    // Vanished between the listing and its copy: it is in no count, and the log knows it.
    for (all, left) in [(4, 3), (1, 0)] {
        let open = fake.block("open Inbox 1");
        let vanishes = async {
            open.reached().await;
            fake.remove(OLD, INBOX, 1);
            drop(open);
        };
        let ((job, now), ()) = tokio::join!(first(1..=all, None), vanishes);
        assert_eq!(now, (Completed, Some(true), [left, left, 0, 0]));
        let log = (db.store).audit(db.me, job, AuditFilter::default(), Page::default());
        let codes = log.await.unwrap().into_iter().map(|row| row.error_code);
        let codes: Vec<_> = codes.flatten().map(|code| code.to_string()).collect();
        assert_eq!(codes, ["engine:source-gone"]);
    }

    let refused = || error(ErrorClass::Rejected, TOO_LARGE);
    let (job, now) = first(1..=4, Some(("write 2", refused()))).await;
    assert_eq!(now, (Partial, Some(false), [4, 3, 0, 1]));
    // This run got nowhere, and the message is still not copied.
    let sign_in = error(ErrorClass::Fatal, "imap:auth-failed");
    fake.fail("source a@old.example.com", 1, sign_in);
    assert_eq!(again(job).await, (Failed, None, [4, 0, 3, 1]));
    assert_eq!(again(job).await, (Completed, Some(true), [4, 1, 3, 0]));
}

/// They are no failures, and they go with the records of the job.
#[tokio::test]
async fn mail_new_16_notes_are_counted_and_change_nothing_else() {
    const DATE: Option<&str> = Some("gmail:date-from-header");
    const LABEL: Option<&str> = Some("gmail:label-replaced");
    let db = db().await;
    let of = |messages: Vec<Message>| Dir {
        verified: Some(1),
        numbers: Some([4, 4, 0]),
        messages,
        ..Dir::default()
    };
    let arrived = vec![
        ("Migrated", 1, LABEL),
        ("Migrated", 1, DATE),
        ("Migrated", 1, None),
        ("Migrated", 0, DATE),
    ];
    let open = vec![("Writing", 1, DATE), ("Failed", 1, MISSING)];
    let mut later = ended("Pending", None, of(arrived.clone()));
    later.started = false;
    let cases = [
        job("Completed", vec![ended("Completed", None, of(arrived))]),
        job("Running", vec![ended("Running", None, of(open)), later]),
    ];
    let jobs = insert(&db, &cases).await;
    let (_, _, found) = results(&db, jobs[0]).await;
    let all = |found: &[(ErrorCode, i64)]| -> Vec<(String, i64)> {
        let all = found.iter().map(|(code, n)| (code.to_string(), *n));
        all.collect()
    };
    let notes = [("gmail:date-from-header", 2), ("gmail:label-replaced", 1)];
    let notes = notes.map(|(code, n)| (code.to_owned(), n));
    assert_eq!(
        (all(&found.notes), all(&found.failures)),
        (notes.to_vec(), vec![])
    );
    assert_eq!(
        (found.matched, found.counts),
        (Some(true), counts([4, 3, 1, 0]))
    );
    let (_, _, running) = results(&db, jobs[1]).await;
    assert_eq!((running.notes.len(), running.failures.len()), (0, 1));

    db.store.delete_data(db.me, jobs[0]).await.unwrap();
    let (_, _, gone) = results(&db, jobs[0]).await;
    assert_eq!((gone.notes.len(), gone.counts), (0, found.counts));
}

/// One mailbox at a time. The second run is cancelled while the first mailbox is copied, and never sees the second.
#[tokio::test]
async fn a_cancelled_run_tells_only_of_the_mailbox_that_it_started() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, INBOX, vec![msg(1), msg(2)]);
    fake.put(B.0, INBOX, (3..=5).map(msg).collect());
    let job = approved(&db, &[A, B]).await;
    run_to_end(&db, &fake, job).await;
    assert_eq!(shown(&db, job).await.2, [5, 5, 0, 0]);

    fake.put(OLD, INBOX, (1..=2).chain([6]).map(msg).collect());
    let write = fake.block("write 6");
    db.store.rerun(db.me, job).await.unwrap();
    let later =
        "update work set run_at = now() + interval '1 hour' where state = 'ready' and mailbox_id =
                     (select id from mailboxes where position = 2)";
    sqlx::query(later).execute(&db.pool).await.unwrap();
    let ends = async {
        write.reached().await;
        db.store.cancel(db.me, job).await.unwrap();
        drop(write);
    };
    let (status, ()) = tokio::join!(run_to_end(&db, &fake, job), ends);
    assert_eq!(status, JobStatus::Cancelled);
    let (_, matched, counts) = shown(&db, job).await;
    assert_eq!((matched, counts), (None, [3, 1, 2, 0]));
    let (_, mailboxes, found) = results(&db, job).await;
    assert_eq!(found.folders.len(), 1);
    assert_eq!(found.folders[0].mailbox, mailboxes[0].id);
}

/// Two workers died: one had not saved its last progress, the other had not begun. The cancel counts for the first only.
#[tokio::test]
async fn a_cancel_after_a_dead_worker_counts_what_was_copied() {
    // `emaigrator run` for another job gives back what blocks its lane. Then no item is leased any more.
    for is_given_back in [false, true] {
        let db = db().await;
        let other = approved(&db, &[A, B]).await;
        let job = approved(&db, &[A, B]).await;
        let claimed = queue::claim(&db.pool, "dead", LEASE, Some(job)).await;
        let mailbox = claimed.unwrap().unwrap().mailbox.unwrap();
        let left = format!(
            "update jobs set run_no = 2 where id = '{job}';
            insert into folders (mailbox_id, source_path, native, dest_path)
            select id, '[\"F\"]', 'n', '[\"F\"]' from mailboxes where job_id = '{job}';
            insert into ledger (mailbox_id, folder_id, identity_key, source_ref, status, run_no, error_code)
            select f.mailbox_id, f.id, k, k, s, r, c from folders f, (values ('1', 'Migrated', 2, null), ('2', 'Migrated', 2, null),
                ('3', 'Migrated', 1, null), ('4', 'Failed', 2, 'graph:413'), ('5', 'Skipped', 2, 'engine:source-gone'),
                ('6', 'Pending', 2, null)) v(k, s, r, c);
            update work set state = 'leased', lease_token = gen_random_uuid(), lease_until = now() - interval '1 s'
            where kind = 'mailbox' and job_id = '{job}';
            update mailboxes set status = 'Running', started_at = now(), total = 6, migrated = 1, skipped = 1 where id = '{mailbox}'"
        );
        let left = sqlx::raw_sql(AssertSqlSafe(left));
        left.execute(&db.pool).await.unwrap();
        if is_given_back {
            assert_eq!(queue::free_lane(&db.pool, other).await.unwrap(), 2);
        }
        db.store.cancel(db.me, job).await.unwrap();
        let now = shown(&db, job).await;
        assert_eq!(now, (JobStatus::Cancelled, None, [5, 2, 1, 1]));
        for row in results(&db, job).await.1 {
            assert_eq!(row.counts.total, if row.id == mailbox { 5 } else { 0 });
        }
        // The cancel leaves the work of other jobs alone.
        let next = queue::claim(&db.pool, "live", LEASE, Some(other)).await;
        assert_eq!(next.unwrap().unwrap().job, other);
    }
}

/// A folder comes before its subfolders, and they come before the next folder.
#[tokio::test]
async fn folders_come_in_the_order_of_a_tree() {
    let db = db().await;
    let pair = ended("Completed", None, Dir::default());
    let id = insert(&db, &[job("Completed", vec![pair.clone(), pair])]).await[0];
    let paths = "delete from folders;
        insert into folders (mailbox_id, source_path, native, dest_path)
        select m.id, p, 'n', p from mailboxes m, unnest(array['[\"B\"]', '[\"A\",\"B\",\"C\"]', '[\"A\"]', '[\"A B\"]',
            '[\"A\",\"C\"]', '[\"A\",\"B\"]']::jsonb[]) p order by m.position desc";
    sqlx::raw_sql(paths).execute(&db.pool).await.unwrap();
    let (_, mailboxes, found) = results(&db, id).await;
    let shown = found.folders.iter();
    let shown: Vec<_> = shown
        .map(|folder| (folder.mailbox, folder.source.segments().join("/")))
        .collect();
    let tree = ["A", "A/B", "A/B/C", "A/C", "A B", "B"];
    let expected = mailboxes
        .iter()
        .flat_map(|mailbox| tree.map(|path| (mailbox.id, path.to_owned())));
    assert_eq!(shown, expected.collect::<Vec<_>>());
}

/// A run that was cancelled before a worker took the mailbox has opened no folder, so it can name no refusal.
#[tokio::test]
async fn a_refusal_of_an_earlier_run_is_not_shown_for_this_one() {
    let (db, fake) = (db().await, Fake::new());
    fake.put(OLD, &["Good"], vec![msg(1)]);
    fake.put(OLD, &["Shared"], vec![msg(2)]);
    let refused = MailError {
        class: ErrorClass::Rejected,
        code: ErrorCode::new("imap:command-no"),
    };
    fake.fail("list_messages Shared", 1, refused);
    let job = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Partial);
    let errors = async || {
        let folders = results(&db, job).await.2.folders;
        let errors = folders.iter().map(|folder| folder.error.is_some());
        errors.collect::<Vec<_>>()
    };
    let none: Vec<bool> = vec![];
    assert_eq!(errors().await, [false, true]);
    assert_eq!(results(&db, job).await.2.matched, None);
    db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(errors().await, none);
    db.store.cancel(db.me, job).await.unwrap();
    assert_eq!(errors().await, none);
}

/// The first run of a job can be a check and repair from a draft, without a scan and an approval.
#[tokio::test]
async fn a_job_that_begins_with_a_check_and_repair_has_results() {
    let (db, fake): (_, Arc<Fake>) = (db().await, Fake::new());
    let job = ready(&db, &[A, B]).await;
    assert_eq!(shown(&db, job).await, (JobStatus::Draft, None, [0; 4]));
    awaiting(&db, job, vec![]).await;
    assert_eq!(results(&db, job).await.2.matched, None);
    db.store
        .set_mode(db.me, job, emaigrator_core::Mode::Reconcile)
        .await
        .unwrap();
    db.store.reconcile(db.me, job).await.unwrap();
    assert_eq!(results(&db, job).await.2.matched, None);
    fake.put(OLD, INBOX, vec![msg(1)]);
    fake.put(B.0, INBOX, vec![msg(2), msg(3)]);
    run_to_end(&db, &fake, job).await;
    let (_, matched, counts) = shown(&db, job).await;
    assert_eq!((matched, counts), (Some(true), [3, 3, 0, 0]));
}
