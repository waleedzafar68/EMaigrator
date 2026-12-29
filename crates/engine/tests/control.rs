#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{sync::Arc, time::Duration};

use common::{
    Db, Log, account, approved, awaiting, credential, db, graph, imap, ready, scope, settings,
    snapshot, tested,
};
use emaigrator_connectors::ConnectionSpec;
use emaigrator_core::{
    Action, AuthMethod, DestId, ErrorCode, Folder, FolderPath, FolderRole, IdentityKey, Issue,
    IssueType, JobStatus, MailboxStatus, Mode, Plan, ProviderId,
    RemediationAction::{
        self, FlattenFolder, MergeFolder, RenameFolder, SanitizeFolderName, SkipMessage,
    },
    ScannedFolder, ScannedMailbox, Severity, Side, SourceRef, allowed_from, analyze,
    resolve_destinations,
};
use emaigrator_engine::{
    Job, LEASE, NewConnection, NoKey, Resolution, Store, StoreError, check_answers,
    control::{self, End, Ended},
    ledger::{self, NewRow, Outcome},
    queue::{self, Leased, Wish},
    secrets::credential_for,
};
use secrecy::ExposeSecret;
use sqlx::AssertSqlSafe;
use time::OffsetDateTime;
use tokio::time::sleep;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const B: (&str, &str) = ("b@old.example.com", "y@new.example.com");
const C: (&str, &str) = ("c@old.example.com", "z@new.example.com");

const NO_CONNECTION: &str = "CONNECTION_NOT_TESTED";
const UNRESOLVED: &str = "UNRESOLVED_ISSUES";
const GAVE_UP: &str = "engine:worker-gave-up";

/// One row as text, `a,b`. A null is an empty place, `-` is no row.
async fn ask(db: &Db, query: &str) -> String {
    let query = format!("select (q.*)::text from ({query}) q");
    let row: Option<String> = sqlx::query_scalar(AssertSqlSafe(query))
        .fetch_optional(&db.pool)
        .await
        .unwrap();
    row.map_or("-".into(), |row| row.trim_matches(['(', ')']).to_owned())
}

async fn sql(db: &Db, statement: &str) -> u64 {
    sqlx::query(AssertSqlSafe(statement.to_owned()))
        .execute(&db.pool)
        .await
        .unwrap()
        .rows_affected()
}

async fn status(db: &Db, job: Uuid) -> JobStatus {
    db.store.job(db.me, job).await.unwrap().status
}

/// The status words of the mailboxes in the order of the pairs.
async fn mailboxes(db: &Db, job: Uuid) -> Vec<MailboxStatus> {
    let all = db.store.mailboxes(db.me, job).await.unwrap();
    all.iter().map(|mailbox| mailbox.status).collect()
}

async fn claim_for(db: &Db, job: Option<Uuid>, lease: Duration) -> Option<Leased> {
    // A claim takes a finish mail first. The runner only completes it, until 06.5 sends it.
    sql(
        db,
        "update work set state = 'done' where kind = 'email' and state = 'ready'",
    )
    .await;
    let claimed = queue::claim(db.store.pool(), "w", lease, job)
        .await
        .unwrap()?;
    // The runner does this right after the claim.
    sqlx::query("update mailboxes set status = 'Running', started_at = now() where id = $1")
        .bind(claimed.mailbox)
        .execute(&db.pool)
        .await
        .unwrap();
    Some(claimed)
}

async fn claim(db: &Db) -> Option<Leased> {
    claim_for(db, None, LEASE).await
}

async fn end(db: &Db, lease: &Leased, end: End<'_>) -> Ended {
    control::end_mailbox(&db.store, lease, end).await.unwrap()
}

fn code(text: &str) -> ErrorCode {
    ErrorCode::new(text)
}

fn closed(mailbox: MailboxStatus, job: Option<JobStatus>) -> Ended {
    Ended::Closed { mailbox, job }
}

/// `count` messages of the folder `Inbox`, which counts as checked. Returns the folder and the rows.
async fn seed(db: &Db, lease: &Leased, count: u32) -> (i64, Vec<i64>) {
    let mut tx = queue::fenced(db.store.pool(), lease)
        .await
        .unwrap()
        .unwrap();
    let mailbox = lease.mailbox.unwrap();
    let path = FolderPath(vec!["Inbox".into()]);
    let folder = Folder {
        path: path.clone(),
        native: "Inbox".into(),
        role: FolderRole::Inbox,
        selectable: true,
        hidden: false,
        count: None,
    };
    let folder = ledger::save_folder(&mut tx, mailbox, &folder, &path)
        .await
        .unwrap()
        .id;
    let rows: Vec<_> = (1..=count)
        .map(|n| {
            let row = NewRow {
                identity: IdentityKey::from_message_id(&format!("<m{n}@example.com>")).unwrap(),
                at: SourceRef(n.to_string()),
                message_id: None,
                size: None,
                date: None,
                subject: None,
            };
            (1, row)
        })
        .collect();
    ledger::seed(&mut tx, mailbox, folder, lease.run_no, &rows)
        .await
        .unwrap();
    let rows = ledger::open_rows(&mut tx, mailbox, folder, 0)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let checked = "update folders set verified_run = $1, verified_at = now() where id = $2";
    let checked = sqlx::query(checked).bind(lease.run_no).bind(folder);
    checked.execute(&db.pool).await.unwrap();
    (folder, rows.iter().map(|row| row.id).collect())
}

async fn migrated(db: &Db, lease: &Leased, row: i64) {
    let mut tx = queue::fenced(db.store.pool(), lease)
        .await
        .unwrap()
        .unwrap();
    let id = DestId(format!("d{row}"));
    let outcome = Outcome::Migrated(&id, None);
    assert!(
        ledger::finish_row(&mut tx, row, lease.run_no, outcome)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
}

async fn failed(db: &Db, lease: &Leased, row: i64) {
    let mut tx = queue::fenced(db.store.pool(), lease)
        .await
        .unwrap()
        .unwrap();
    let code = code("imap:bad-body");
    let outcome = Outcome::Failed(&code);
    assert!(
        ledger::finish_row(&mut tx, row, lease.run_no, outcome)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
}

/// A job of one mailbox in this status, reached through public functions only.
async fn in_status(db: &Db, wanted: JobStatus) -> Uuid {
    use JobStatus as S;
    let (store, me) = (&db.store, db.me);
    if matches!(wanted, S::Draft | S::PreFlight | S::AwaitingApproval) {
        let job = ready(db, &[A]).await;
        match wanted {
            S::PreFlight => drop(store.start_preflight(me, job).await.unwrap()),
            S::AwaitingApproval => awaiting(db, job, vec![]).await,
            _ => {}
        }
        return job;
    }
    let job = approved(db, &[A]).await;
    match wanted {
        S::Paused => drop(store.pause(me, job).await.unwrap()),
        S::Cancelled => drop(store.cancel(me, job).await.unwrap()),
        S::Completed | S::Partial | S::Failed => {
            let lease = claim_for(db, Some(job), LEASE).await.unwrap();
            let fault = code("imap:auth-failed");
            if wanted == S::Partial {
                let (_, rows) = seed(db, &lease, 1).await;
                failed(db, &lease, rows[0]).await;
            }
            let how = match wanted {
                S::Failed => End::Failed(&fault),
                _ => End::Done,
            };
            end(db, &lease, how).await;
        }
        _ => {}
    }
    assert_eq!(status(db, job).await, wanted);
    job
}

fn invalid<T>(result: Result<T, StoreError>, expected: JobStatus) {
    match result {
        Err(StoreError::InvalidState(status)) => assert_eq!(status, expected),
        Err(error) => panic!("{error}, not InvalidState({expected:?})"),
        Ok(_) => panic!("allowed, not InvalidState({expected:?})"),
    }
}

fn not_ready<T>(result: Result<T, StoreError>, expected: &str) {
    match result {
        Err(StoreError::NotReady(code)) => assert_eq!(code, expected),
        Err(error) => panic!("{error}, not {expected}"),
        Ok(_) => panic!("allowed, not {expected}"),
    }
}

/// An issue of the first mailbox of the job. Each test gives its own id.
async fn issue(
    db: &Db,
    job: Uuid,
    id: &str,
    issue_type: IssueType,
    path: &[&str],
    options: &[RemediationAction],
) -> Issue {
    let mailbox = db.store.mailboxes(db.me, job).await.unwrap()[0].id;
    question(mailbox, id, issue_type, path, options)
}

fn question(
    mailbox_id: Uuid,
    id: &str,
    issue_type: IssueType,
    path: &[&str],
    options: &[RemediationAction],
) -> Issue {
    Issue {
        id: id.into(),
        issue_type,
        severity: Severity::Warning,
        mailbox_id,
        path: FolderPath(path.iter().map(|&name| name.to_owned()).collect()),
        count: None,
        recommended_action: options[0],
        options: options.to_vec(),
        description: String::new(),
    }
}

fn answer(id: &str, action: RemediationAction) -> Resolution {
    Resolution {
        issue_id: id.into(),
        action,
        new_name: None,
    }
}

fn rename(id: &str, name: &str) -> Resolution {
    Resolution {
        new_name: Some(name.into()),
        ..answer(id, RenameFolder)
    }
}

/// Every stored fix: path, action and new name.
async fn fixes(db: &Db, job: Uuid) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "select source_path::text, action, new_name from folder_fixes
         where mailbox_id in (select id from mailboxes where job_id = $1) order by 1, 2",
    )
    .bind(job)
    .fetch_all(&db.pool)
    .await
    .unwrap()
}

fn fix(path: &str, action: &str, name: Option<&str>) -> (String, String, Option<String>) {
    (path.into(), action.into(), name.map(Into::into))
}

/// Finished job of one mailbox after `reconcile` or `rerun` on it.
async fn finish(db: &Db, job: Uuid, how: End<'_>) -> Ended {
    let lease = claim_for(db, Some(job), LEASE).await.unwrap();
    end(db, &lease, how).await
}

const OPEN_WORK: &str =
    "select count(*) from work where kind <> 'email' and state in ('ready', 'held', 'leased')";
const WISH: &str = "select status, desired_state from jobs";

#[tokio::test]
async fn g12_pause_resume_and_cancel_are_stored_in_the_job_row() {
    let db = db().await;
    let job = approved(&db, &[A]).await;
    let paused = db.store.pause(db.me, job).await.unwrap();
    assert_eq!(paused.status, JobStatus::Paused);
    assert_eq!(ask(&db, WISH).await, "Paused,pause");
    let item = "select state from work where kind = 'mailbox'";
    assert_eq!(ask(&db, item).await, "held");
    let resumed = db.store.resume(db.me, job).await.unwrap();
    assert_eq!(
        (resumed.status, resumed.cancelling),
        (JobStatus::Running, false)
    );
    assert_eq!(ask(&db, WISH).await, "Running,run");

    let lease = claim(&db).await.unwrap();
    let cancelled = db.store.cancel(db.me, job).await.unwrap();
    assert_eq!(
        (cancelled.status, cancelled.cancelling),
        (JobStatus::Running, true)
    );
    assert_eq!(ask(&db, WISH).await, "Running,cancel");
    let heard = queue::heartbeat(db.store.pool(), &lease, LEASE).await;
    assert_eq!(heard.unwrap(), Some(Wish::Cancel));
}

#[tokio::test]
async fn g16_resume_makes_held_work_claimable_again() {
    let db = db().await;
    let job = approved(&db, &[A]).await;
    let lease = claim(&db).await.unwrap();
    let (_, rows) = seed(&db, &lease, 3).await;
    migrated(&db, &lease, rows[0]).await;
    let mut tx = queue::fenced(db.store.pool(), &lease)
        .await
        .unwrap()
        .unwrap();
    ledger::mailbox_listed(&mut tx, lease.mailbox.unwrap(), 1)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    db.store.pause(db.me, job).await.unwrap();
    assert_eq!(end(&db, &lease, End::GiveBack).await, Ended::Held);
    assert!(claim(&db).await.is_none());
    db.store.resume(db.me, job).await.unwrap();
    assert_eq!(claim(&db).await.unwrap().id, lease.id);
    let rows = "select count(*) filter (where status = 'Migrated'), count(*) filter (where status = 'Pending'), count(*) from ledger";
    assert_eq!(ask(&db, rows).await, "1,2,3");
    let listed = "select enumerated_run, total, migrated from mailboxes";
    assert_eq!(ask(&db, listed).await, "1,3,1");
}

#[tokio::test]
async fn g18_approved_fixes_are_stored_per_folder() {
    use IssueType as T;
    let db = db().await;
    let job = ready(&db, &[A]).await;
    let both = [SanitizeFolderName, RenameFolder];
    let i1 = issue(&db, job, "i1", T::IllegalFolderName, &["A:B"], &both).await;
    let deep = ["P", "Q", "R"];
    let i2 = issue(&db, job, "i2", T::FolderTooDeep, &deep, &[FlattenFolder]).await;
    awaiting(&db, job, vec![i1, i2]).await;
    let answers = vec![
        answer("i1", SanitizeFolderName),
        answer("i2", FlattenFolder),
    ];
    let running = db.store.approve(db.me, job, 1, answers).await.unwrap();
    assert_eq!(
        (running.status, running.wizard_step),
        (JobStatus::Running, 5)
    );
    assert_eq!(
        fixes(&db, job).await,
        [
            fix(r#"["A:B"]"#, "SanitizeFolderName", None),
            fix(r#"["P", "Q", "R"]"#, "FlattenFolder", None),
        ]
    );

    let job = ready(&db, &[A]).await;
    let path = ["Archive", "a:b"];
    let i1 = issue(&db, job, "i1", T::IllegalFolderName, &path, &both).await;
    let i2 = issue(&db, job, "i2", T::ReservedFolderName, &path, &both).await;
    // Says nothing about the folder, so it is not stored.
    let i3 = issue(&db, job, "i3", T::MessageTooLarge, &path, &[SkipMessage]).await;
    awaiting(&db, job, vec![i1, i2, i3]).await;
    let answers = vec![
        answer("i1", SanitizeFolderName),
        answer("i2", SanitizeFolderName),
        answer("i3", SkipMessage),
    ];
    let running = db.store.approve(db.me, job, 1, answers).await.unwrap();
    assert_eq!(running.status, JobStatus::Running);
    assert_eq!(
        fixes(&db, job).await,
        [fix(r#"["Archive", "a:b"]"#, "SanitizeFolderName", None)]
    );
}

#[tokio::test]
async fn g36_rerun_needs_a_finished_job_and_resets_its_mailboxes() {
    let db = db().await;
    let draft = ready(&db, &[A]).await;
    invalid(db.store.rerun(db.me, draft).await, JobStatus::Draft);

    let job = in_status(&db, JobStatus::Partial).await;
    let again = db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(
        (again.status, again.run_no, again.mode, again.finished_at),
        (JobStatus::Running, 2, Mode::Migrate, None)
    );
    assert_eq!(mailboxes(&db, job).await, [MailboxStatus::Pending]);
    let lease = claim(&db).await.unwrap();
    assert_eq!((lease.job, lease.run_no), (job, 2));
    assert!(claim(&db).await.is_none());
}

#[tokio::test]
async fn a_rerun_after_an_unfinished_reconcile_is_a_reconcile() {
    let db = db().await;
    let fault = code("imap:auth-failed");
    let again = async |job| {
        let job: Job = db.store.rerun(db.me, job).await.unwrap();
        (job.status, job.run_no, job.mode)
    };

    let job = ready(&db, &[A]).await;
    let first = db.store.reconcile(db.me, job).await.unwrap();
    assert_eq!((first.status, first.run_no), (JobStatus::Running, 1));
    assert_eq!(first.mode, Mode::Reconcile);
    finish(&db, job, End::Failed(&fault)).await;
    assert_eq!(again(job).await, (JobStatus::Running, 2, Mode::Reconcile));

    // Run 2 ends Partial.
    let lease = claim(&db).await.unwrap();
    let (_, rows) = seed(&db, &lease, 1).await;
    failed(&db, &lease, rows[0]).await;
    end(&db, &lease, End::Done).await;
    assert_eq!(status(&db, job).await, JobStatus::Partial);
    assert_eq!(again(job).await, (JobStatus::Running, 3, Mode::Reconcile));

    // Run 3 is cancelled while it runs.
    let lease = claim(&db).await.unwrap();
    db.store.cancel(db.me, job).await.unwrap();
    end(&db, &lease, End::GiveBack).await;
    assert_eq!(status(&db, job).await, JobStatus::Cancelled);
    assert_eq!(again(job).await, (JobStatus::Running, 4, Mode::Reconcile));

    // Run 4 lists again and finds the message, and ends Completed.
    let lease = claim(&db).await.unwrap();
    let (_, rows) = seed(&db, &lease, 1).await;
    migrated(&db, &lease, rows[0]).await;
    end(&db, &lease, End::Done).await;
    assert_eq!(status(&db, job).await, JobStatus::Completed);
    assert_eq!(again(job).await, (JobStatus::Running, 5, Mode::Migrate));
}

#[tokio::test]
async fn g61_discard_of_a_running_job_cancels_the_work() {
    let db = db().await;
    let job = approved(&db, &[A, B]).await;
    let lease = claim(&db).await.unwrap();
    db.store.discard(db.me, job).await.unwrap();
    assert_eq!(status(&db, job).await, JobStatus::Running);
    let heard = queue::heartbeat(db.store.pool(), &lease, LEASE).await;
    assert_eq!(heard.unwrap(), Some(Wish::Cancel));
    let mut all = mailboxes(&db, job).await;
    all.sort_by_key(|status| format!("{status:?}"));
    assert_eq!(all, [MailboxStatus::Cancelled, MailboxStatus::Running]);

    end(&db, &lease, End::GiveBack).await;
    assert_eq!(status(&db, job).await, JobStatus::Cancelled);

    let job = in_status(&db, JobStatus::Completed).await;
    let before = snapshot(&db).await;
    invalid(db.store.discard(db.me, job).await, JobStatus::Completed);
    assert_eq!(snapshot(&db).await, before);
}

/// The 14 functions that depend on the status.
const FUNCTIONS: [(&str, Action); 14] = [
    ("set_providers", Action::Edit),
    ("set_mode", Action::Edit),
    ("set_connection", Action::Edit),
    ("save_test", Action::Edit),
    ("set_scope", Action::Edit),
    ("start_preflight", Action::StartPreflight),
    ("approve", Action::Approve),
    ("pause", Action::Pause),
    ("resume", Action::Resume),
    ("cancel", Action::Cancel),
    ("rerun", Action::Rerun),
    ("reconcile", Action::Reconcile),
    ("renew_secret", Action::RenewSecret),
    ("discard", Action::Discard),
];

async fn call(db: &Db, function: &str, job: Uuid) -> Result<(), StoreError> {
    let (store, me) = (&db.store, db.me);
    let changed = match function {
        "set_providers" => {
            let (from, to) = (ProviderId::Imap, ProviderId::Gmail);
            store.set_providers(me, job, from, to).await
        }
        "set_mode" => store.set_mode(me, job, Mode::Reconcile).await,
        "set_connection" => store.set_connection(me, job, imap(A.0)).await,
        "save_test" => {
            let connection = imap(A.0);
            let tried = (&connection.spec, credential(db, job, &connection).await);
            let saved = store.save_test(me, job, Side::From, tried, Ok(())).await;
            return saved.map(|stored| assert!(stored));
        }
        "set_scope" => store.set_scope(me, job, scope(&[A])).await,
        "start_preflight" => store.start_preflight(me, job).await,
        "approve" => store.approve(me, job, 1, vec![]).await,
        "pause" => store.pause(me, job).await,
        "resume" => store.resume(me, job).await,
        "cancel" => store.cancel(me, job).await,
        "rerun" => store.rerun(me, job).await,
        "reconcile" => store.reconcile(me, job).await,
        "renew_secret" => {
            let secret = "new".into();
            return store.renew_secret(me, job, Side::To, None, secret).await;
        }
        "discard" => return store.discard(me, job).await,
        other => panic!("{other}"),
    };
    changed.map(|_| ())
}

#[tokio::test]
async fn g62_every_action_is_refused_outside_its_states() {
    use JobStatus as S;
    let db = db().await;
    let mut refused = 0;
    for status in [
        S::Draft,
        S::PreFlight,
        S::AwaitingApproval,
        S::Running,
        S::Paused,
        S::Completed,
        S::Partial,
        S::Failed,
        S::Cancelled,
    ] {
        let mut job = in_status(&db, status).await;
        for (function, action) in FUNCTIONS {
            let before = snapshot(&db).await;
            let result = call(&db, function, job).await;
            let second_scan = function == "start_preflight" && status == S::PreFlight;
            if allowed_from(action).contains(&status) || second_scan {
                assert!(result.is_ok(), "{function} from {status:?}: {result:?}");
                let same = snapshot(&db).await == before;
                assert_eq!(same, second_scan, "{function} from {status:?}");
                // Its item must not be in the way of the next job.
                sql(&db, "delete from jobs").await;
                job = in_status(&db, status).await;
            } else {
                invalid(result, status);
                assert_eq!(snapshot(&db).await, before, "{function} from {status:?}");
                refused += 1;
            }
        }
        sql(&db, "delete from jobs").await;
    }
    assert_eq!(refused, 88);
}

#[tokio::test]
async fn core_new_4_discarding_a_draft_leaves_nothing() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    db.store.discard(db.me, job).await.unwrap();
    for table in [
        "jobs",
        "mailboxes",
        "connections",
        "credentials",
        "folder_fixes",
        "work",
    ] {
        let rows = ask(&db, &format!("select count(*) from {table}")).await;
        assert_eq!(rows, "0", "{table}");
    }
}

#[tokio::test]
async fn core_new_19_rerun_resets_every_mailbox() {
    use MailboxStatus as M;
    let db = db().await;
    let job = approved(&db, &[A, B, C]).await;
    let fault = code("imap:auth-failed");
    for wanted in [M::Completed, M::Partial, M::Failed] {
        let lease = claim(&db).await.unwrap();
        let (_, rows) = seed(&db, &lease, 2).await;
        migrated(&db, &lease, rows[0]).await;
        let how = match wanted {
            M::Completed => {
                migrated(&db, &lease, rows[1]).await;
                End::Done
            }
            M::Partial => {
                failed(&db, &lease, rows[1]).await;
                End::Done
            }
            _ => End::Failed(&fault),
        };
        let job = (wanted == M::Failed).then_some(JobStatus::Partial);
        assert_eq!(end(&db, &lease, how).await, closed(wanted, job));
    }
    let counts = "select string_agg(concat_ws(' ', total, migrated, skipped, failed, error_code), ' / ' order by status) from mailboxes";
    // Completed, Failed with one open row, Partial.
    assert_eq!(
        ask(&db, counts).await,
        r#""2 2 0 0 / 2 1 0 0 imap:auth-failed / 2 1 0 1""#
    );

    db.store.rerun(db.me, job).await.unwrap();
    for mailbox in db.store.mailboxes(db.me, job).await.unwrap() {
        assert_eq!(mailbox.status, M::Pending);
        assert_eq!(mailbox.counts, emaigrator_engine::Counts::default());
        assert_eq!((mailbox.started_at, mailbox.finished_at), (None, None));
        assert_eq!(mailbox.error_code, None);
    }
    let ready = "select count(*) from work where state = 'ready' and run_no = 2";
    assert_eq!(ask(&db, ready).await, "3");
}

#[tokio::test]
async fn wrk_new_6_resume_on_a_finished_job_is_refused() {
    let db = db().await;
    let job = in_status(&db, JobStatus::Completed).await;
    invalid(db.store.resume(db.me, job).await, JobStatus::Completed);
    assert_eq!(status(&db, job).await, JobStatus::Completed);
    assert_eq!(ask(&db, OPEN_WORK).await, "0");
}

#[tokio::test]
async fn wrk_new_7_cancel_closes_idle_mailboxes_and_allows_a_later_run() {
    use MailboxStatus as M;
    let db = db().await;
    let job = approved(&db, &[A, B, C]).await;
    let lease = claim(&db).await.unwrap();
    db.store.cancel(db.me, job).await.unwrap();
    let all = db.store.mailboxes(db.me, job).await.unwrap();
    for mailbox in &all {
        let running = Some(mailbox.id) == lease.mailbox;
        let expected = if running { M::Running } else { M::Cancelled };
        assert_eq!(mailbox.status, expected);
        assert_eq!(mailbox.finished_at.is_none(), running);
    }
    assert_eq!(status(&db, job).await, JobStatus::Running);

    let ended = end(&db, &lease, End::GiveBack).await;
    assert_eq!(ended, closed(M::Cancelled, Some(JobStatus::Cancelled)));
    let done = db.store.job(db.me, job).await.unwrap();
    assert!(done.finished_at.is_some() && !done.cancelling);

    db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(ask(&db, WISH).await, "Running,run");
    for _ in 0..3 {
        claim(&db).await.unwrap();
    }
}

#[tokio::test]
async fn wrk_new_8_paused_job_stays_paused_until_resume() {
    use MailboxStatus as M;
    let db = db().await;
    let job = approved(&db, &[A]).await;
    let lease = claim(&db).await.unwrap();
    let (_, rows) = seed(&db, &lease, 1).await;
    migrated(&db, &lease, rows[0]).await;
    db.store.pause(db.me, job).await.unwrap();
    assert_eq!(end(&db, &lease, End::Done).await, Ended::Held);
    assert_eq!(status(&db, job).await, JobStatus::Paused);
    assert_eq!(mailboxes(&db, job).await, [M::Running]);
    db.store.resume(db.me, job).await.unwrap();
    let lease = claim(&db).await.unwrap();
    let ended = end(&db, &lease, End::Done).await;
    assert_eq!(ended, closed(M::Completed, Some(JobStatus::Completed)));

    let job = approved(&db, &[B]).await;
    sql(&db, "update work set max_attempts = 1").await;
    claim_for(&db, Some(job), Duration::from_millis(1))
        .await
        .unwrap();
    db.store.pause(db.me, job).await.unwrap();
    sleep(Duration::from_millis(20)).await;
    assert_eq!(queue::bury(db.store.pool()).await.unwrap(), 1);
    control::fail_dead(&db.store).await.unwrap();
    let mailbox = &db.store.mailboxes(db.me, job).await.unwrap()[0];
    assert_eq!(mailbox.status, M::Failed);
    assert_eq!(mailbox.error_code, Some(code(GAVE_UP)));
    assert_eq!(status(&db, job).await, JobStatus::Paused);
    let resumed = db.store.resume(db.me, job).await.unwrap();
    assert_eq!(resumed.status, JobStatus::Failed);
    assert!(resumed.finished_at.is_some());
}

#[tokio::test]
async fn wrk_new_13_approve_and_queue_are_one_transaction() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let options = [SanitizeFolderName];
    let i1 = issue(
        &db,
        job,
        "i1",
        IssueType::IllegalFolderName,
        &["A:B"],
        &options,
    )
    .await;
    awaiting(&db, job, vec![i1]).await;
    sql(
        &db,
        "insert into work (id, kind, lane, job_id, mailbox_id, run_no, max_attempts)
         select gen_random_uuid(), 'mailbox', 'other', job_id, id, 1, 300 from mailboxes order by position desc limit 1",
    )
    .await;
    let before = snapshot(&db).await;
    let answers = vec![answer("i1", SanitizeFolderName)];
    let broken = db.store.approve(db.me, job, 1, answers.clone()).await;
    assert!(matches!(broken, Err(StoreError::Database(_))));
    assert_eq!(snapshot(&db).await, before);
    let row = "select status, run_no from jobs";
    assert_eq!(ask(&db, row).await, "AwaitingApproval,0");
    assert_eq!(fixes(&db, job).await, []);

    sql(&db, "delete from work where lane = 'other'").await;
    let running = db.store.approve(db.me, job, 1, answers).await.unwrap();
    assert_eq!((running.status, running.run_no), (JobStatus::Running, 1));
    assert_eq!(ask(&db, OPEN_WORK).await, "2");
}

#[tokio::test]
async fn api_new_1_resume_on_a_draft_does_not_start_it() {
    let db = db().await;
    for wanted in [JobStatus::Draft, JobStatus::AwaitingApproval] {
        let job = in_status(&db, wanted).await;
        invalid(db.store.resume(db.me, job).await, wanted);
        assert_eq!(status(&db, job).await, wanted);
        assert_eq!(ask(&db, OPEN_WORK).await, "0");
    }
    let job = in_status(&db, JobStatus::Completed).await;
    invalid(db.store.cancel(db.me, job).await, JobStatus::Completed);
    assert_eq!(status(&db, job).await, JobStatus::Completed);
}

/// `finish_preflight` in a transaction of its own.
async fn scanned(db: &Db, job: Uuid, number: i32, result: Result<&Plan, &ErrorCode>) -> bool {
    let mut tx = db.store.pool().begin().await.unwrap();
    let current = control::finish_preflight(&mut tx, job, number, result)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    current
}

#[tokio::test]
async fn api_new_5_a_scan_that_ends_after_a_cancel_changes_nothing() {
    let db = db().await;
    let plan = Plan::default();
    let fault = code("imap:auth-failed");
    let job = in_status(&db, JobStatus::PreFlight).await;
    db.store.cancel(db.me, job).await.unwrap();
    let before = snapshot(&db).await;
    assert!(!scanned(&db, job, 1, Ok(&plan)).await);
    assert!(!scanned(&db, job, 1, Err(&fault)).await);
    assert_eq!(snapshot(&db).await, before);
    let row = "select status, plan is null, preflight_no from jobs";
    assert_eq!(ask(&db, row).await, "Cancelled,t,1");

    let job = in_status(&db, JobStatus::PreFlight).await;
    let before = snapshot(&db).await;
    assert!(!scanned(&db, job, 0, Ok(&plan)).await);
    assert!(!scanned(&db, job, 0, Err(&fault)).await);
    assert_eq!(snapshot(&db).await, before);
    // The scan that is still current: back to Draft with the code.
    assert!(scanned(&db, job, 1, Err(&fault)).await);
    let draft = db.store.job(db.me, job).await.unwrap();
    assert_eq!(draft.status, JobStatus::Draft);
    assert_eq!(draft.error_code, Some(fault));
}

/// The rows of one side, with the secret.
async fn side(db: &Db, side: &str) -> String {
    let connection = format!("select to_jsonb(c) from connections c where side = '{side}'");
    let secrets = format!(
        "select jsonb_agg(to_jsonb(c) order by id) from credentials c where side = '{side}'"
    );
    ask(db, &connection).await + &ask(db, &secrets).await
}

#[tokio::test]
async fn api_new_9_new_provider_drops_the_old_connection() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let (from, to) = (side(&db, "from").await, side(&db, "to").await);
    assert!(from.len() > 2 && to.len() > 2);
    let (imap, graph, gmail) = (ProviderId::Imap, ProviderId::Graph, ProviderId::Gmail);
    db.store
        .set_providers(db.me, job, imap, graph)
        .await
        .unwrap();
    assert_eq!(side(&db, "to").await, to);
    let changed = db.store.set_providers(db.me, job, imap, gmail).await;
    assert_eq!(changed.unwrap().to, Some(gmail));
    assert_eq!(side(&db, "from").await, from);
    assert_eq!(side(&db, "to").await, "-");
    // The other side, with the passwords of its pairs.
    db.store
        .set_providers(db.me, job, graph, gmail)
        .await
        .unwrap();
    assert_eq!(side(&db, "from").await, "-");
}

#[tokio::test]
async fn api_new_11_job_with_only_failed_mailboxes_is_failed() {
    use MailboxStatus as M;
    let db = db().await;
    let fault = code("imap:auth-failed");
    approved(&db, &[A, B]).await;
    let lease = claim(&db).await.unwrap();
    let ended = end(&db, &lease, End::Failed(&fault)).await;
    assert_eq!(ended, closed(M::Failed, None));
    let lease = claim(&db).await.unwrap();
    let ended = end(&db, &lease, End::Failed(&fault)).await;
    assert_eq!(ended, closed(M::Failed, Some(JobStatus::Failed)));

    approved(&db, &[A, B]).await;
    let lease = claim(&db).await.unwrap();
    end(&db, &lease, End::Failed(&fault)).await;
    let lease = claim(&db).await.unwrap();
    let ended = end(&db, &lease, End::Done).await;
    assert_eq!(ended, closed(M::Completed, Some(JobStatus::Partial)));
}

/// The tables with a row that contains this text.
async fn tables_with(db: &Db, text: &str) -> Vec<String> {
    let tables: Vec<String> =
        sqlx::query_scalar("select tablename::text from pg_tables where schemaname = 'public'")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    let mut found = Vec::new();
    for table in tables {
        let rows =
            format!("select count(*) from {table} t where position('{text}' in t::text) > 0");
        if ask(db, &rows).await != "0" {
            found.push(table);
        }
    }
    found.sort();
    found
}

#[tokio::test]
async fn api_new_12_discard_removes_secrets_and_addresses() {
    let db = db().await;
    let canary = "canary-0312@old.example.com";
    let job = ready(&db, &[(canary, A.1)]).await;
    for secret in ["one", "two"] {
        let connection = NewConnection {
            secret: Some(secret.into()),
            ..imap(canary)
        };
        db.store
            .set_connection(db.me, job, connection)
            .await
            .unwrap();
    }
    assert_eq!(ask(&db, "select count(*) from credentials").await, "2");
    let found = tables_with(&db, "canary-0312").await;
    assert_eq!(found, ["connections", "mailboxes"]);
    db.store.discard(db.me, job).await.unwrap();
    assert_eq!(ask(&db, "select count(*) from credentials").await, "0");
    assert_eq!(tables_with(&db, "canary-0312").await, [""; 0]);
}

#[tokio::test]
async fn api_new_19_two_folders_of_one_issue_type_get_different_fixes() {
    let db = db().await;
    let job = ready(&db, &[A]).await;
    let illegal = IssueType::IllegalFolderName;
    let both = [SanitizeFolderName, RenameFolder];
    let i1 = issue(&db, job, "i1", illegal, &["A:B"], &both).await;
    let i2 = issue(&db, job, "i2", illegal, &["C*D"], &both).await;
    awaiting(&db, job, vec![i1, i2]).await;
    let answers = vec![answer("i1", SanitizeFolderName), rename("i2", "C and D")];
    db.store.approve(db.me, job, 1, answers).await.unwrap();
    assert_eq!(
        fixes(&db, job).await,
        [
            fix(r#"["A:B"]"#, "SanitizeFolderName", None),
            fix(r#"["C*D"]"#, "RenameFolder", Some("C and D")),
        ]
    );
}

#[tokio::test]
async fn api_new_20_action_outside_the_options_is_refused() {
    let db = db().await;
    let job = ready(&db, &[A]).await;
    let mailbox = db.store.mailboxes(db.me, job).await.unwrap()[0].id;
    let options = [FlattenFolder, RenameFolder];
    let ask_about =
        |id: &str, path: &str| question(mailbox, id, IssueType::FolderTooDeep, &[path], &options);
    let mut note = ask_about("i4", "D");
    note.options.clear();
    // i1 and i3 are one folder, i4 asks nothing.
    let issues = vec![
        ask_about("i1", "A"),
        ask_about("i2", "B"),
        ask_about("i3", "A"),
        note,
    ];
    awaiting(&db, job, issues.clone()).await;
    let plan = Plan {
        issues,
        ..Plan::default()
    };
    let flat = |id| answer(id, FlattenFolder);
    let rest = || vec![flat("i2"), flat("i3")];
    let with = |first: Resolution| [vec![first], rest()].concat();
    let before = snapshot(&db).await;
    let cases: [(Vec<Resolution>, &[&str], &[&str]); 12] = [
        (with(answer("i1", SanitizeFolderName)), &["i1"], &[]),
        (rest(), &[], &["i1"]),
        (vec![], &[], &["i1", "i2", "i3"]),
        ([with(flat("i1")), vec![flat("i9")]].concat(), &["i9"], &[]),
        ([with(flat("i1")), vec![flat("i4")]].concat(), &["i4"], &[]),
        ([with(flat("i1")), vec![flat("i1")]].concat(), &["i1"], &[]),
        (with(answer("i1", RenameFolder)), &["i1"], &[]),
        (with(rename("i1", "  ")), &["i1"], &[]),
        (with(rename("i1", "a:b")), &["i1"], &[]),
        (with(rename("i1", "a\0b")), &["i1"], &[]),
        // Two folders, one name.
        (
            vec![rename("i1", "New"), rename("i2", "new"), flat("i3")],
            &["i2"],
            &[],
        ),
        // One folder, two names.
        (
            vec![rename("i1", "New"), flat("i2"), rename("i3", "Other")],
            &["i3"],
            &[],
        ),
    ];
    for (answers, wrong, missing) in cases {
        let bad = check_answers(ProviderId::Graph, &plan, &answers).unwrap_err();
        let named: Vec<_> = bad.wrong.keys().map(String::as_str).collect();
        assert_eq!(named, wrong, "{answers:?}");
        assert!(bad.wrong.values().all(|text| !text.is_empty()));
        assert_eq!(bad.missing, missing, "{answers:?}");
        not_ready(db.store.approve(db.me, job, 1, answers).await, UNRESOLVED);
        assert_eq!(snapshot(&db).await, before);
    }
    let nameless = check_answers(ProviderId::Graph, &plan, &with(rename("i1", "  ")));
    let text = &nameless.unwrap_err().wrong["i1"];
    assert_eq!(text, "This folder needs a new name.");
    assert!(!parses::<RemediationAction>("99") && parses::<RemediationAction>("SkipMessage"));
    assert!(!parses::<AuthMethod>("99") && parses::<AuthMethod>("ImapBasic"));

    // The same name twice for one folder is one answer.
    let answers = vec![rename("i1", " New "), flat("i2"), rename("i3", "New")];
    db.store.approve(db.me, job, 1, answers).await.unwrap();
    let stored = fixes(&db, job).await;
    assert_eq!(stored[0], fix(r#"["A"]"#, "RenameFolder", Some("New")));
    assert_eq!(stored.len(), 2);
}

fn parses<T: serde::de::DeserializeOwned>(word: &str) -> bool {
    use serde::de::{IntoDeserializer, value::Error};
    let word: serde::de::value::StrDeserializer<'_, Error> = word.into_deserializer();
    T::deserialize(word).is_ok()
}

/// The password that opens the source connection.
async fn password(db: &Db, job: Uuid, connection: &NewConnection) -> String {
    let method = (&connection.spec, connection.auth);
    let (_, secret) = credential_for(&db.store, db.tenant, job, Side::From, method, None)
        .await
        .unwrap();
    secret.expose_secret().to_owned()
}

/// `imap` with another port, or another host.
fn moved(own: &str, to_host: Option<&str>, to_port: u16, secret: Option<&str>) -> NewConnection {
    let mut connection = imap(own);
    if let ConnectionSpec::Imap { host, port, .. } = &mut connection.spec {
        *port = to_port;
        if let Some(to_host) = to_host {
            to_host.clone_into(host);
        }
    }
    connection.secret = secret.map(Into::into);
    connection
}

#[tokio::test]
async fn an_edit_clears_what_it_must_and_nothing_else() {
    let db = db().await;
    let (store, me) = (&db.store, db.me);
    let result = "select test_ok, tested_at is not null from connections where side = 'from'";
    let job = ready(&db, &[A, B]).await;
    awaiting(&db, job, vec![]).await;
    sql(
        &db,
        "insert into folder_fixes (mailbox_id, source_path, action)
         select id, '[\"A\"]', 'MergeFolder' from mailboxes",
    )
    .await;
    let draft = store.set_mode(me, job, Mode::Reconcile).await.unwrap();
    assert_eq!(
        (draft.status, draft.mode),
        (JobStatus::Draft, Mode::Reconcile)
    );
    assert!(draft.plan.is_none());
    assert_eq!(draft.wizard_step, 4);
    assert_eq!(fixes(&db, job).await, []);

    // The same connection, no secret.
    store
        .set_connection(me, job, moved(A.0, None, 993, None))
        .await
        .unwrap();
    assert_eq!(ask(&db, result).await, "t,t");
    // Another port.
    let other_port = moved(A.0, None, 143, None);
    store
        .set_connection(me, job, other_port.clone())
        .await
        .unwrap();
    assert_eq!(ask(&db, result).await, ",f");
    assert_eq!(
        password(&db, job, &other_port).await,
        "pw-a@old.example.com"
    );
    // The same connection with a new secret was not tested either.
    assert!(tested(&db, job, &other_port, Ok(())).await);
    let new_secret = moved(A.0, None, 143, Some("new"));
    store
        .set_connection(me, job, new_secret.clone())
        .await
        .unwrap();
    assert_eq!(ask(&db, result).await, ",f");
    assert_eq!(password(&db, job, &new_secret).await, "new");

    // Another host.
    let before = snapshot(&db).await;
    let host = Some("imap.other.example.com");
    let refused = store
        .set_connection(me, job, moved(A.0, host, 143, None))
        .await;
    not_ready(refused, "VALIDATION_FAILED");
    // The provider of the other side.
    let wrong_side = NewConnection {
        side: Side::From,
        ..graph()
    };
    not_ready(
        store.set_connection(me, job, wrong_side).await,
        "VALIDATION_FAILED",
    );
    assert_eq!(snapshot(&db).await, before);
    assert_eq!(store.missing_secrets(me, job).await.unwrap(), []);
    let other_host = moved(A.0, host, 143, Some("other"));
    store
        .set_connection(me, job, other_host.clone())
        .await
        .unwrap();
    assert_eq!(password(&db, job, &other_host).await, "other");
    let missing = store.missing_secrets(me, job).await.unwrap();
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].mailbox, Some(account(B.0)));

    let now = OffsetDateTime::now_utc();
    let near = |date: OffsetDateTime, days: i64| {
        (date - now - time::Duration::days(days)).abs() < time::Duration::MINUTE
    };
    for (asked, stored) in [(30, 14), (1, 1)] {
        let mut kept = scope(&[A, B]);
        kept.typed_for = Some((other_host.spec.clone(), other_host.auth));
        kept.keep_secrets_until = Some(now + time::Duration::days(asked));
        let job = store.set_scope(me, job, kept).await.unwrap();
        assert!(near(job.keep_secrets_until.unwrap(), stored));
    }
    let mut no_date = scope(&[A, B]);
    no_date.typed_for = Some((other_host.spec, other_host.auth));
    no_date.keep_secrets_until = None;
    let job = store.set_scope(me, job, no_date).await.unwrap();
    assert_eq!(job.keep_secrets_until, None);
}

#[tokio::test]
async fn cancel_wins_over_pause_and_resume() {
    let db = db().await;
    let first = approved(&db, &[A, B]).await;
    let one = claim(&db).await.unwrap();
    db.store.cancel(db.me, first).await.unwrap();
    let before = snapshot(&db).await;
    invalid(db.store.pause(db.me, first).await, JobStatus::Running);
    assert_eq!(snapshot(&db).await, before);
    assert_eq!(ask(&db, WISH).await, "Running,cancel");

    let second = approved(&db, &[C]).await;
    let two = claim(&db).await.unwrap();
    db.store.pause(db.me, second).await.unwrap();
    db.store.cancel(db.me, second).await.unwrap();
    let before = snapshot(&db).await;
    invalid(db.store.resume(db.me, second).await, JobStatus::Paused);
    assert_eq!(snapshot(&db).await, before);

    for (job, lease) in [(first, one), (second, two)] {
        end(&db, &lease, End::GiveBack).await;
        assert_eq!(status(&db, job).await, JobStatus::Cancelled);
    }
}

#[tokio::test]
async fn cancel_before_approval_closes_everything_at_once() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let mut no_date = scope(&[A, B]);
    no_date.keep_secrets_until = None;
    db.store.set_scope(db.me, job, no_date).await.unwrap();
    db.store.start_preflight(db.me, job).await.unwrap();
    let cancelled = db.store.cancel(db.me, job).await.unwrap();
    assert_eq!(cancelled.status, JobStatus::Cancelled);
    assert!(cancelled.finished_at.is_some());
    assert_eq!(mailboxes(&db, job).await, [MailboxStatus::Cancelled; 2]);
    assert_eq!(ask(&db, "select count(*) from credentials").await, "0");
    assert_eq!(ask(&db, OPEN_WORK).await, "0");
    assert_eq!(ask(&db, "select count(*) from job_emails").await, "0");
    let before = snapshot(&db).await;
    invalid(db.store.rerun(db.me, job).await, JobStatus::Cancelled);
    invalid(db.store.reconcile(db.me, job).await, JobStatus::Cancelled);
    assert_eq!(snapshot(&db).await, before);
}

#[tokio::test]
async fn an_approval_needs_every_secret() {
    let db = db().await;
    let job = ready(&db, &[A]).await;
    awaiting(&db, job, vec![]).await;
    assert_eq!(
        sql(&db, "delete from credentials where side = 'from'").await,
        1
    );
    let before = snapshot(&db).await;
    // Another plan comes before the secrets, and a wrong answer after them.
    for other in [0, 2] {
        not_ready(
            db.store.approve(db.me, job, other, vec![]).await,
            "PLAN_CHANGED",
        );
    }
    not_ready(db.store.approve(db.me, job, 1, vec![]).await, NO_CONNECTION);
    let wrong = vec![answer("i9", SkipMessage)];
    not_ready(db.store.approve(db.me, job, 1, wrong).await, NO_CONNECTION);
    assert_eq!(snapshot(&db).await, before);

    let saved = db.store.set_connection(db.me, job, imap(A.0)).await;
    assert_eq!(saved.unwrap().status, JobStatus::Draft);
    // The new password was not tested yet.
    not_ready(db.store.start_preflight(db.me, job).await, NO_CONNECTION);
    assert!(tested(&db, job, &imap(A.0), Ok(())).await);
    awaiting(&db, job, vec![]).await;
    let running = db.store.approve(db.me, job, 2, vec![]).await.unwrap();
    assert_eq!(running.status, JobStatus::Running);
}

#[tokio::test]
async fn a_pair_without_its_password_stops_the_scan() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    // A new address: the password of `b` would be kept.
    let mut without = scope(&[A, C]);
    without.pairs[1].source_secret = None;
    db.store.set_scope(db.me, job, without).await.unwrap();
    let before = snapshot(&db).await;
    not_ready(db.store.start_preflight(db.me, job).await, NO_CONNECTION);
    assert_eq!(snapshot(&db).await, before);
    db.store
        .set_scope(db.me, job, scope(&[A, C]))
        .await
        .unwrap();
    let scanning = db.store.start_preflight(db.me, job).await.unwrap();
    assert_eq!(scanning.status, JobStatus::PreFlight);
}

/// The id of each secret of a pair with the address and the password that it opens to.
async fn own_passwords(db: &Db, job: Uuid) -> Vec<(Uuid, String, String)> {
    let source = imap(A.0);
    let mut all = Vec::new();
    for mailbox in db.store.mailboxes(db.me, job).await.unwrap() {
        let pair = Some((mailbox.id, &mailbox.source));
        let method = (&source.spec, source.auth);
        let own = "select id::text from credentials where mailbox_id = ";
        if ask(db, &format!("{own}'{}'", mailbox.id)).await == "-" {
            continue;
        }
        let found = credential_for(&db.store, db.tenant, job, Side::From, method, pair).await;
        let (id, secret) = found.unwrap();
        let secret = secret.expose_secret().to_owned();
        all.push((id, mailbox.source.as_str().to_owned(), secret));
    }
    all
}

#[tokio::test]
async fn a_new_list_of_pairs_keeps_each_password_with_its_address() {
    let db = db().await;
    let (store, me) = (&db.store, db.me);
    let job = ready(&db, &[A, B, C]).await;
    let first = own_passwords(&db, job).await;
    let pw = |address: &str| (address.to_owned(), format!("pw-{address}"));
    let named = |all: &[(Uuid, String, String)]| {
        let all = all
            .iter()
            .map(|(_, address, pw)| (address.clone(), pw.clone()));
        all.collect::<Vec<_>>()
    };
    assert_eq!(named(&first), [pw(B.0), pw(C.0)]);

    // Another order, other letters, other destinations, and `d` in the place of `a`. No password is typed.
    let silent = |pairs: &[(&str, &str)]| {
        let mut scope = scope(pairs);
        for pair in &mut scope.pairs {
            pair.source_secret = None;
        }
        scope.typed_for = None;
        scope
    };
    let changed = [
        ("C@Old.example.com", B.1),
        ("d@old.example.com", A.1),
        (B.0, C.1),
    ];
    store.set_scope(me, job, silent(&changed)).await.unwrap();
    let kept = own_passwords(&db, job).await;
    let upper = ("C@Old.example.com".to_owned(), pw(C.0).1);
    assert_eq!(named(&kept), [upper, pw(B.0)]);
    // The id is a part of the sealed data.
    assert_eq!([kept[0].0, kept[1].0], [first[1].0, first[0].0]);
    let missing = store.missing_secrets(me, job).await.unwrap();
    let missing: Vec<_> = missing.iter().map(|m| m.mailbox.clone().unwrap()).collect();
    assert_eq!(missing, [account("d@old.example.com")]);

    // A new password wins, a pair that leaves takes its password along, also when it comes back.
    let mut typed = scope(&[A, B]);
    typed.pairs[1].source_secret = Some("new".into());
    store.set_scope(me, job, typed).await.unwrap();
    let now = own_passwords(&db, job).await;
    assert_eq!(named(&now), [(B.0.to_owned(), "new".to_owned())]);
    assert_eq!(ask(&db, "select count(*) from credentials").await, "3");
    store.set_scope(me, job, silent(&[A, B, C])).await.unwrap();
    assert_eq!(own_passwords(&db, job).await, now);

    // Another server gets none of them.
    let host = Some("imap.other.example.com");
    let other = moved(A.0, host, 993, Some("other"));
    store.set_connection(me, job, other).await.unwrap();
    store.set_scope(me, job, silent(&[A, B, C])).await.unwrap();
    assert_eq!(ask(&db, "select count(*) from credentials").await, "2");
}

/// The password that opens the mailbox of the connection's own account.
async fn password_of_own(db: &Db, job: Uuid) -> String {
    let source = imap(A.0);
    let all = db.store.mailboxes(db.me, job).await.unwrap();
    let pair = Some((all[0].id, &all[0].source));
    let method = (&source.spec, source.auth);
    let found = credential_for(&db.store, db.tenant, job, Side::From, method, pair).await;
    found.unwrap().1.expose_secret().to_owned()
}

/// The own account of the connection can have a password in the list too.
#[tokio::test]
async fn the_password_typed_last_wins() {
    let db = db().await;
    let (store, me) = (&db.store, db.me);
    let job = ready(&db, &[A, B]).await;
    let list = async |secret: &str| {
        let mut scope = scope(&[("A@Old.example.com", A.1), B]);
        scope.pairs[0].source_secret = Some(secret.into());
        store.set_scope(me, job, scope).await.unwrap();
        password_of_own(&db, job).await
    };
    assert_eq!(list("list").await, "list");
    let connect = async |secret: Option<&str>| {
        let mut connection = imap(A.0);
        connection.secret = secret.map(Into::into);
        store.set_connection(me, job, connection).await.unwrap();
        password_of_own(&db, job).await
    };
    // Nothing new was typed.
    assert_eq!(connect(None).await, "list");
    assert_eq!(connect(Some("typed")).await, "typed");
    let others = own_passwords(&db, job).await;
    let others: Vec<_> = others.iter().map(|(_, _, secret)| secret).collect();
    assert_eq!(others, [&format!("pw-{}", B.0)]);
    assert_eq!(list("newer").await, "newer");

    // The secret of the destination is another one.
    store.set_connection(me, job, graph()).await.unwrap();
    assert_eq!(password_of_own(&db, job).await, "newer");

    sql(&db, "update jobs set status = 'Completed', run_no = 1").await;
    let own = || Some(account(A.0));
    let secret = |mailbox, secret: &str| (Side::From, mailbox, secret.into());
    let renew = async |secrets| {
        store.renew_secrets(me, job, secrets).await.unwrap();
        password_of_own(&db, job).await
    };
    assert_eq!(renew(vec![secret(None, "field")]).await, "field");
    assert_eq!(renew(vec![secret(own(), "file")]).await, "file");
    // Both in one form.
    let both = vec![secret(None, "field 2"), secret(own(), "file 2")];
    assert_eq!(renew(both).await, "field 2");
}

/// What the last scan said was about the old connection.
#[tokio::test]
async fn a_new_connection_forgets_the_errors_of_the_mailboxes() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let refused = "update mailboxes set error_code = 'imap:auth-failed'";
    let named = "select count(*)::text from mailboxes where error_code is not null";
    for connection in [imap(A.0), graph()] {
        assert_eq!(sql(&db, refused).await, 2);
        // Saved without a change: the error is still true.
        let mut same = connection.clone();
        same.secret = None;
        db.store.set_connection(db.me, job, same).await.unwrap();
        assert_eq!(ask(&db, named).await, "2");
        let saved = db.store.set_connection(db.me, job, connection).await;
        saved.unwrap();
        assert_eq!(ask(&db, named).await, "0");
    }
}

/// A save of the scope is no new password: the 30 days of the old one go on.
#[tokio::test]
async fn a_kept_password_keeps_its_date() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let dated = "update credentials set created_at = '2026-01-02Z' where mailbox_id is not null";
    assert_eq!(sql(&db, dated).await, 1);
    let mut silent = scope(&[A, B]);
    silent.pairs[1].source_secret = None;
    db.store.set_scope(db.me, job, silent).await.unwrap();
    let day = "select (created_at at time zone 'UTC')::date::text from credentials where mailbox_id is not null";
    assert_eq!(ask(&db, day).await, "2026-01-02");
}

/// What the retention loop takes next is not shown as saved any more.
#[tokio::test]
async fn a_password_over_its_days_is_not_listed() {
    let db = db().await;
    let job = ready(&db, &[A, B, C]).await;
    let listed = async || {
        let own = db.store.own_secrets(db.me, job).await.unwrap();
        let all = db.store.mailboxes(db.me, job).await.unwrap();
        let has = |mailbox: &emaigrator_engine::Mailbox| own.contains(&mailbox.id);
        all.iter().map(has).collect::<Vec<_>>()
    };
    // `a` opens with the secret of the connection.
    assert_eq!(listed().await, [false, true, true]);
    let of_b = "where mailbox_id = (select id from mailboxes where position = 2)";
    let aged =
        |age: &str| format!("update credentials set created_at = now() - interval '{age}' {of_b}");
    sql(&db, &aged("29 days")).await;
    assert_eq!(listed().await, [false, true, true]);
    sql(&db, &aged("31 days")).await;
    assert_eq!(listed().await, [false, false, true]);
    // The same while the job waits for its approval.
    sql(&db, "update jobs set status = 'AwaitingApproval'").await;
    assert_eq!(listed().await, [false, false, true]);
    sql(&db, &aged("29 days")).await;
    assert_eq!(listed().await, [false, true, true]);

    // Renewed after the run: `b` two days ago, `c` just now.
    sql(
        &db,
        "update jobs set status = 'Completed', run_no = 1, finished_at = now() - interval '3 days', keep_secrets_until = null",
    )
    .await;
    sql(&db, &aged("2 days")).await;
    assert_eq!(listed().await, [false, false, true]);
    sql(&db, "update jobs set finished_at = now()").await;
    assert_eq!(listed().await, [false; 3]);
    sql(
        &db,
        "update jobs set keep_secrets_until = now() + interval '1 day'",
    )
    .await;
    assert_eq!(listed().await, [false, true, true]);

    let stranger = common::tenant(&db.pool).await;
    let stranger = emaigrator_core::Access::Tenant(stranger);
    let hidden = db.store.own_secrets(stranger, job).await;
    assert!(matches!(hidden, Err(StoreError::NotFound)));
}

#[tokio::test]
async fn a_refused_scope_changes_no_password() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let before = snapshot(&db).await;
    let mut twice = scope(&[A, B, B]);
    twice.pairs[1].source_secret = None;
    let refused = db.store.set_scope(db.me, job, twice).await;
    not_ready(refused, "VALIDATION_FAILED");
    assert_eq!(snapshot(&db).await, before);
}

#[tokio::test]
async fn accounts_with_a_password_are_known_before_the_scope_is_saved() {
    let db = db().await;
    let (store, me) = (&db.store, db.me);
    let job = store.create_job(db.tenant, None).await.unwrap().id;
    let known = async |job| {
        let known = store.accounts_with_secret(me, job).await.unwrap();
        known.map(|all| {
            let mut all: Vec<_> = all.iter().map(|one| one.as_str().to_owned()).collect();
            all.sort();
            all
        })
    };
    assert_eq!(known(job).await, None);
    let (from, to) = (ProviderId::Imap, ProviderId::Graph);
    store.set_providers(me, job, from, to).await.unwrap();
    store.set_connection(me, job, graph()).await.unwrap();
    assert_eq!(known(job).await, None);
    store.set_connection(me, job, imap(A.0)).await.unwrap();
    assert_eq!(known(job).await, Some(vec![A.0.to_owned()]));
    store.set_scope(me, job, scope(&[A, B])).await.unwrap();
    assert_eq!(known(job).await, Some(vec![A.0.to_owned(), B.0.to_owned()]));

    // One secret opens every mailbox.
    let mut admin = imap(A.0);
    admin.auth = AuthMethod::GmailServiceAccountDwd;
    store.set_connection(me, job, admin).await.unwrap();
    assert_eq!(known(job).await, None);

    let stranger = common::tenant(&db.pool).await;
    let stranger = emaigrator_core::Access::Tenant(stranger);
    let hidden = store.accounts_with_secret(stranger, job).await;
    assert!(matches!(hidden, Err(StoreError::NotFound)));
}

/// `total` of the job, and those of its mailboxes.
async fn totals(db: &Db, job: Uuid) -> (i32, Vec<i32>) {
    let shown = db.store.view(db.me, job).await.unwrap();
    let all = db.store.mailboxes(db.me, job).await.unwrap();
    let all = all.iter().map(|mailbox| mailbox.counts.total);
    (shown.counts.total, all.collect())
}

#[tokio::test]
async fn the_total_is_the_one_of_the_scan_until_each_mailbox_is_counted() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    db.store.start_preflight(db.me, job).await.unwrap();
    let scan = claim(&db).await.unwrap();
    let mut plan = Plan::default();
    plan.estimate.message_count = 33;
    let mut conn = db.pool.acquire().await.unwrap();
    let stored = control::finish_preflight(&mut conn, job, 1, Ok(&plan)).await;
    assert!(stored.unwrap());
    queue::complete(&mut conn, &scan).await.unwrap().unwrap();
    drop(conn);
    assert_eq!(totals(&db, job).await, (0, vec![0, 0]));
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
    assert_eq!(totals(&db, job).await, (33, vec![0, 0]));

    let count = async |position: i32, total: i32| {
        let set = format!(
            "update mailboxes set total = {total}, enumerated_run = 1 where position = {position}"
        );
        assert_eq!(sql(&db, &set).await, 1);
    };
    count(1, 3).await;
    assert_eq!(totals(&db, job).await, (33, vec![3, 0]));
    // More mail than the scan found.
    count(1, 40).await;
    assert_eq!(totals(&db, job).await, (40, vec![40, 0]));
    count(1, 3).await;
    // Every mailbox is counted: the scan says nothing any more.
    count(2, 5).await;
    assert_eq!(totals(&db, job).await, (8, vec![3, 5]));

    // Counted in an earlier run only.
    sql(&db, "update jobs set run_no = 2").await;
    assert_eq!(totals(&db, job).await.0, 33);
    sql(&db, "update jobs set status = 'Paused'").await;
    assert_eq!(totals(&db, job).await.0, 33);
    // A mailbox that failed or was cancelled before its count is not waited for.
    sql(&db, "update mailboxes set status = 'Failed'").await;
    assert_eq!(totals(&db, job).await.0, 8);
    sql(&db, "update mailboxes set status = 'Pending'").await;
    sql(&db, "update jobs set status = 'Cancelled'").await;
    assert_eq!(totals(&db, job).await.0, 8);
    sql(&db, "update jobs set status = 'Running', plan = null").await;
    assert_eq!(totals(&db, job).await.0, 8);
}

#[tokio::test]
async fn each_edit_raises_the_wizard_step_and_is_stored() {
    let db = db().await;
    let (store, me) = (&db.store, db.me);
    let job = store.create_job(db.tenant, None).await.unwrap().id;
    let low = "update jobs set wizard_step = 1";
    let step = async |job: Result<Job, StoreError>| {
        sql(&db, low).await;
        job.unwrap().wizard_step
    };
    let (from, to) = (ProviderId::Imap, ProviderId::Graph);
    assert_eq!(step(store.set_providers(me, job, from, to).await).await, 2);
    assert_eq!(step(store.set_mode(me, job, Mode::Migrate).await).await, 2);
    assert_eq!(
        step(store.set_connection(me, job, imap(A.0)).await).await,
        2
    );

    let path = |name: &str| vec![FolderPath(vec![name.into()])];
    let day = |day: i64| OffsetDateTime::from_unix_timestamp(day * 86_400).unwrap();
    let mut asked = scope(&[A, B]);
    (asked.include, asked.exclude) = (path("In"), path("Out"));
    (asked.since, asked.before) = (Some(day(1)), Some(day(2)));
    asked.store_subjects = true;
    let saved = store.set_scope(me, job, asked.clone()).await.unwrap();
    assert_eq!(saved.wizard_step, 3);
    assert_eq!((saved.include, saved.exclude), (path("In"), path("Out")));
    assert_eq!((saved.since, saved.before), (Some(day(1)), Some(day(2))));
    assert!(saved.is_batch && saved.store_subjects);
    let pairs = "select string_agg(concat_ws(' ', position, source_account, dest_account), ' / ' order by position) from mailboxes";
    let both = r#""1 a@old.example.com x@new.example.com / 2 b@old.example.com y@new.example.com""#;
    assert_eq!(ask(&db, pairs).await, both);

    // What the tables refuse is wrong input, and nothing of it stays.
    let before = snapshot(&db).await;
    let mut backwards = asked.clone();
    backwards.since = Some(day(3));
    for wrong in [backwards, scope(&[A, B, A])] {
        not_ready(store.set_scope(me, job, wrong).await, "VALIDATION_FAILED");
        assert_eq!(snapshot(&db).await, before);
    }
    // Any other error of the database is not the fault of the caller.
    sql(&db, "alter table mailboxes rename position to place").await;
    let broken = store.set_scope(me, job, asked).await;
    assert!(matches!(broken, Err(StoreError::Database(_))));
}

#[tokio::test]
async fn a_scan_needs_two_good_tests_and_a_mailbox() {
    let db = db().await;
    let (store, me) = (&db.store, db.me);
    let job = ready(&db, &[A]).await;
    let refused = async |code: &str| {
        let before = snapshot(&db).await;
        not_ready(store.start_preflight(me, job).await, code);
        not_ready(store.reconcile(me, job).await, code);
        assert_eq!(snapshot(&db).await, before);
    };
    let fault = code("imap:auth-failed");
    assert!(tested(&db, job, &imap(A.0), Err(fault)).await);
    let test = "select test_ok, test_code from connections where side = 'from'";
    assert_eq!(ask(&db, test).await, "f,imap:auth-failed");
    refused(NO_CONNECTION).await;
    assert!(tested(&db, job, &imap(A.0), Ok(())).await);
    assert_eq!(ask(&db, test).await, "t,");

    // Without batch the two connections name the mailbox, and this destination names none.
    let mut none = scope(&[]);
    let before = snapshot(&db).await;
    let single = store.set_scope(me, job, none.clone()).await;
    not_ready(single, "VALIDATION_FAILED");
    assert_eq!(snapshot(&db).await, before);
    none.is_batch = true;
    store.set_scope(me, job, none).await.unwrap();
    refused("NO_MAILBOXES").await;

    // A new address: the password of `b` would be kept.
    let mut without = scope(&[A, C]);
    without.pairs[1].source_secret = None;
    store.set_scope(me, job, without).await.unwrap();
    refused(NO_CONNECTION).await;

    let empty = store.create_job(db.tenant, None).await.unwrap().id;
    let tried = (&graph().spec, credential(&db, job, &graph()).await);
    let nothing = store.save_test(me, empty, Side::To, tried, Ok(())).await;
    assert!(!nothing.unwrap());
}

#[tokio::test]
async fn a_new_run_needs_its_data_and_its_secrets_and_the_right_mode() {
    let db = db().await;
    let (store, me) = (&db.store, db.me);
    let job = in_status(&db, JobStatus::Completed).await;
    let refused = async |code: &str| {
        let before = snapshot(&db).await;
        not_ready(store.rerun(me, job).await, code);
        not_ready(store.reconcile(me, job).await, code);
        assert_eq!(snapshot(&db).await, before);
    };
    sql(&db, "delete from credentials where side = 'to'").await;
    refused(NO_CONNECTION).await;
    // This answer comes first: a new secret would not help.
    sql(&db, "update jobs set data_deleted_at = now()").await;
    refused("DATA_DELETED").await;

    // An approval keeps the mode of the job.
    let job = ready(&db, &[B]).await;
    store.set_mode(me, job, Mode::Reconcile).await.unwrap();
    awaiting(&db, job, vec![]).await;
    let running = store.approve(me, job, 1, vec![]).await.unwrap();
    assert_eq!(running.mode, Mode::Reconcile);
}

#[tokio::test]
async fn a_new_name_counts_for_the_folder_of_its_own_mailbox() {
    let db = db().await;
    let job = ready(&db, &[A, B]).await;
    let all = db.store.mailboxes(db.me, job).await.unwrap();
    let illegal = IssueType::IllegalFolderName;
    let options = [RenameFolder, SanitizeFolderName];
    let about = |mailbox: usize, id, path| question(all[mailbox].id, id, illegal, path, &options);
    let issues = vec![
        about(0, "i1", &["A:B"][..]),
        about(1, "i2", &["A:B"]),
        about(0, "i3", &["A:B", "C:D"]),
    ];
    awaiting(&db, job, issues.clone()).await;
    let plan = Plan {
        issues,
        ..Plan::default()
    };
    let below = answer("i3", SanitizeFolderName);
    // The bad name stands at i1. The answer below it and the other mailbox are not to blame.
    let answers = [rename("i1", "x:y"), rename("i2", "Two"), below.clone()];
    let bad = check_answers(ProviderId::Graph, &plan, &answers).unwrap_err();
    assert_eq!(bad.wrong.keys().collect::<Vec<_>>(), ["i1"]);

    let answers = vec![rename("i1", "One"), rename("i2", "Two"), below];
    db.store.approve(db.me, job, 1, answers).await.unwrap();
    let mut stored = fixes(&db, job).await;
    stored.sort();
    assert_eq!(
        stored,
        [
            fix(r#"["A:B", "C:D"]"#, "SanitizeFolderName", None),
            fix(r#"["A:B"]"#, "RenameFolder", Some("One")),
            fix(r#"["A:B"]"#, "RenameFolder", Some("Two")),
        ]
    );
}

#[test]
fn a_clash_names_the_answers_that_caused_it() {
    let (illegal, both) = (
        IssueType::IllegalFolderName,
        [SanitizeFolderName, SkipMessage],
    );
    let about = |id, path: &[&str]| question(Uuid::from_u128(1), id, illegal, path, &both);
    let blamed = |to, issues: Vec<Issue>, answers: &[Resolution]| {
        let plan = Plan {
            issues,
            ..Plan::default()
        };
        let bad = check_answers(to, &plan, answers).unwrap_err();
        bad.wrong.into_keys().collect::<Vec<_>>()
    };
    let clean = |id| answer(id, SanitizeFolderName);

    // Both get the name `a_b`. The answer about a message of the second folder is not to blame.
    let issues = vec![
        about("i1", &["a:b"]),
        about("i2", &["a?b"]),
        about("i3", &["a?b"]),
    ];
    let answers = [clean("i1"), clean("i2"), answer("i3", SkipMessage)];
    assert_eq!(blamed(ProviderId::Graph, issues, &answers), ["i2"]);

    // The new name takes the name that the other folder gets, whichever comes first.
    let both = [SanitizeFolderName, RenameFolder];
    let about = |id, path: &[&str]| question(Uuid::from_u128(1), id, illegal, path, &both);
    for order in [["a:b", "B?x"], ["B?x", "a:b"]] {
        let issues = order.map(|name| about(name, &[name])).to_vec();
        let answers = [clean("a:b"), rename("B?x", "a_b")];
        assert_eq!(blamed(ProviderId::Graph, issues, &answers), ["B?x"]);
    }

    // Two questions about one folder got the same bad name: both answers are named.
    let issues = vec![about("i1", &["a:b"]), about("i2", &["a:b"])];
    let answers = [rename("i1", "x:y"), rename("i2", "x:y")];
    assert_eq!(blamed(ProviderId::Graph, issues, &answers), ["i1", "i2"]);

    // Both new names move the folder below. The nearest one is named.
    let issues = vec![
        about("i1", &["P"]),
        about("i2", &["P", "Q"]),
        about("i3", &["X", "Y"]),
    ];
    let answers = [rename("i1", "X"), rename("i2", "Y"), clean("i3")];
    assert_eq!(blamed(ProviderId::Graph, issues, &answers), ["i2"]);

    // Nobody was asked about the long parent, so the answer below it is named.
    let long = "p".repeat(300);
    let issues = vec![about("i1", &["z"]), about("i2", &[&long, "a:b"])];
    let answers = [clean("i1"), clean("i2")];
    assert_eq!(blamed(ProviderId::Gmail, issues, &answers), ["i2"]);
}

#[test]
fn a_new_name_must_be_free_in_the_whole_mailbox() {
    let mailbox = Uuid::from_u128(1);
    // The first folder has the question. The others are in the mailbox and nobody was asked about them.
    let blamed = |id: &str, name: &str, others: &[&[&str]]| {
        let issue = question(
            mailbox,
            "i1",
            IssueType::IllegalFolderName,
            &["a:b"],
            &[RenameFolder],
        );
        let other = question(
            mailbox,
            "i2",
            IssueType::IllegalFolderName,
            &["z?"],
            &[SanitizeFolderName],
        );
        let paths = [&[&["a:b"][..], &["z?"]][..], others].concat();
        let paths = paths
            .iter()
            .map(|path| question(mailbox, "", issue.issue_type, path, &[SkipMessage]).path);
        let plan = Plan {
            folders: [(mailbox, paths.collect())].into(),
            issues: vec![issue, other],
            ..Plan::default()
        };
        let answers = [rename(id, name), answer("i2", SanitizeFolderName)];
        let bad = check_answers(ProviderId::Graph, &plan, &answers);
        bad.err()
            .unwrap_or_default()
            .wrong
            .into_keys()
            .collect::<Vec<_>>()
    };
    for name in ["Projects", "projects", "Inbox"] {
        let others = [&["Projects"][..], &["Inbox"]];
        assert_eq!(blamed("i1", name, &others), ["i1"], "{name}");
        assert_eq!(blamed("i1", "Free", &others), [""; 0]);
    }
    // The parent moves both folders below it, so its new name is not the cause.
    let issues = vec![
        question(
            mailbox,
            "i1",
            IssueType::IllegalFolderName,
            &["a:b"],
            &[RenameFolder],
        ),
        question(
            mailbox,
            "i2",
            IssueType::IllegalFolderName,
            &["a:b", "c?"],
            &[RenameFolder],
        ),
    ];
    let mut paths: Vec<_> = issues.iter().map(|issue| issue.path.clone()).collect();
    paths.push(FolderPath(vec!["a:b".into(), "d".into()]));
    let mut plan = Plan {
        folders: [(mailbox, paths)].into(),
        issues,
        ..Plan::default()
    };
    let answers = [rename("i1", "Free"), rename("i2", "d")];
    let bad = check_answers(ProviderId::Graph, &plan, &answers).unwrap_err();
    assert_eq!(bad.wrong.into_keys().collect::<Vec<_>>(), ["i2"]);
    // Both folders below it get the name `c_`. `c*` sorts first and owns it, so the other answer is to blame.
    let (illegal, clean) = (IssueType::IllegalFolderName, [SanitizeFolderName]);
    let third = question(mailbox, "i3", illegal, &["a:b", "c*"], &clean);
    plan.issues[1].options = clean.to_vec();
    plan.folders
        .get_mut(&mailbox)
        .unwrap()
        .push(third.path.clone());
    plan.issues.push(third);
    let clean = |id| answer(id, SanitizeFolderName);
    let answers = [rename("i1", "Free"), clean("i2"), clean("i3")];
    let bad = check_answers(ProviderId::Graph, &plan, &answers).unwrap_err();
    assert_eq!(bad.wrong.into_keys().collect::<Vec<_>>(), ["i2"]);
    // The fault stands at `a:b/c`. The new name of its parent is to blame.
    let below = [&["a:b", "c"][..], &["Projects", "c"]];
    assert_eq!(blamed("i1", "Projects", &below), ["i1"]);
    assert_eq!(blamed("i1", "Free", &below), [""; 0]);
}

#[test]
fn a_long_new_name_is_blamed_for_the_room_it_takes() {
    let mailbox = Uuid::from_u128(1);
    let illegal = IssueType::IllegalFolderName;
    let long = |last: &str| format!("{}{last}", "n".repeat(200));
    // Nobody was asked about the folders in `below`.
    let blamed = |below: &[&[&str]], names: [&str; 2]| {
        let issues = vec![
            question(mailbox, "i1", illegal, &["p"], &[RenameFolder]),
            question(mailbox, "i2", illegal, &["p", "s"], &[RenameFolder]),
            question(mailbox, "i3", illegal, &["z"], &[SanitizeFolderName]),
        ];
        let paths = issues.iter().map(|issue| issue.path.clone());
        let below = below
            .iter()
            .map(|path| question(mailbox, "", illegal, path, &[SkipMessage]).path);
        let plan = Plan {
            folders: [(mailbox, paths.chain(below).collect())].into(),
            issues,
            ..Plan::default()
        };
        let [first, second] = names;
        let answers = [
            rename("i1", first),
            rename("i2", second),
            answer("i3", SanitizeFolderName),
        ];
        let bad = check_answers(ProviderId::Gmail, &plan, &answers);
        let wrong = bad.err().unwrap_or_default().wrong;
        wrong.into_keys().collect::<Vec<_>>()
    };
    let wide = "q".repeat(100);
    // The two names differ in the last letter only, and a cut makes them one.
    let (a, b) = (long("a"), long("b"));
    let cut = [&["p", "s", &a][..], &["p", "s", &b]];
    assert_eq!(blamed(&cut, ["x", "y"]), [""; 0]);
    assert_eq!(blamed(&cut, [&wide, "y"]), ["i1"]);
    assert_eq!(blamed(&cut, ["x", &wide]), ["i2"]);
    // No room at all for `c`.
    let full = [&["p", "s", &a][..], &["p", "s", &a, "c"]];
    assert_eq!(blamed(&full, ["x", "y"]), [""; 0]);
    assert_eq!(blamed(&full, [&wide, "y"]), ["i1"]);
    assert_eq!(blamed(&full, ["x", &wide]), ["i2"]);
}

#[tokio::test]
async fn a_name_that_is_taken_can_be_corrected_before_the_run() {
    let db = db().await;
    let job = ready(&db, &[A]).await;
    let mailbox = db.store.mailboxes(db.me, job).await.unwrap()[0].id;
    let scan = ScannedMailbox {
        mailbox_id: mailbox,
        source: account(A.0),
        dest: account(A.1),
        caps_missing: [].into(),
        scope_missing: [].into(),
        folders: [&["Projects"], &["a:b"]]
            .map(|path| scanned_folder(path))
            .into(),
        hidden: Vec::new(),
    };
    let plan = analyze(ProviderId::Imap, ProviderId::Graph, &[scan]);
    db.store.start_preflight(db.me, job).await.unwrap();
    assert!(scanned(&db, job, 1, Ok(&plan)).await);

    let before = snapshot(&db).await;
    let taken = vec![rename("i1", "Projects")];
    not_ready(db.store.approve(db.me, job, 1, taken).await, UNRESOLVED);
    assert_eq!(snapshot(&db).await, before);
    let free = vec![rename("i1", "Projects 2")];
    let running = db.store.approve(db.me, job, 1, free).await.unwrap();
    assert_eq!(running.status, JobStatus::Running);
}

fn scanned_folder(path: &[&str]) -> ScannedFolder {
    ScannedFolder {
        folder: Folder {
            path: FolderPath(path.iter().map(|&name| name.into()).collect()),
            native: path.join("/"),
            role: FolderRole::None,
            selectable: true,
            hidden: false,
            count: None,
        },
        messages: 0,
        bytes: 0,
        too_large: 0,
        large: 0,
        refused: false,
    }
}

#[test]
fn a_merge_of_the_folder_above_leaves_the_name_free() {
    let mailbox = Uuid::from_u128(1);
    let (archive, below) = (&["Archive"][..], &["Archive", "2019: Q1"][..]);
    let scan = ScannedMailbox {
        mailbox_id: mailbox,
        source: account(A.0),
        dest: account(A.1),
        caps_missing: [].into(),
        scope_missing: [].into(),
        folders: [archive, below, &["Archive", "Old"]]
            .map(scanned_folder)
            .into(),
        hidden: Vec::new(),
    };
    let folders: Vec<_> = scan.folders.iter().map(|it| it.folder.clone()).collect();
    let plan = analyze(ProviderId::Imap, ProviderId::Graph, &[scan]);
    // The bad character is in the folder's own name, the reserved name is the one of its parent.
    let answers = |name: &str| -> Vec<_> {
        plan.issues
            .iter()
            .map(|issue| match issue.issue_type {
                IssueType::IllegalFolderName => rename(&issue.id, name),
                _ => answer(&issue.id, MergeFolder),
            })
            .collect()
    };
    let about_below = plan.issues.iter().filter(|it| it.path.segments() == below);
    assert_eq!(about_below.count(), 2);

    let fixes = check_answers(ProviderId::Graph, &plan, &answers("2019 Q1")).unwrap();
    let fixes: Vec<_> = fixes.into_iter().map(|(_, fix)| fix).collect();
    let resolved = resolve_destinations(ProviderId::Graph, &folders, &fixes).unwrap();
    assert_eq!(resolved[1].1.segments(), ["Archive", "2019 Q1"]);

    // That merge is no answer to a clash.
    let bad = check_answers(ProviderId::Graph, &plan, &answers("Old")).unwrap_err();
    let mut illegal = plan.issues.iter();
    let illegal = illegal.find(|it| it.issue_type == IssueType::IllegalFolderName);
    let text = "This folder and \"Archive/Old\" would become one folder.";
    let id = illegal.unwrap().id.clone();
    assert_eq!(bad.wrong, [(id, text.to_owned())].into());
}

#[test]
fn a_merged_folder_gets_no_new_name() {
    let options = [MergeFolder, RenameFolder];
    let about = |id, issue_type| question(Uuid::nil(), id, issue_type, &["a:b"], &options);
    for merged in [IssueType::FolderCollision, IssueType::ReservedFolderName] {
        let plan = Plan {
            issues: vec![
                about("i1", IssueType::IllegalFolderName),
                about("i2", merged),
            ],
            ..Plan::default()
        };
        let both = [rename("i1", "Projects"), answer("i2", MergeFolder)];
        for answers in [both.clone(), {
            let [one, two] = both;
            [two, one]
        }] {
            let bad = check_answers(ProviderId::Graph, &plan, &answers).unwrap_err();
            assert_eq!(bad.wrong.len(), 1);
            let text = "This folder is merged, so it cannot get a new name.";
            assert_eq!(bad.wrong["i1"], text);
        }
    }
}

#[tokio::test]
async fn a_test_counts_only_for_what_was_tested() {
    let db = db().await;
    let (store, me) = (&db.store, db.me);
    let result = "select test_ok, test_code from connections where side = 'from'";
    let host = Some("imap.other.example.com");
    // What the user saves while the test runs, and whether the result still counts.
    let cases = [
        (None, true),
        (Some(moved(A.0, None, 993, None)), true),
        (Some(moved(A.0, host, 993, Some("other"))), false),
        (Some(moved(A.0, None, 993, Some("new"))), false),
        (Some(moved(A.0, None, 143, None)), false),
    ];
    for (saved, counts) in cases {
        let job = ready(&db, &[A]).await;
        let first = imap(A.0);
        let tried = (&first.spec, credential(&db, job, &first).await);
        let case = format!("{saved:?}");
        let changed = saved.is_some();
        if let Some(saved) = saved {
            store.set_connection(me, job, saved).await.unwrap();
        }
        let before = (
            snapshot(&db).await,
            store.job(me, job).await.unwrap().version,
        );
        let stored = store.save_test(me, job, Side::From, tried, Ok(())).await;
        assert_eq!(stored.unwrap(), counts, "{case}");
        let version = store.job(me, job).await.unwrap().version;
        assert_eq!(version, before.1 + i64::from(counts), "{case}");
        if counts {
            assert_eq!(ask(&db, result).await, "t,", "{case}");
        } else {
            assert!(changed);
            assert_eq!(snapshot(&db).await, before.0, "{case}");
            assert_eq!(ask(&db, result).await, ",", "{case}");
            // A draft that nobody tested does not start.
            not_ready(store.reconcile(me, job).await, NO_CONNECTION);
        }
        sql(&db, "delete from jobs").await;
    }

    // A late failure does not replace the good test of the new connection.
    let job = ready(&db, &[A]).await;
    let first = imap(A.0);
    let old = credential(&db, job, &first).await;
    let second = moved(A.0, host, 993, Some("other"));
    store.set_connection(me, job, second.clone()).await.unwrap();
    assert!(tested(&db, job, &second, Ok(())).await);
    let before = snapshot(&db).await;
    let late = Err(code("imap:auth-failed"));
    let stored = store.save_test(me, job, Side::From, (&first.spec, old), late);
    assert!(!stored.await.unwrap());
    assert_eq!(snapshot(&db).await, before);
}

#[tokio::test]
async fn a_password_of_a_pair_stays_with_its_server() {
    let db = db().await;
    let (store, me) = (&db.store, db.me);
    let job = ready(&db, &[A, B]).await;
    let host = Some("imap.other.example.com");
    let second = moved(A.0, host, 993, Some("other"));
    store.set_connection(me, job, second.clone()).await.unwrap();
    assert_eq!(store.missing_secrets(me, job).await.unwrap().len(), 1);

    // The form of the first tab, still open, holds the password for the first server.
    let mut form = scope(&[A, B]);
    let before = snapshot(&db).await;
    let refused = store.set_scope(me, job, form.clone()).await;
    not_ready(refused, "VALIDATION_FAILED");
    // Before a key service is asked for each of the passwords.
    let nobody = Store::connect(&settings(&db.pool), Arc::new(NoKey)).await;
    let refused = nobody.unwrap().set_scope(me, job, form.clone()).await;
    not_ready(refused, "VALIDATION_FAILED");
    form.typed_for = None;
    let refused = store.set_scope(me, job, form.clone()).await;
    not_ready(refused, "VALIDATION_FAILED");
    assert_eq!(snapshot(&db).await, before);
    assert_eq!(store.missing_secrets(me, job).await.unwrap().len(), 1);

    // Another port is the same server.
    form.typed_for = Some((moved(A.0, host, 143, None).spec, second.auth));
    store.set_scope(me, job, form).await.unwrap();
    assert_eq!(store.missing_secrets(me, job).await.unwrap(), []);
    // Without a password there is nothing to protect.
    let mut without = scope(&[A, B]);
    without.typed_for = None;
    without.pairs[1].source_secret = None;
    store.set_scope(me, job, without).await.unwrap();

    // No source connection yet.
    let empty = store.create_job(db.tenant, None).await.unwrap().id;
    let refused = store.set_scope(me, empty, scope(&[A, B])).await;
    not_ready(refused, "VALIDATION_FAILED");
}

#[tokio::test]
async fn a_nul_is_wrong_input() {
    let db = db().await;
    let job = ready(&db, &[A]).await;
    let before = snapshot(&db).await;
    let mut filter = scope(&[A]);
    filter.include = vec![FolderPath(vec!["a\0b".into()])];
    let refused = db.store.set_scope(db.me, job, filter).await;
    not_ready(refused, "VALIDATION_FAILED");
    let mut connection = graph();
    if let ConnectionSpec::Graph { client_id, .. } = &mut connection.spec {
        client_id.push('\0');
    }
    let refused = db.store.set_connection(db.me, job, connection).await;
    not_ready(refused, "VALIDATION_FAILED");
    assert_eq!(snapshot(&db).await, before);
}

/// Waits until `count` connections of this database stand behind a lock.
async fn waiting(db: &Db, count: u32) {
    let query = "select count(*) from pg_stat_activity where datname = current_database() and wait_event_type = 'Lock'";
    while ask(db, query).await != count.to_string() {
        sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn dead_work_ends_its_round_when_the_database_is_gone() {
    let db = db().await;
    for pair in [A, B, C] {
        approved(&db, &[pair]).await;
    }
    sql(&db, "update work set state = 'dead' where kind = 'mailbox'").await;
    let mut other = db.pool.begin().await.unwrap();
    sqlx::query("select id from jobs for update")
        .execute(&mut *other)
        .await
        .unwrap();

    let log = Log::default();
    let guard = log.catch();
    // The first item has its connection. For the second there is none any more.
    let (round, ()) = tokio::join!(control::fail_dead(&db.store), async {
        waiting(&db, 1).await;
        tokio::join!(db.store.pool().close(), async {
            other.commit().await.unwrap();
        });
    });
    drop(guard);
    let gone = StoreError::Database(sqlx::Error::PoolClosed);
    assert_eq!(format!("{:?}", round.unwrap_err()), format!("{gone:?}"));
    assert!(!log.text().contains("dead work"));
    let open = "select count(*) from jobs where status = 'Running'";
    assert_eq!(ask(&db, open).await, "2");
}

#[tokio::test]
async fn an_action_waits_for_the_one_before_it() {
    let db = db().await;
    let job = ready(&db, &[A]).await;
    // Another action holds the job.
    let mut other = db.pool.begin().await.unwrap();
    sqlx::query(
        "update jobs set status = 'Cancelled', desired_state = 'cancel', finished_at = now()",
    )
    .execute(&mut *other)
    .await
    .unwrap();
    // Another tenant sees no job, so it does not wait either.
    let stranger = emaigrator_core::Access::Tenant(common::tenant(&db.pool).await);
    let unseen = db.store.start_preflight(stranger, job);
    let unseen = tokio::time::timeout(Duration::from_secs(5), unseen).await;
    assert!(matches!(unseen.unwrap(), Err(StoreError::NotFound)));

    let (late, ()) = tokio::join!(db.store.start_preflight(db.me, job), async {
        waiting(&db, 1).await;
        other.commit().await.unwrap();
    });
    invalid(late, JobStatus::Cancelled);
    assert_eq!(ask(&db, OPEN_WORK).await, "0");
}

/// What rang since the last call: `work` for the queue, `event` for the streams of this job.
async fn rang(db: &Db, bells: &mut sqlx::postgres::PgListener, job: Uuid) -> Vec<&'static str> {
    sql(db, "notify em_events, 'end'").await;
    let mut heard = Vec::new();
    loop {
        let bell = bells.recv().await.unwrap();
        match (bell.channel(), bell.payload()) {
            ("em_events", "end") => return heard,
            ("em_events", id) if id == job.to_string() => heard.push("event"),
            ("em_work", "") => heard.push("work"),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test]
async fn every_change_rings_the_bell_of_its_listeners() {
    let db = db().await;
    let (store, me) = (&db.store, db.me);
    let job = ready(&db, &[A]).await;
    let mut bells = sqlx::postgres::PgListener::connect_with(&db.pool)
        .await
        .unwrap();
    bells.listen_all(["em_work", "em_events"]).await.unwrap();
    let fault = code("imap:auth-failed");

    store.set_mode(me, job, Mode::Migrate).await.unwrap();
    assert_eq!(rang(&db, &mut bells, job).await, ["event"]);
    assert!(tested(&db, job, &graph(), Ok(())).await);
    assert_eq!(rang(&db, &mut bells, job).await, ["event"]);
    store.start_preflight(me, job).await.unwrap();
    assert_eq!(rang(&db, &mut bells, job).await, ["work", "event"]);
    assert!(scanned(&db, job, 1, Ok(&Plan::default())).await);
    assert_eq!(rang(&db, &mut bells, job).await, ["event"]);
    sql(&db, "delete from work").await;
    store.approve(me, job, 1, vec![]).await.unwrap();
    assert_eq!(rang(&db, &mut bells, job).await, ["work", "event"]);
    store.pause(me, job).await.unwrap();
    assert_eq!(rang(&db, &mut bells, job).await, ["event"]);
    store.resume(me, job).await.unwrap();
    assert_eq!(rang(&db, &mut bells, job).await, ["work", "event"]);
    finish(&db, job, End::Failed(&fault)).await;
    assert_eq!(rang(&db, &mut bells, job).await, ["event"]);

    store.rerun(me, job).await.unwrap();
    sql(&db, "update work set state = 'dead'").await;
    rang(&db, &mut bells, job).await;
    control::fail_dead(store).await.unwrap();
    assert_eq!(rang(&db, &mut bells, job).await, ["event"]);

    // A refused action is silent.
    invalid(store.pause(me, job).await, JobStatus::Failed);
    assert_eq!(rang(&db, &mut bells, job).await, [""; 0]);

    let draft = ready(&db, &[B]).await;
    rang(&db, &mut bells, draft).await;
    store.discard(me, draft).await.unwrap();
    assert_eq!(rang(&db, &mut bells, draft).await, ["event"]);
}

/// The table of `end_mailbox`: every wish, every end, with open messages and without.
#[tokio::test]
async fn a_mailbox_ends_as_the_wish_and_the_worker_say() {
    use JobStatus as J;
    use MailboxStatus as M;
    let db = db().await;
    let fault = code("imap:busy");
    let wait = Duration::from_secs(60);
    let retry = End::Retry { code: &fault, wait };
    let (failed, done, back) = (End::Failed(&fault), End::Done, End::GiveBack);
    let unreachable = Some("engine:unreachable");
    let gave_up = Some(GAVE_UP);
    let named = Some("imap:busy");
    let (run, pause, cancel) = (Wish::Run, Wish::Pause, Wish::Cancel);
    let shut = |mailbox, job| closed(mailbox, Some(job));
    // The wish, the end, an open message, the last attempt. Then the answer, the code that the mailbox shows, the seconds until the next try.
    #[rustfmt::skip]
    let cases = [
        (run, done, false, false, shut(M::Completed, J::Completed), None, 0),
        (run, done, true, false, Ended::Ready, None, 5),
        (run, done, true, true, shut(M::Failed, J::Failed), gave_up, 0),
        (run, failed, true, false, shut(M::Failed, J::Failed), named, 0),
        (run, back, true, true, Ended::Ready, None, 0),
        (run, retry, false, false, Ended::Ready, named, 60), // why it waits
        (run, retry, true, true, shut(M::Failed, J::Failed), unreachable, 0),
        (pause, done, false, false, Ended::Held, None, 0),
        (pause, failed, false, false, Ended::Held, None, 0),
        (pause, back, true, false, Ended::Held, None, 0),
        (pause, retry, true, true, Ended::Held, None, 0),
        (cancel, done, false, false, shut(M::Completed, J::Cancelled), None, 0),
        (cancel, done, true, false, shut(M::Cancelled, J::Cancelled), None, 0),
        (cancel, failed, false, false, shut(M::Failed, J::Cancelled), named, 0),
        (cancel, back, false, false, shut(M::Cancelled, J::Cancelled), None, 0),
        (cancel, retry, true, true, shut(M::Cancelled, J::Cancelled), None, 0),
    ];
    for (wish, how, open, last, expected, code, seconds) in cases {
        let case = format!("{wish:?} {how:?}, open: {open}, last: {last}");
        let job = approved(&db, &[A]).await;
        if last {
            sql(
                &db,
                "update work set max_attempts = 1 where kind = 'mailbox'",
            )
            .await;
        }
        let lease = claim(&db).await.unwrap();
        let (_, rows) = seed(&db, &lease, 3).await;
        migrated(&db, &lease, rows[0]).await;
        skipped(&db, &lease, rows[1]).await;
        if !open {
            migrated(&db, &lease, rows[2]).await;
        }
        sql(
            &db,
            "update mailboxes set msgs_per_min = 9, current_folder = '[\"Inbox\"]', throttled_until = now()",
        )
        .await;
        match wish {
            Wish::Run => {}
            Wish::Pause => drop(db.store.pause(db.me, job).await.unwrap()),
            Wish::Cancel => drop(db.store.cancel(db.me, job).await.unwrap()),
        }
        assert_eq!(end(&db, &lease, how).await, expected, "{case}");

        let mailbox = db.store.mailboxes(db.me, job).await.unwrap().remove(0);
        let stored = mailbox.error_code.as_ref().map(ErrorCode::as_str);
        assert_eq!(stored, code, "{case}");
        let counts = (
            mailbox.counts.total,
            mailbox.counts.migrated,
            mailbox.counts.skipped,
        );
        assert_eq!(counts, (3, 2 - i32::from(open), 1), "{case}");
        let quiet = "select msgs_per_min, current_folder, throttled_until from mailboxes";
        assert_eq!(ask(&db, quiet).await, "0,,", "{case}");
        let wait = "select greatest(ceil(extract(epoch from run_at - now())), 0)::int from work where kind = 'mailbox' and state = 'ready'";
        let (item, due) = match expected {
            Ended::Ready => ("ready", seconds.to_string()),
            Ended::Held => ("held", "-".into()),
            // A dead item stays for the operator.
            _ if last && wish == Wish::Run => ("dead", "-".into()),
            _ => ("done", "-".into()),
        };
        let state = "select state from work where kind = 'mailbox'";
        assert_eq!(ask(&db, state).await, item, "{case}");
        assert_eq!(ask(&db, wait).await, due, "{case}");

        // The lease is gone, so the same worker can do nothing more.
        let before = snapshot(&db).await;
        assert_eq!(end(&db, &lease, how).await, Ended::Lost, "{case}");
        assert_eq!(snapshot(&db).await, before, "{case}");
        sql(&db, "delete from jobs").await;
        assert_eq!(end(&db, &lease, how).await, Ended::Lost, "{case}");
    }
}

async fn skipped(db: &Db, lease: &Leased, row: i64) {
    let mut tx = queue::fenced(db.store.pool(), lease)
        .await
        .unwrap()
        .unwrap();
    let code = code("engine:too-large");
    let outcome = Outcome::Skipped(&code);
    assert!(
        ledger::finish_row(&mut tx, row, lease.run_no, outcome)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_refused_folder_makes_the_mailbox_partial() {
    let db = db().await;
    let job = approved(&db, &[A]).await;
    let lease = claim(&db).await.unwrap();
    let (folder, rows) = seed(&db, &lease, 1).await;
    migrated(&db, &lease, rows[0]).await;
    let refused = code("imap:command-no");
    let mut tx = db.store.pool().begin().await.unwrap();
    ledger::folder_refused(&mut tx, folder, lease.run_no, &refused)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let ended = end(&db, &lease, End::Done).await;
    let partial = closed(MailboxStatus::Partial, Some(JobStatus::Partial));
    assert_eq!(ended, partial);
    let mailbox = db.store.mailboxes(db.me, job).await.unwrap().remove(0);
    assert_eq!(mailbox.error_code, Some(refused));
}

/// The code is the first that fits. New mail at the source alone leaves the mailbox Completed. It goes before a refused
/// folder, which has its own error on its row.
#[tokio::test]
async fn the_check_decides_how_a_mailbox_ends() {
    use MailboxStatus::{Completed, Partial};
    let (refused, lost, unknown, new) = (
        "imap:command-no",
        "engine:missing-at-destination",
        "engine:not-checked",
        "engine:source-changed",
    );
    // A refused folder, a missing copy, a folder without a number, one with an old number, new mail, a failed message.
    for (case, status, expected) in [
        ([false, false, false, false, false, false], Completed, None),
        (
            [false, false, false, false, true, false],
            Completed,
            Some(new),
        ),
        (
            [false, true, false, false, false, false],
            Partial,
            Some(lost),
        ),
        ([false, true, true, false, true, false], Partial, Some(lost)),
        (
            [false, false, true, false, false, false],
            Partial,
            Some(unknown),
        ),
        (
            [false, false, true, false, true, true],
            Partial,
            Some(unknown),
        ),
        // Of a run before this one: it says nothing.
        (
            [false, false, false, true, false, false],
            Partial,
            Some(unknown),
        ),
        ([true, true, true, true, true, true], Partial, Some(lost)),
        (
            [true, true, true, true, false, true],
            Partial,
            Some(refused),
        ),
        ([true, false, false, false, true, false], Partial, Some(new)),
        ([false, false, false, false, true, true], Partial, Some(new)),
        ([false, false, false, false, false, true], Partial, None),
    ] {
        let db = db().await;
        let job = approved(&db, &[A]).await;
        let lease = claim(&db).await.unwrap();
        let (_, rows) = seed(&db, &lease, 1).await;
        migrated(&db, &lease, rows[0]).await;
        sql(&db, "update mailboxes set status = 'Running'").await;
        for (is_so, change) in case.into_iter().zip([
            "update folders set error_code = 'imap:command-no'",
            "update folders set dest_missing = 1",
            "insert into folders (mailbox_id, source_path, native, dest_path)
             values ($1, '[\"New\"]', 'New', '[\"New\"]')",
            "insert into folders (mailbox_id, source_path, native, dest_path, verified_run, dest_missing)
             values ($1, '[\"Old\"]', 'Old', '[\"Old\"]', 0, 1)",
            include_str!("../src/sql/note_source_changed.sql"),
            "update ledger set status = 'Failed', error_code = 'imap:bad-body'",
        ]) {
            let mailbox = db.store.mailboxes(db.me, job).await.unwrap().remove(0).id;
            if is_so {
                sql(&db, &change.replace("$1", &format!("'{mailbox}'"))).await;
            }
        }
        let ended = end(&db, &lease, End::Done).await;
        let how = if status == Completed {
            JobStatus::Completed
        } else {
            JobStatus::Partial
        };
        assert_eq!(ended, closed(status, Some(how)), "{case:?}");
        let mailbox = db.store.mailboxes(db.me, job).await.unwrap().remove(0);
        let stored = mailbox.error_code.as_ref().map(ErrorCode::as_str);
        assert_eq!(stored, expected, "{case:?}");
        // A note that comes late leaves an ended mailbox as it is.
        let note = include_str!("../src/sql/note_source_changed.sql");
        let id = format!("'{}'", mailbox.id);
        assert_eq!(sql(&db, &note.replace("$1", &id)).await, 0);
    }
}

#[tokio::test]
async fn fail_dead_closes_what_dead_work_left_open_in_this_run_only() {
    use MailboxStatus as M;
    let db = db().await;
    // A scan whose worker died three times.
    let scan = in_status(&db, JobStatus::PreFlight).await;
    sql(&db, "update work set state = 'dead'").await;
    control::fail_dead(&db.store).await.unwrap();
    let draft = db.store.job(db.me, scan).await.unwrap();
    assert_eq!(draft.status, JobStatus::Draft);
    assert_eq!(draft.error_code, Some(code(GAVE_UP)));

    // The last mailbox of a job dies: its numbers are saved and the job ends.
    let job = approved(&db, &[A]).await;
    let lease = claim(&db).await.unwrap();
    let (_, rows) = seed(&db, &lease, 2).await;
    migrated(&db, &lease, rows[0]).await;
    let die = "update work set state = 'dead', lease_token = null, lease_owner = null, lease_until = null where state = 'leased'";
    sql(&db, die).await;
    control::fail_dead(&db.store).await.unwrap();
    assert_eq!(status(&db, job).await, JobStatus::Failed);
    let counts = "select total, migrated from mailboxes where status = 'Failed'";
    assert_eq!(ask(&db, counts).await, "2,1");

    // `fail_dead` sees a dead item, and waits for a user who starts the next run.
    db.store.rerun(db.me, job).await.unwrap();
    claim(&db).await.unwrap();
    sql(&db, die).await;
    let mut user = db.pool.begin().await.unwrap();
    sqlx::query("update jobs set run_no = run_no + 1 where status = 'Running'")
        .execute(&mut *user)
        .await
        .unwrap();
    let (dead, ()) = tokio::join!(control::fail_dead(&db.store), async {
        waiting(&db, 1).await;
        user.commit().await.unwrap();
    });
    dead.unwrap();
    assert_eq!(mailboxes(&db, job).await, [M::Running]);
    assert_eq!(status(&db, job).await, JobStatus::Running);
}

#[tokio::test]
async fn an_error_at_one_dead_item_does_not_stop_the_others() {
    let db = db().await;
    let mut jobs = Vec::new();
    for pair in [A, B, C] {
        jobs.push(approved(&db, &[pair]).await);
    }
    sql(&db, "update work set state = 'dead' where kind = 'mailbox'").await;
    let [first, broken, last] = jobs[..] else {
        panic!("three jobs");
    };
    sql(
        &db,
        "create function refuse() returns trigger language plpgsql as $$ begin raise exception 'canary-text'; end $$",
    )
    .await;
    let trigger = format!(
        "create trigger refuse before update on mailboxes for each row when (old.job_id = '{broken}') execute function refuse()"
    );
    sql(&db, &trigger).await;

    let log = Log::default();
    {
        let _guard = log.catch();
        control::fail_dead(&db.store).await.unwrap();
    }
    for (job, expected) in [
        (first, JobStatus::Failed),
        (broken, JobStatus::Running),
        (last, JobStatus::Failed),
    ] {
        assert_eq!(status(&db, job).await, expected);
    }
    let lines = log.text();
    let lines: Vec<_> = lines
        .lines()
        .filter(|line| line.contains("dead work"))
        .collect();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains(&broken.to_string()) && lines[0].contains("P0001"));
    assert!(!log.text().contains("canary-text"));

    // The next round finds it again.
    sql(&db, "drop trigger refuse on mailboxes").await;
    control::fail_dead(&db.store).await.unwrap();
    assert_eq!(status(&db, broken).await, JobStatus::Failed);
}

#[tokio::test]
async fn a_cancelled_mailbox_shows_no_old_progress() {
    let db = db().await;
    let job = approved(&db, &[A]).await;
    claim_for(&db, Some(job), Duration::from_millis(1))
        .await
        .unwrap();
    sql(
        &db,
        "update mailboxes set msgs_per_min = 9, current_folder = '[\"Inbox\"]', throttled_until = now()",
    )
    .await;
    // The worker is gone.
    sleep(Duration::from_millis(20)).await;
    let cancelled = db.store.cancel(db.me, job).await.unwrap();
    assert_eq!(cancelled.status, JobStatus::Cancelled);
    let progress = "select status, msgs_per_min, current_folder, throttled_until from mailboxes";
    assert_eq!(ask(&db, progress).await, "Cancelled,0,,");
}
