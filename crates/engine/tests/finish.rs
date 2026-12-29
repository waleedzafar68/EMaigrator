#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{sync::Arc, time::Duration};

use common::{
    Db, FAST, Fake, Log, account, approved, awaiting, db, engine, finished, graph, imap, msg,
    ready, run_to_end, scope, snapshot, store,
};
use emaigrator_core::{
    Access, EngineSettings, ErrorClass, ErrorCode, FolderPath, JobStatus, MailError, MailboxStatus,
    RetentionSettings, Side,
};
use emaigrator_engine::{
    Engine, LEASE, Page, Scope, StoreError,
    control::{self, End},
    keep, queue, sweep,
};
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
    db.store.approve(db.me, job, 1, vec![]).await.unwrap();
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

/// A sign-in or a message that the server refuses for good.
fn refused() -> MailError {
    MailError {
        class: ErrorClass::Fatal,
        code: ErrorCode::new("imap:auth-failed"),
    }
}

/// The secrets of this finished job are due.
async fn due(db: &Db, job: Uuid) {
    renew(db, job).await;
    let passed = "update jobs set keep_secrets_until = now() - interval '1 minute' where id = $1";
    sql(db, passed, job).await;
    let stored =
        "update credentials set created_at = now() - interval '100 days' where job_id = $1";
    sql(db, stored, job).await;
}

/// Each statement of this kind fails from now on, until `allow`.
async fn refuse(db: &Db, event: &str) {
    let trigger = format!(
        "create or replace function refuse() returns trigger language plpgsql as
            $$ begin raise exception 'no'; end $$;
         create trigger refuse before {event} execute function refuse();"
    );
    sqlx::raw_sql(AssertSqlSafe(trigger))
        .execute(&db.pool)
        .await
        .unwrap();
}

async fn allow(db: &Db, table: &str) {
    let drop = format!("drop trigger refuse on {table}");
    sqlx::query(AssertSqlSafe(drop))
        .execute(&db.pool)
        .await
        .unwrap();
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

    // A run that is being started keeps its secrets: the sweep comes between the check and the commit.
    due(&db, kept).await;
    let hold = "create function held() returns trigger language plpgsql as
            $$ begin perform pg_advisory_xact_lock(1); return new; end $$;
        create trigger held before insert on work for each row execute function held();";
    sqlx::raw_sql(hold).execute(&db.pool).await.unwrap();
    let mut gate = db.pool.begin().await.unwrap();
    sqlx::query("select pg_advisory_xact_lock(1)")
        .execute(&mut *gate)
        .await
        .unwrap();
    let (store, me) = (db.store.clone(), db.me);
    let rerun = tokio::spawn(async move { store.rerun(me, kept).await });
    waits_for_a_lock(&db).await;
    sweep_now(&db).await;
    gate.commit().await.unwrap();
    assert_eq!(rerun.await.unwrap().unwrap().status, JobStatus::Running);
    assert_eq!(secrets(&db, kept).await, "2");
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

    let approval = db.store.approve(db.me, waiting, 1, vec![]).await;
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

    // A Draft whose secret the sweep took must be given one again. The passwords of its pairs stay.
    let batch = ready(&db, &[A, B]).await;
    let stored = "update credentials set created_at = now() - interval '31 days'
        where job_id = $1 and mailbox_id is null";
    sql(&db, stored, batch).await;
    sweep_now(&db).await;
    assert_eq!(secrets(&db, batch).await, "1");
    for connection in [imap(A.0), graph()] {
        let mut silent = connection.clone();
        silent.secret = None;
        let kept = db.store.set_connection(db.me, batch, silent).await;
        assert_not_ready(&kept, "VALIDATION_FAILED");
        let saved = db.store.set_connection(db.me, batch, connection);
        saved.await.unwrap();
    }
    assert_eq!(secrets(&db, batch).await, "3");
    // Only the password of a pair is gone: the one of the connection is there to keep.
    let stored = "update credentials set created_at = now() - interval '31 days'
        where job_id = $1 and mailbox_id is not null";
    sql(&db, stored, batch).await;
    sweep_now(&db).await;
    assert_eq!(secrets(&db, batch).await, "2");
    let mut silent = imap(A.0);
    silent.secret = None;
    let kept = db.store.set_connection(db.me, batch, silent).await;
    kept.unwrap();
}

/// Its program was killed. Work done lately keeps the secrets, however old they are.
#[tokio::test]
async fn a_run_that_nobody_went_on_with_loses_its_secrets_after_30_days() {
    let (db, fake) = (db().await, mail(&[A.0]));
    let pool = db.store.pool();
    let claimed = async |job| {
        let claimed = queue::claim(pool, "w", LEASE, Some(job)).await;
        claimed.unwrap().unwrap()
    };
    let mut conn = pool.acquire().await.unwrap();
    let given_back = approved(&db, &[A]).await;
    let lease = claimed(given_back).await;
    queue::release(&mut conn, &lease).await.unwrap().unwrap();
    // One mailbox is done, the other one still waits.
    let half = approved(&db, &[B, C]).await;
    let lease = claimed(half).await;
    queue::complete(&mut conn, &lease).await.unwrap().unwrap();
    // The run after it found its lease over, and took it away.
    let taken = approved(&db, &[D]).await;
    claimed(taken).await;
    let over = "update work set lease_until = now() - interval '1 s' where job_id = $1";
    sql(&db, over, taken).await;
    let next = approved(&db, &[("e@old.example.com", D.1)]).await;
    assert_eq!(queue::free_lane(pool, next).await.unwrap(), 1);

    let jobs = [(given_back, "2"), (half, "3"), (taken, "2")];
    for (job, _) in jobs {
        for old in [
            "update credentials set created_at = now() - interval '31 days' where job_id = $1",
            "update work set run_at = now() - interval '31 days' where job_id = $1",
            // The scan before the run was long ago too.
            "update work set lease_until = now() - interval '31 days' where job_id = $1 and kind = 'preflight'",
        ] {
            sql(&db, old, job).await;
        }
    }
    sweep_now(&db).await;
    for (job, all) in jobs {
        assert_eq!(secrets(&db, job).await, all);
    }

    let old = "update work set lease_until = lease_until - interval '31 days' where job_id = $1";
    for (job, _) in jobs {
        sql(&db, old, job).await;
    }
    sweep_now(&db).await;
    for (job, _) in jobs {
        assert_eq!(secrets(&db, job).await, "0");
    }

    // Who goes on with it is told, and gives them again.
    assert_eq!(run_to_end(&db, &fake, given_back).await, JobStatus::Failed);
    let mailbox = &db.store.mailboxes(db.me, given_back).await.unwrap()[0];
    let code = Some(ErrorCode::new("engine:secret-unreadable"));
    assert_eq!(mailbox.error_code, code);
    let missing = db.store.missing_secrets(db.me, given_back).await.unwrap();
    let sides: Vec<_> = missing.iter().map(|entry| entry.side).collect();
    assert_eq!(sides, [Side::From, Side::To]);
    renew(&db, given_back).await;
    db.store.rerun(db.me, given_back).await.unwrap();
    assert_eq!(
        run_to_end(&db, &fake, given_back).await,
        JobStatus::Completed
    );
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
    let (db, fake) = (db().await, mail(&[A.0, B.0, C.0, D.0]));
    // Only the first job meets this: it ends Failed.
    fake.fail("open Inbox 2", 1, refused());
    let mut jobs = Vec::new();
    for (pair, end) in [
        (A, JobStatus::Failed),
        (B, JobStatus::Completed),
        (C, JobStatus::Completed),
        (D, JobStatus::Completed),
    ] {
        let job = with_scope(&db, &[pair], |scope| scope.store_subjects = true).await;
        assert_eq!(run_to_end(&db, &fake, job).await, end);
        jobs.push(job);
    }
    let [old, young, again, spare] = jobs[..] else {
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

    // The third job ends anew between the list of old jobs and its turn. The due secrets are gone by then.
    due(&db, young).await;
    let mut run = db.pool.begin().await.unwrap();
    sqlx::query("update jobs set finished_at = now() where id = $1")
        .bind(again)
        .execute(&mut *run)
        .await
        .unwrap();
    let store = db.store.clone();
    let round = tokio::spawn(async move { sweep(&store, RetentionSettings::default()).await });
    waits_for_a_lock(&db).await;
    assert_eq!(secrets(&db, young).await, "0");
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
    let found = db.store.job(db.me, young).await.unwrap();
    assert!(found.data_deleted_at.is_none());

    assert_eq!(ledger_of(&db, again).await, all);

    // More days than PostgreSQL can count back are for ever.
    let ever = i32::MAX as u32;
    let settings = RetentionSettings {
        log_days: ever,
        ledger_days: ever,
    };
    sweep(&db.store, settings).await.unwrap();

    no_part_waits_or_stops_another(&db, young, [again, spare]).await;
}

/// The parts of a sweep, each once held back or failing. `young`: a finished job with subjects that are
/// not old enough to lose its ledger. `old_ones`: two jobs whose ledger is still there.
async fn no_part_waits_or_stops_another(db: &Db, young: Uuid, old_ones: [Uuid; 2]) {
    let [again, spare] = old_ones;
    let subjects = "select count(l.subject) from ledger l join mailboxes m on m.id = l.mailbox_id where m.job_id = $1";

    // A row that a run holds does not make the sweep wait, and keeps its subject for now.
    let aged = "update ledger set subject = 'x', updated_at = now() - interval '31 days'
        where mailbox_id in (select id from mailboxes where job_id = $1)";
    sql(db, aged, young).await;
    let mut listing = db.pool.begin().await.unwrap();
    sqlx::query(
        "select l.id from ledger l join mailboxes m on m.id = l.mailbox_id where m.job_id = $1
         order by l.id limit 1 for update of l",
    )
    .bind(young)
    .execute(&mut *listing)
    .await
    .unwrap();
    due(db, young).await;
    let round = timeout(
        Duration::from_secs(5),
        sweep(&db.store, RetentionSettings::default()),
    );
    let round = round.await;
    assert!(matches!(round, Ok(Ok(()))), "waits for a row: {round:?}");
    assert_eq!(secrets(db, young).await, "0");
    assert_eq!(ask(db, subjects, young).await, "1");
    listing.rollback().await.unwrap();

    // One old job that cannot be deleted does not keep the other one.
    ended(db, again, 91).await;
    ended(db, spare, 91).await;
    let once = "create sequence tries;
        create function once() returns trigger language plpgsql as
            $$ begin if nextval('tries') = 1 then raise exception 'no'; end if; return new; end $$;
        create trigger once before update on jobs
            for each row when (new.data_deleted_at is not null) execute function once();";
    sqlx::raw_sql(once).execute(&db.pool).await.unwrap();
    let round = sweep(&db.store, RetentionSettings::default()).await;
    assert!(round.is_err(), "{round:?}");
    let left = [
        rows(db, again, "ledger").await,
        rows(db, spare, "ledger").await,
    ];
    assert_eq!(
        left.iter().filter(|&left| left == "0").count(),
        1,
        "{left:?}"
    );

    // Each part of a sweep fails once, and the others are done. First the subjects.
    ended(db, again, 91).await;
    ended(db, spare, 91).await;
    sql(db, aged, young).await;
    due(db, young).await;
    refuse(db, "update on ledger for each row").await;
    let round = sweep(&db.store, RetentionSettings::default()).await;
    assert!(round.is_err(), "{round:?}");
    assert_eq!(secrets(db, young).await, "0");
    assert_eq!(rows(db, again, "ledger").await, "0");
    assert_eq!(rows(db, spare, "ledger").await, "0");
    allow(db, "ledger").await;

    // Then the secrets.
    due(db, young).await;
    refuse(db, "delete on credentials for each row").await;
    assert_ne!(ask(db, subjects, young).await, "0");
    let round = sweep(&db.store, RetentionSettings::default()).await;
    assert!(round.is_err(), "{round:?}");
    assert_eq!(ask(db, subjects, young).await, "0");
}

#[tokio::test]
async fn g97_purge_works_on_a_job_made_by_the_shipped_functions() {
    let (db, fake) = (db().await, mail(&[A.0, B.0, C.0, D.0]));
    let job = with_scope(&db, &[A, B], |scope| scope.keep_secrets_until = None).await;
    // One of them is the password of the second pair.
    assert_eq!(secrets(&db, job).await, "3");
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(secrets(&db, job).await, "0");

    // The end of the first mailbox is not the end of the job.
    let two = with_scope(&db, &[A, B], |scope| scope.keep_secrets_until = None).await;
    let claim = async || {
        let claimed = queue::claim(db.store.pool(), "w", LEASE, Some(two)).await;
        claimed.unwrap().unwrap()
    };
    let (first, second) = (claim().await, claim().await);
    control::end_mailbox(&db.store, &first, End::Done)
        .await
        .unwrap();
    assert_eq!(secrets(&db, two).await, "3");
    control::end_mailbox(&db.store, &second, End::Done)
        .await
        .unwrap();
    assert_eq!(secrets(&db, two).await, "0");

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
    let (db, fake) = (db().await, mail(&[A.0, B.0, C.0]));
    let old = with_scope(&db, &[A], |scope| scope.store_subjects = true).await;
    assert_eq!(run_to_end(&db, &fake, old).await, JobStatus::Completed);
    ended(&db, old, 91).await;
    let aged =
        "update ledger set updated_at = now() - interval '91 days' where $1::uuid is not null";
    sql(&db, aged, old).await;
    due(&db, old).await;
    let before = ledger_of(&db, old).await;
    assert_ne!(before, "");

    // What a command for one job does.
    let store = store(&db.pool).await;
    store.migrate().await.unwrap();
    store.ready().await.unwrap();
    let second = with_scope(&db, &[B], |scope| scope.store_subjects = true).await;
    store.job(db.me, second).await.unwrap();
    store
        .jobs(db.me, None, None, Page::default())
        .await
        .unwrap();
    store.mailboxes(db.me, second).await.unwrap();
    let run = engine(&db, &fake).run_job(second, CancellationToken::new());
    assert_eq!(run.await.unwrap(), JobStatus::Completed);
    assert_eq!(ledger_of(&db, old).await, before);
    // Its secrets are due, and no loop runs for the command line.
    assert_eq!(secrets(&db, old).await, "0");

    // A command goes on when that fails.
    due(&db, old).await;
    refuse(&db, "delete on credentials for each row").await;
    let third = approved(&db, &[C]).await;
    let log = Log::default();
    {
        let _guard = log.catch();
        let run = engine(&db, &fake).run_job(third, CancellationToken::new());
        assert_eq!(run.await.unwrap(), JobStatus::Completed);
    }
    let log = log.text();
    let warned = log.lines().filter(|line| line.contains("secrets stay"));
    let warned: Vec<_> = warned.collect();
    assert!(
        warned.len() == 1 && warned[0].contains("WARN"),
        "{warned:?}"
    );
    allow(&db, "credentials").await;

    // `run` sweeps with the days of its settings, and `stop` ends a sweep that waits.
    let configured = || {
        let days = RetentionSettings {
            log_days: 5,
            ledger_days: 10,
        };
        let (engine, url) = (EngineSettings::default(), "http://localhost:8080".into());
        Engine::with_timing(
            db.store.clone(),
            fake.clone(),
            None,
            engine,
            days,
            url,
            FAST,
        )
    };
    ended(&db, old, 11).await;
    let aged = "update ledger set updated_at = now() - interval '6 days'
        where mailbox_id in (select id from mailboxes where job_id = $1)";
    sql(&db, aged, second).await;
    let mut holder = db.pool.begin().await.unwrap();
    sqlx::query("select id from jobs where id = $1 for update")
        .bind(old)
        .execute(&mut *holder)
        .await
        .unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(configured().run(stop.clone()));
    waits_for_a_lock(&db).await;
    stop.cancel();
    let ended = timeout(Duration::from_secs(5), run).await;
    ended.expect("the sweep holds `run` back").unwrap().unwrap();
    holder.rollback().await.unwrap();

    let stop = CancellationToken::new();
    let run = tokio::spawn(configured().run(stop.clone()));
    let swept = async {
        while rows(&db, old, "ledger").await != "0" {
            sleep(Duration::from_millis(10)).await;
        }
    };
    let swept = timeout(Duration::from_secs(10), swept).await;
    swept.expect("`run` never swept");
    stop.cancel();
    run.await.unwrap().unwrap();
    assert_eq!(rows(&db, second, "ledger").await, "2");
    let subjects = "select count(l.subject) from ledger l join mailboxes m on m.id = l.mailbox_id
        where m.job_id = $1";
    assert_eq!(ask(&db, subjects, second).await, "0");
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
    let (db, fake) = (db().await, mail(&[A.0, B.0]));
    let job = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    assert_eq!(mails(&db, job).await, ("1 Completed".into(), "1".into()));
    db.store.rerun(db.me, job).await.unwrap();
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    let both = "1 Completed, 2 Completed";
    assert_eq!(mails(&db, job).await, (both.into(), "2".into()));

    // Never ran: a keep date is of no use to it, and there is no mail.
    for (pair, scanned) in [(B, true), (C, false)] {
        let never = ready(&db, &[pair]).await;
        if scanned {
            awaiting(&db, never, vec![]).await;
        } else {
            db.store.start_preflight(db.me, never).await.unwrap();
        }
        assert_eq!(secrets(&db, never).await, "2");
        db.store.cancel(db.me, never).await.unwrap();
        assert_eq!(status(&db, never).await, JobStatus::Cancelled);
        assert_eq!(secrets(&db, never).await, "0");
        assert_eq!(mails(&db, never).await, (String::new(), "0".into()));
    }

    // A run that is cancelled: the mail says so, and the keep date holds.
    let stopped = approved(&db, &[D]).await;
    db.store.cancel(db.me, stopped).await.unwrap();
    assert_eq!(status(&db, stopped).await, JobStatus::Cancelled);
    assert_eq!(secrets(&db, stopped).await, "2");
    let cancelled = ("1 Cancelled".into(), "1".into());
    assert_eq!(mails(&db, stopped).await, cancelled);

    fake.fail("source b@old.example.com", usize::MAX, refused());
    let failed = with_scope(&db, &[B], |scope| scope.keep_secrets_until = None).await;
    assert_eq!(run_to_end(&db, &fake, failed).await, JobStatus::Failed);
    assert_eq!(secrets(&db, failed).await, "0");
    assert_eq!(mails(&db, failed).await, ("1 Failed".into(), "1".into()));
}

/// CORE-65: the sweeps go on by themselves, also after one that failed.
#[tokio::test]
async fn a_sweep_that_fails_is_logged_and_the_next_one_comes() {
    let (db, fake) = (db().await, mail(&[A.0]));
    let job = approved(&db, &[A]).await;
    assert_eq!(run_to_end(&db, &fake, job).await, JobStatus::Completed);
    refuse(&db, "delete on credentials for each row").await;
    due(&db, job).await;

    let log = Log::default();
    let guard = log.catch();
    let stop = CancellationToken::new();
    let (short, never) = (Duration::from_millis(20), Duration::from_hours(1));
    let settings = RetentionSettings::default();
    let gone = async || {
        while secrets(&db, job).await != "0" {
            sleep(short).await;
        }
    };
    let look = async {
        while !log.text().contains("old records or secrets stay for now") {
            sleep(short).await;
        }
        assert_ne!(secrets(&db, job).await, "0");
        allow(&db, "credentials").await;
        // `never` after a success: the sweep that comes now is the one after the failure.
        gone().await;
        stop.cancel();
    };
    let sweeps = Box::pin(keep(&db.store, settings, (never, short), &stop));
    let both = Box::pin(async { tokio::join!(sweeps, look) });
    timeout(Duration::from_secs(20), both).await.unwrap();
    drop(guard);

    let stop = CancellationToken::new();
    let look = async {
        for _ in 0..3 {
            due(&db, job).await;
            gone().await;
        }
        stop.cancel();
    };
    let sweeps = Box::pin(keep(&db.store, settings, (short, never), &stop));
    let both = Box::pin(async { tokio::join!(sweeps, look) });
    timeout(Duration::from_secs(20), both).await.unwrap();
}
