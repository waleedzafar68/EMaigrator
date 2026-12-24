#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{sync::Arc, time::Duration};

use common::{
    Db, Fake, account, approved, awaiting, db, engine, finished, graph, imap, msg, ready,
    run_to_end, scope, snapshot, store,
};
use emaigrator_core::{Access, ErrorCode, FolderPath, JobStatus, MailboxStatus, RetentionSettings};
use emaigrator_engine::{Page, Scope, StoreError, sweep};
use sqlx::AssertSqlSafe;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const A: (&str, &str) = ("a@old.example.com", "x@new.example.com");
const B: (&str, &str) = ("b@old.example.com", "y@new.example.com");
const C: (&str, &str) = ("c@old.example.com", "z@new.example.com");
const D: (&str, &str) = ("d@old.example.com", "w@new.example.com");
const INBOX: &[&str] = &["Inbox"];

/// A first column of one row, as text. `$1` is the job.
async fn ask(db: &Db, sql: &str, job: Uuid) -> String {
    let query = sqlx::query_scalar(AssertSqlSafe(format!("select ({sql})::text")));
    let found: Option<String> = query.bind(job).fetch_one(&db.pool).await.unwrap();
    found.unwrap_or_default()
}

async fn sql(db: &Db, sql: &str, job: Uuid) {
    let query = sqlx::query(AssertSqlSafe(sql.to_owned())).bind(job);
    query.execute(&db.pool).await.unwrap();
}

async fn secrets(db: &Db, job: Uuid) -> String {
    ask(
        db,
        "select count(*) from credentials where job_id = $1",
        job,
    )
    .await
}

async fn rows(db: &Db, job: Uuid, table: &str) -> String {
    let count = format!(
        "select count(*) from {table} t join mailboxes m on m.id = t.mailbox_id where m.job_id = $1"
    );
    ask(db, &count, job).await
}

async fn sweep_now(db: &Db) {
    sweep(&db.store, RetentionSettings::default())
        .await
        .unwrap();
}

/// A source with two messages in `Inbox` for each of these accounts.
fn mail(accounts: &[&str]) -> Arc<Fake> {
    let fake = Fake::new();
    for account in accounts {
        fake.put(account, INBOX, vec![msg(1), msg(2)]);
    }
    fake
}

/// `approved`, with this scope instead of the one of `ready`.
async fn with_scope(db: &Db, pairs: &[(&str, &str)], edit: impl FnOnce(&mut Scope)) -> Uuid {
    let job = ready(db, pairs).await;
    let mut wanted = scope(pairs);
    edit(&mut wanted);
    db.store.set_scope(db.me, job, wanted).await.unwrap();
    awaiting(db, job, vec![]).await;
    db.store.approve(db.me, job, vec![]).await.unwrap();
    job
}

/// `renew_secret` for each secret that the job misses.
async fn renew(db: &Db, job: Uuid) {
    for missing in db.store.missing_secrets(db.me, job).await.unwrap() {
        let mailbox = missing.mailbox.as_ref();
        let renewed = db
            .store
            .renew_secret(db.me, job, missing.side, mailbox, "new".into());
        renewed.await.unwrap();
    }
}

async fn status(db: &Db, job: Uuid) -> JobStatus {
    db.store.job(db.me, job).await.unwrap().status
}

fn assert_not_ready<T: std::fmt::Debug>(result: &Result<T, StoreError>, code: &str) {
    assert!(
        matches!(result, Err(StoreError::NotReady(found)) if *found == code),
        "{result:?}, not {code}"
    );
}

/// Each row writes down the transaction that changed it.
async fn record_transactions(db: &Db) {
    let setup = "create table seen (at text, tx bigint);
        create function seen() returns trigger language plpgsql as
            $$ begin insert into seen values (tg_table_name, txid_current()); return null; end $$;
        create trigger seen after update of finished_at on jobs
            for each row when (new.finished_at is not null) execute function seen();
        create trigger seen after delete on credentials for each row execute function seen();";
    sqlx::raw_sql(setup).execute(&db.pool).await.unwrap();
}

#[tokio::test]
async fn g24_secrets_are_deleted_when_the_job_ends() {
    let (db, fake) = (db().await, mail(&[A.0, B.0]));
    let job = with_scope(&db, &[A], |scope| scope.keep_secrets_until = None).await;
    record_transactions(&db).await;
    assert_eq!(secrets(&db, job).await, "2");
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(secrets(&db, job).await, "0");
    // The end of the job and both deletes are one commit.
    let seen =
        "select concat(count(*), ' in ', count(distinct tx)) from seen where $1::uuid is not null";
    assert_eq!(ask(&db, seen, job).await, "3 in 1");

    let before = snapshot(&db).await;
    assert_not_ready(&db.store.rerun(db.me, job).await, "CONNECTION_NOT_TESTED");
    assert_eq!(snapshot(&db).await, before);

    renew(&db, job).await;
    let again = db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(again.status, JobStatus::Running);
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(secrets(&db, job).await, "0");

    let kept = with_scope(&db, &[B], |_| {}).await;
    assert_eq!(run_to_end(&db, &fake, kept).await, JobStatus::Completed);
    assert_eq!(secrets(&db, kept).await, "2");
    let again = db.store.rerun(db.me, kept).await.unwrap();
    assert_eq!(again.status, JobStatus::Running);
    assert_eq!(run_to_end(&db, &fake, kept).await, JobStatus::Completed);
    let passed = "update jobs set keep_secrets_until = now() - interval '1 minute' where id = $1";
    sql(&db, passed, kept).await;
    sweep_now(&db).await;
    assert_eq!(secrets(&db, kept).await, "0");
}

#[tokio::test]
async fn a_renewed_secret_waits_one_day_for_its_run() {
    let (db, fake) = (db().await, mail(&[A.0]));
    let job = with_scope(&db, &[A], |scope| scope.keep_secrets_until = None).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    for connection in [imap(A.0), graph()] {
        let renewed = db.store.renew_secret(
            db.me,
            job,
            connection.side,
            None,
            connection.secret.unwrap(),
        );
        renewed.await.unwrap();
    }
    sweep_now(&db).await;
    assert_eq!(secrets(&db, job).await, "2");

    let ended = "update jobs set finished_at = now() - interval '3 days' where id = $1";
    sql(&db, ended, job).await;
    let stored =
        "update credentials set created_at = now() - interval '25 hours' where job_id = $1";
    sql(&db, stored, job).await;
    sweep_now(&db).await;
    assert_eq!(secrets(&db, job).await, "0");
}

#[tokio::test]
async fn a_job_left_alone_loses_its_secrets_after_30_days() {
    let (db, fake) = (db().await, mail(&[C.0]));
    let draft = ready(&db, &[A]).await;
    let waiting = ready(&db, &[B]).await;
    awaiting(&db, waiting, vec![]).await;
    let long = approved(&db, &[C]).await;
    db.store.pause(db.me, long).await.unwrap();
    let short = approved(&db, &[D]).await;
    db.store.pause(db.me, short).await.unwrap();

    let stored =
        "update credentials set created_at = now() - interval '31 days' where $1::uuid is not null";
    sql(&db, stored, draft).await;
    for (job, days) in [(long, 31), (short, 1)] {
        let paused =
            format!("update jobs set paused_at = now() - interval '{days} days' where id = $1");
        sql(&db, &paused, job).await;
    }
    sweep_now(&db).await;
    for (job, left) in [(draft, "0"), (waiting, "0"), (long, "0"), (short, "2")] {
        assert_eq!(secrets(&db, job).await, left);
    }

    let approval = db.store.approve(db.me, waiting, vec![]).await;
    assert_not_ready(&approval, "CONNECTION_NOT_TESTED");

    db.store.resume(db.me, long).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, long).await, JobStatus::Failed);
    let mailbox = &db.store.mailboxes(db.me, long).await.unwrap()[0];
    assert_eq!(mailbox.status, MailboxStatus::Failed);
    assert_eq!(
        mailbox.error_code,
        Some(ErrorCode::new("engine:secret-unreadable"))
    );
    renew(&db, long).await;
    db.store.rerun(db.me, long).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, long).await, JobStatus::Completed);

    for connection in [imap(A.0), graph()] {
        let saved = db.store.set_connection(db.me, draft, connection);
        saved.await.unwrap();
    }
    let stored = "update credentials set created_at = now() - interval '29 days' where job_id = $1";
    sql(&db, stored, draft).await;
    sweep_now(&db).await;
    assert_eq!(secrets(&db, draft).await, "2");
}

/// Every ledger row of the job, as one hash.
async fn ledger_of(db: &Db, job: Uuid) -> String {
    let hash = "select md5(string_agg(l::text, '' order by l.id)) from ledger l
        join mailboxes m on m.id = l.mailbox_id where m.job_id = $1";
    ask(db, hash, job).await
}

/// The job ended this many days ago.
async fn ended(db: &Db, job: Uuid, days: u32) {
    let ended =
        format!("update jobs set finished_at = now() - interval '{days} days' where id = $1");
    sql(db, &ended, job).await;
}

/// A statement of the sweep waits for a row that the test holds.
async fn waits_for_a_lock(db: &Db) {
    let waiting = "select count(*) from pg_stat_activity
        where datname = current_database() and wait_event_type = 'Lock'";
    let came = async {
        loop {
            let count: i64 = sqlx::query_scalar(waiting)
                .fetch_one(&db.pool)
                .await
                .unwrap();
            if count > 0 {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    };
    let came = timeout(Duration::from_secs(10), came).await;
    assert!(came.is_ok(), "nothing waits for the lock");
}

#[tokio::test]
async fn g85_old_ledger_rows_are_deleted_and_subjects_cleared() {
    let (db, fake) = (db().await, mail(&[A.0, B.0, C.0]));
    let mut jobs = Vec::new();
    for pair in [A, B, C] {
        let job = with_scope(&db, &[pair], |scope| scope.store_subjects = true).await;
        assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
        jobs.push(job);
    }
    let [old, young, again] = jobs[..] else {
        unreachable!()
    };
    let subjects = "select count(l.subject) from ledger l join mailboxes m on m.id = l.mailbox_id where m.job_id = $1";
    assert_eq!(ask(&db, subjects, young).await, "2");
    let before = format!("{:?}", db.store.mailboxes(db.me, old).await.unwrap());
    let all = ledger_of(&db, again).await;
    ended(&db, old, 91).await;
    ended(&db, young, 89).await;
    ended(&db, again, 91).await;
    for (row, days) in [("min", 31), ("max", 29)] {
        let aged = format!(
            "update ledger set updated_at = now() - interval '{days} days' where id =
             (select {row}(l.id) from ledger l join mailboxes m on m.id = l.mailbox_id where m.job_id = $1)"
        );
        sql(&db, &aged, young).await;
    }

    // The third job ends anew between the list of old jobs and its turn.
    let mut run = db.pool.begin().await.unwrap();
    sqlx::query("update jobs set finished_at = now() where id = $1")
        .bind(again)
        .execute(&mut *run)
        .await
        .unwrap();
    let store = db.store.clone();
    let round = tokio::spawn(async move { sweep(&store, RetentionSettings::default()).await });
    waits_for_a_lock(&db).await;
    run.commit().await.unwrap();
    round.await.unwrap().unwrap();

    assert_eq!(rows(&db, old, "ledger").await, "0");
    assert_eq!(rows(&db, old, "folders").await, "0");
    let gone = db.store.job(db.me, old).await.unwrap();
    assert!(gone.data_deleted_at.is_some());
    assert_eq!(
        format!("{:?}", db.store.mailboxes(db.me, old).await.unwrap()),
        before
    );

    assert_eq!(rows(&db, young, "ledger").await, "2");
    let kept = "select string_agg(coalesce(l.subject, 'gone'), ', ' order by l.id) from ledger l
        join mailboxes m on m.id = l.mailbox_id where m.job_id = $1";
    assert_eq!(ask(&db, kept, young).await, "gone, Subject 2");
    let young = db.store.job(db.me, young).await.unwrap();
    assert!(young.data_deleted_at.is_none());

    assert_eq!(ledger_of(&db, again).await, all);

    // A job that cannot be deleted does not keep the old secrets in the database.
    let refuse = "create function refuse() returns trigger language plpgsql as
            $$ begin raise exception 'no'; end $$;
        create trigger refuse before update on jobs
            for each row when (new.data_deleted_at is not null) execute function refuse();";
    sqlx::raw_sql(refuse).execute(&db.pool).await.unwrap();
    ended(&db, again, 91).await;
    let passed = "update jobs set keep_secrets_until = now() - interval '1 minute' where id = $1";
    sql(&db, passed, young.id).await;
    let stored =
        "update credentials set created_at = now() - interval '100 days' where job_id = $1";
    sql(&db, stored, young.id).await;
    let round = sweep(&db.store, RetentionSettings::default()).await;
    assert!(round.is_err(), "{round:?}");
    assert_eq!(secrets(&db, young.id).await, "0");
}

#[tokio::test]
async fn g97_purge_works_on_a_job_made_by_the_shipped_functions() {
    let (db, fake) = (db().await, mail(&[A.0, B.0, C.0, D.0]));
    let job = with_scope(&db, &[A, B], |scope| scope.keep_secrets_until = None).await;
    // One of them is the password of the second pair.
    assert_eq!(secrets(&db, job).await, "3");
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(secrets(&db, job).await, "0");

    let cancelled = with_scope(&db, &[C, D], |scope| scope.keep_secrets_until = None).await;
    assert_eq!(secrets(&db, cancelled).await, "3");
    let block = fake.block("open Inbox 1");
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine(&db, &fake).run(stop.clone()));
    block.reached().await;
    db.store.cancel(db.me, cancelled).await.unwrap();
    drop(block);
    assert_eq!(finished(&db, cancelled).await, JobStatus::Cancelled);
    stop.cancel();
    run.await.unwrap().unwrap();
    assert_eq!(secrets(&db, cancelled).await, "0");
}

#[tokio::test]
async fn ops_new_15_one_job_command_changes_no_old_row() {
    let (db, fake) = (db().await, mail(&[A.0, B.0]));
    let old = with_scope(&db, &[A], |scope| scope.store_subjects = true).await;
    assert_eq!(run_to_end(&db, &fake, old).await, JobStatus::Completed);
    ended(&db, old, 91).await;
    let aged =
        "update ledger set updated_at = now() - interval '91 days' where $1::uuid is not null";
    sql(&db, aged, old).await;
    let before = ledger_of(&db, old).await;
    assert_ne!(before, "");

    // What a command for one job does.
    let store = store(&db.pool).await;
    store.migrate().await.unwrap();
    store.ready().await.unwrap();
    let second = approved(&db, &[B]).await;
    store.job(db.me, second).await.unwrap();
    store
        .jobs(db.me, None, None, Page::default())
        .await
        .unwrap();
    store.mailboxes(db.me, second).await.unwrap();
    let run = engine(&db, &fake).run_job(second, CancellationToken::new());
    assert_eq!(run.await.unwrap(), JobStatus::Completed);
    assert_eq!(ledger_of(&db, old).await, before);

    // `run` does sweep, and `stop` ends a sweep that waits.
    let mut holder = db.pool.begin().await.unwrap();
    sqlx::query("select id from jobs where id = $1 for update")
        .bind(old)
        .execute(&mut *holder)
        .await
        .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(engine(&db, &fake).run(stop.clone()));
    waits_for_a_lock(&db).await;
    stop.cancel();
    let ended = timeout(Duration::from_secs(5), run).await;
    ended.expect("the sweep holds `run` back").unwrap().unwrap();
    holder.rollback().await.unwrap();

    let stop = CancellationToken::new();
    let run = tokio::spawn(engine(&db, &fake).run(stop.clone()));
    let swept = async {
        while rows(&db, old, "ledger").await != "0" {
            sleep(Duration::from_millis(10)).await;
        }
    };
    let swept = timeout(Duration::from_secs(10), swept).await;
    swept.expect("`run` never swept");
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn delete_data_keeps_only_the_job_and_its_counts() {
    let (db, fake) = (db().await, mail(&[A.0]));
    let trash = FolderPath(vec!["Trash".to_owned()]);
    let job = with_scope(&db, &[A], |scope| scope.exclude = vec![trash.clone()]).await;
    let running = db.store.delete_data(db.me, job).await;
    assert!(
        matches!(running, Err(StoreError::InvalidState(JobStatus::Running))),
        "{running:?}"
    );
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    let fix = "insert into folder_fixes (mailbox_id, source_path, action)
        select id, '[\"Inbox\"]', 'SanitizeFolderName' from mailboxes where job_id = $1";
    sql(&db, fix, job).await;
    let found = db.store.job(db.me, job).await.unwrap();
    assert!(found.plan.is_some());
    assert_eq!(found.exclude, [trash]);
    for table in ["ledger", "folders", "folder_fixes"] {
        assert_ne!(rows(&db, job, table).await, "0", "{table}");
    }
    assert_eq!(secrets(&db, job).await, "2");
    let before = format!("{:?}", db.store.mailboxes(db.me, job).await.unwrap());

    let stranger = Access::Tenant(common::tenant(&db.pool).await);
    let other = db.store.delete_data(stranger, job).await;
    assert!(matches!(other, Err(StoreError::NotFound)), "{other:?}");

    db.store.delete_data(db.me, job).await.unwrap();
    for table in ["ledger", "folders", "folder_fixes"] {
        assert_eq!(rows(&db, job, table).await, "0", "{table}");
    }
    assert_eq!(secrets(&db, job).await, "0");
    let found = db.store.job(db.me, job).await.unwrap();
    assert!(found.data_deleted_at.is_some() && found.plan.is_none());
    assert!(found.include.is_empty() && found.exclude.is_empty());
    assert_eq!(found.status, JobStatus::Completed);
    let after = format!("{:?}", db.store.mailboxes(db.me, job).await.unwrap());
    assert_eq!(after, before);

    assert_not_ready(&db.store.delete_data(db.me, job).await, "DATA_DELETED");
    assert_not_ready(&db.store.rerun(db.me, job).await, "DATA_DELETED");
    let owner = account(A.0);
    let renewed = db
        .store
        .renew_secret(db.me, job, imap(A.0).side, Some(&owner), "new".into());
    assert_not_ready(&renewed.await, "DATA_DELETED");
}

/// The mails of the job and the items that will send them.
async fn mails(db: &Db, job: Uuid) -> (String, String) {
    let rows = "select string_agg(run_no || ' ' || status, ', ' order by run_no) from job_emails where job_id = $1";
    let items = "select count(*) from work where job_id = $1 and kind = 'email'";
    (ask(db, rows, job).await, ask(db, items, job).await)
}

#[tokio::test]
async fn each_run_queues_one_finish_mail() {
    let (db, fake) = (db().await, mail(&[A.0]));
    let job = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(mails(&db, job).await, ("1 Completed".into(), "1".into()));
    db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    let both = "1 Completed, 2 Completed";
    assert_eq!(mails(&db, job).await, (both.into(), "2".into()));

    let never = ready(&db, &[B]).await;
    awaiting(&db, never, vec![]).await;
    db.store.cancel(db.me, never).await.unwrap();
    assert_eq!(status(&db, never).await, JobStatus::Cancelled);
    assert_eq!(mails(&db, never).await, (String::new(), "0".into()));
}
