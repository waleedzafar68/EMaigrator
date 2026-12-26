#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use common::{Db, db};
use emaigrator_core::ErrorCode;
use emaigrator_engine::{
    GIVE_UP, HEARTBEAT, HEARTBEAT_TIMEOUT, LEASE, POLL,
    queue::{self, Given, Kind, Leased, Wish},
};
use sqlx::{AssertSqlSafe, Connection, PgPool, postgres::PgPoolOptions};
use tokio::{
    task::JoinSet,
    time::{sleep, timeout},
};
use uuid::Uuid;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A running job from `imap` to `graph`, one mailbox for each destination account. Returns the job and its mailboxes.
async fn job(db: &Db, dests: &[String]) -> (Uuid, Vec<Uuid>) {
    let job = Uuid::now_v7();
    sqlx::query(
        "insert into jobs (id, tenant_id, from_provider, to_provider, status)
         values ($1, $2, 'imap', 'graph', 'AwaitingApproval')",
    )
    .bind(job)
    .bind(db.tenant.get())
    .execute(&db.pool)
    .await
    .unwrap();
    let mut mailboxes = Vec::new();
    for (position, dest) in (1..).zip(dests) {
        let id = Uuid::now_v7();
        sqlx::query(
            "insert into mailboxes (id, job_id, position, source_account, dest_account)
             values ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(job)
        .bind(position)
        .bind(format!("s{position}@old.example"))
        .bind(dest)
        .execute(&db.pool)
        .await
        .unwrap();
        mailboxes.push(id);
    }
    let mut tx = db.pool.begin().await.unwrap();
    let run: i32 = sqlx::query_scalar(include_str!("../src/sql/start_run.sql"))
        .bind(job)
        .bind("migrate")
        .bind(vec!["AwaitingApproval"])
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query(include_str!("../src/sql/reset_mailboxes.sql"))
        .bind(job)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(include_str!("../src/sql/enqueue_run.sql"))
        .bind(job)
        .bind(run)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (job, mailboxes)
}

fn accounts(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| format!("{n}@new.example")).collect()
}

/// `lock_job` and the two statements of a pause or a resume, in one transaction.
async fn control(pool: &PgPool, job: Uuid, change: &'static str, items: &'static str) {
    let mut tx = pool.begin().await.unwrap();
    for statement in [include_str!("../src/sql/lock_job.sql"), change, items] {
        sqlx::query(statement)
            .bind(job)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

async fn pause(pool: &PgPool, job: Uuid) {
    let pause = include_str!("../src/sql/pause.sql");
    control(pool, job, pause, include_str!("../src/sql/hold.sql")).await;
}

async fn claim(pool: &PgPool, owner: &str, lease: Duration) -> Option<Leased> {
    queue::claim(pool, owner, lease, None).await.unwrap()
}

/// The whole row of a work item, to see that nothing changed it.
async fn row(pool: &PgPool, id: Uuid) -> String {
    sqlx::query_scalar("select w::text from work w where id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// One yes or no about a work item.
async fn is(pool: &PgPool, id: Uuid, what: &str) -> bool {
    let query = format!("select {what} from work where id = $1");
    sqlx::query_scalar(AssertSqlSafe(query))
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn g12_heartbeat_tells_a_running_worker_about_a_pause() {
    let db = db().await;
    let pool = db.store.pool();
    let (job, mailboxes) = job(&db, &accounts(&["x"])).await;

    let l = claim(pool, "a", LEASE).await.unwrap();
    assert_eq!(
        (l.kind, l.job, l.run_no, l.attempt),
        (Kind::Mailbox, job, 1, 1)
    );
    assert_eq!(l.mailbox, Some(mailboxes[0]));
    assert_eq!(queue::wish(pool, &l).await.unwrap(), Some(Wish::Run));
    pause(pool, job).await;

    let long = Duration::from_secs(600);
    let heard = queue::heartbeat(pool, &l, long).await.unwrap();
    assert_eq!(heard, Some(Wish::Pause));
    assert!(is(pool, l.id, "lease_until > now() + interval '500 s'").await);
    assert_eq!(queue::wish(pool, &l).await.unwrap(), Some(Wish::Pause));

    let mut connection = pool.acquire().await.unwrap();
    let given = queue::release(&mut connection, &l).await.unwrap();
    assert_eq!(given, Some(Given::Held));
    drop(connection);
    assert!(claim(pool, "a", LEASE).await.is_none());

    let resume = include_str!("../src/sql/resume.sql");
    control(pool, job, resume, include_str!("../src/sql/unhold.sql")).await;
    let again = claim(pool, "a", LEASE).await.unwrap();
    assert_eq!((again.id, again.attempt), (l.id, 1));
}

#[tokio::test]
async fn g17_expired_lease_is_claimed_by_another_worker() {
    let db = db().await;
    let pool = db.store.pool();
    job(&db, &accounts(&["x"])).await;

    // A claim that has to wait: `since` must be from before it was sent, on both clocks.
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("lock table work in exclusive mode")
        .execute(&mut *lock)
        .await
        .unwrap();
    let (a, ()) = tokio::join!(claim(pool, "a", ms(300)), async {
        sleep(ms(200)).await;
        lock.commit().await.unwrap();
    });
    let a = a.unwrap();
    assert!(a.since.0.elapsed() >= ms(200));
    assert!(a.since.1.elapsed().unwrap() >= ms(200));

    sleep(ms(400)).await;
    // It has attempts left: another worker gets it, it is not dead.
    assert_eq!(queue::bury(pool).await.unwrap(), 0);
    let b = claim(pool, "b", LEASE).await.unwrap();
    assert_eq!((b.id, b.attempt), (a.id, 2));
    assert_ne!(b.token, a.token);

    let before = row(pool, b.id).await;
    let mut connection = pool.acquire().await.unwrap();
    let code = ErrorCode::new("graph:429");
    assert_eq!(queue::heartbeat(pool, &a, LEASE).await.unwrap(), None);
    assert_eq!(queue::wish(pool, &a).await.unwrap(), None);
    assert_eq!(queue::fence(&mut connection, &a).await.unwrap(), None);
    assert!(queue::fenced(pool, &a).await.unwrap().is_none());
    assert_eq!(queue::release(&mut connection, &a).await.unwrap(), None);
    let retried = queue::retry_later(&mut connection, &a, &code, LEASE).await;
    assert_eq!(retried.unwrap(), None);
    assert_eq!(queue::complete(&mut connection, &a).await.unwrap(), None);
    queue::made_progress(pool, &a).await.unwrap();
    assert_eq!(row(pool, b.id).await, before);
    assert!(is(pool, b.id, "state = 'leased' and lease_owner = 'b'").await);

    drop(connection);
    let mut tx = queue::fenced(pool, &b).await.unwrap().unwrap();
    assert_eq!(queue::complete(&mut tx, &b).await.unwrap(), Some(()));
    tx.rollback().await.unwrap();
    queue::made_progress(pool, &b).await.unwrap();
    assert!(is(pool, b.id, "attempt = 0").await);
}

/// What the many workers below meet only by luck.
async fn lost_race_and_busy_lane() {
    let db = db().await;
    let pool = db.store.pool();
    let (_, mailboxes) = job(&db, &accounts(&["x", "X", "y"])).await;
    // In the order of the list: two items of one lane in front of a free lane.
    sqlx::query(
        "update work w set run_at = now() - make_interval(secs => 10 - m.position)
         from mailboxes m where m.id = w.mailbox_id",
    )
    .execute(pool)
    .await
    .unwrap();

    let mut first = pool.begin().await.unwrap();
    sqlx::query(include_str!("../src/sql/claim.sql"))
        .bind(Uuid::now_v7())
        .bind("a")
        .bind(60.0)
        .bind(None::<Uuid>)
        .execute(&mut *first)
        .await
        .unwrap();
    // The claim of "b" does not see the lease of "a" and runs into its index entry.
    let (lost, ()) = tokio::join!(queue::claim(pool, "b", LEASE, None), async {
        let blocked = "select exists(select 1 from pg_stat_activity
             where datname = current_database() and wait_event_type = 'Lock')";
        timeout(Duration::from_secs(5), async {
            while !sqlx::query_scalar::<_, bool>(blocked)
                .fetch_one(&db.pool)
                .await
                .unwrap()
            {
                sleep(ms(5)).await;
            }
        })
        .await
        .unwrap();
        first.commit().await.unwrap();
    });
    assert!(lost.unwrap().is_none());

    // The second item of the busy lane is passed over, not tried.
    let next = claim(pool, "b", LEASE).await.unwrap();
    assert_eq!(next.mailbox, Some(mailboxes[2]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn wrk_new_2_two_workers_never_hold_one_destination_mailbox() {
    const ITEMS: usize = 400;
    lost_race_and_busy_lane().await;
    let db = db().await;
    let dests: Vec<String> = (0..ITEMS)
        .map(|i| {
            let dest = format!("d{}@new.example", i % 40);
            // Every second one in capitals: the 40 accounts alternate between the two ways.
            if (i / 40 + i) % 2 == 0 {
                dest
            } else {
                dest.to_uppercase()
            }
        })
        .collect();
    let (_, mailboxes) = job(&db, &dests).await;
    let account: Arc<HashMap<Uuid, String>> = Arc::new(
        mailboxes
            .into_iter()
            .zip(dests.iter().map(|d| d.to_lowercase()))
            .collect(),
    );
    let pool = PgPoolOptions::new()
        .max_connections(16)
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    let held = Arc::new(Mutex::new(HashSet::new()));
    let done = Arc::new(AtomicUsize::new(0));
    let highest = Arc::new(AtomicUsize::new(0));

    let mut workers = JoinSet::new();
    for worker in 0..32 {
        let (pool, account) = (pool.clone(), account.clone());
        let (held, done, highest) = (held.clone(), done.clone(), highest.clone());
        workers.spawn(async move {
            while done.load(Ordering::SeqCst) < ITEMS {
                let Some(l) = claim(&pool, &worker.to_string(), LEASE).await else {
                    sleep(ms(1)).await;
                    continue;
                };
                let lane = account[&l.mailbox.unwrap()].clone();
                assert!(held.lock().unwrap().insert(lane.clone()), "{lane} twice");
                highest.fetch_max(usize::try_from(l.attempt).unwrap(), Ordering::SeqCst);
                sleep(ms(1)).await;
                held.lock().unwrap().remove(&lane);
                let mut connection = pool.acquire().await.unwrap();
                let completed = queue::complete(&mut connection, &l).await.unwrap();
                assert_eq!(completed, Some(()));
                done.fetch_add(1, Ordering::SeqCst);
            }
        });
    }
    timeout(Duration::from_secs(60), async {
        while let Some(worker) = workers.join_next().await {
            worker.unwrap();
        }
    })
    .await
    .unwrap();

    assert_eq!(done.load(Ordering::SeqCst), ITEMS);
    assert_eq!(highest.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_dead_item_blocks_its_lane_until_bury() {
    let db = db().await;
    let pool = db.store.pool();
    let (job, _) = job(&db, &accounts(&["x", "X"])).await;
    sqlx::query("update work set attempt = 299")
        .execute(pool)
        .await
        .unwrap();

    let first = claim(pool, "a", ms(100)).await.unwrap();
    assert_eq!(first.attempt, 300);
    assert_eq!(queue::bury(pool).await.unwrap(), 0);
    sleep(ms(200)).await;
    assert!(claim(pool, "b", LEASE).await.is_none());
    assert_eq!(queue::bury(pool).await.unwrap(), 1);

    let dead = queue::dead_open(pool).await.unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(
        (dead[0].job, dead[0].kind, dead[0].mailbox, dead[0].run_no),
        (job, Kind::Mailbox, first.mailbox, 1)
    );
    let second = claim(pool, "b", LEASE).await.unwrap();
    assert_ne!(second.id, first.id);
    let mut connection = pool.acquire().await.unwrap();
    let code = ErrorCode::new("graph:429");
    let given = queue::retry_later(&mut connection, &second, &code, LEASE).await;
    assert_eq!(given.unwrap(), Some(Given::Dead));

    // A dead scan of the current number is open work too. A dead mail is not: its job is finished.
    sqlx::query("update jobs set status = 'PreFlight'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into work (id, kind, lane, job_id, run_no, state, max_attempts)
         select gen_random_uuid(), k, k, id, preflight_no, 'dead', 3
         from jobs, unnest(array['preflight', 'email']) k",
    )
    .execute(pool)
    .await
    .unwrap();
    let kinds: Vec<Kind> = queue::dead_open(pool)
        .await
        .unwrap()
        .iter()
        .map(|d| d.kind)
        .collect();
    assert_eq!(kinds.len(), 3);
    assert!(kinds.contains(&Kind::Preflight) && !kinds.contains(&Kind::Email));
}

#[tokio::test]
async fn free_lane_gives_back_the_expired_item_of_another_job() {
    let db = db().await;
    let pool = db.store.pool();
    for (name, paused, state) in [("x", false, "ready"), ("y", true, "held")] {
        let (one, _) = job(&db, &accounts(&[name])).await;
        let (two, _) = job(&db, &accounts(&[name])).await;
        let only = |job| queue::claim(pool, "b", LEASE, Some(job));

        let l = queue::claim(pool, "a", ms(300), Some(one)).await;
        let l = l.unwrap().unwrap();
        if paused {
            pause(pool, one).await;
        }
        assert_eq!(queue::free_lane(pool, two).await.unwrap(), 0);
        sleep(ms(400)).await;
        assert!(only(two).await.unwrap().is_none());

        assert_eq!(queue::free_lane(pool, two).await.unwrap(), 1);
        let want = format!("state = '{state}' and attempt = 1 and lease_token is null");
        assert!(is(pool, l.id, &want).await, "{name}");
        assert_eq!(only(two).await.unwrap().unwrap().job, two);
    }
}

#[tokio::test]
async fn giving_back_skips_the_row_a_frozen_worker_holds() {
    let db = db().await;
    let pool = db.store.pool();
    let (one, _) = job(&db, &accounts(&["x", "y"])).await;
    let (two, _) = job(&db, &accounts(&["x", "y"])).await;
    let (last, _) = job(&db, &accounts(&["z", "w"])).await;
    sqlx::query("update work set attempt = 299 where job_id = $1")
        .bind(last)
        .execute(pool)
        .await
        .unwrap();
    let mut items = Vec::new();
    for job in [one, one, last, last] {
        let l = queue::claim(pool, "a", ms(100), Some(job)).await;
        items.push(l.unwrap().unwrap());
    }
    // The first of each pair is fenced by a worker that then says nothing more.
    let mut frozen = pool.begin().await.unwrap();
    for l in [&items[0], &items[2]] {
        assert_eq!(queue::fence(&mut frozen, l).await.unwrap(), Some(()));
    }
    sleep(ms(200)).await;

    let soon = Duration::from_secs(1);
    let freed = timeout(soon, queue::free_lane(pool, two)).await;
    assert_eq!(freed.expect("free_lane waits").unwrap(), 1);
    let buried = timeout(soon, queue::bury(pool)).await;
    assert_eq!(buried.expect("bury waits").unwrap(), 1);
    for (l, state) in items.iter().zip(["leased", "ready", "leased", "dead"]) {
        assert!(
            is(pool, l.id, &format!("state = '{state}'")).await,
            "{state}"
        );
    }

    frozen.commit().await.unwrap();
    assert_eq!(queue::free_lane(pool, two).await.unwrap(), 1);
    assert_eq!(queue::bury(pool).await.unwrap(), 1);
    assert!(is(pool, items[0].id, "state = 'ready'").await);
    assert!(is(pool, items[2].id, "state = 'dead'").await);
}

#[tokio::test]
async fn a_silent_session_does_not_keep_the_mailbox() {
    let db = db().await;
    let pool = db.store.pool();
    job(&db, &accounts(&["x"])).await;
    let a = claim(pool, "a", ms(100)).await.unwrap();

    let mut silent = pool.acquire().await.unwrap();
    sqlx::query("set idle_in_transaction_session_timeout = '700ms'")
        .execute(&mut *silent)
        .await
        .unwrap();
    let mut tx = silent.begin().await.unwrap();
    assert_eq!(queue::fence(&mut tx, &a).await.unwrap(), Some(()));

    sleep(ms(300)).await;
    assert!(claim(pool, "b", LEASE).await.is_none());
    let b = timeout(Duration::from_secs(2), async {
        loop {
            if let Some(b) = claim(pool, "b", LEASE).await {
                break b;
            }
            sleep(ms(50)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!((b.id, b.attempt), (a.id, 2));
    assert!(sqlx::query("select 1").execute(&mut *tx).await.is_err());
}

#[tokio::test]
async fn small_work_has_its_own_claim() {
    let db = db().await;
    let pool = db.store.pool();
    let (job, _) = job(&db, &accounts(&["x"])).await;
    sqlx::query(include_str!("../src/sql/finish_email.sql"))
        .bind(job)
        .bind(1)
        .bind("Completed")
        .execute(pool)
        .await
        .unwrap();

    let small = || queue::claim_small(pool, "a", LEASE, true);
    let mail = small().await.unwrap().unwrap();
    assert_eq!(
        (mail.kind, mail.mailbox, mail.attempt),
        (Kind::Email, None, 1)
    );
    assert!(small().await.unwrap().is_none());

    let mut connection = pool.acquire().await.unwrap();
    let code = ErrorCode::new("smtp:451");
    let given = queue::retry_later(&mut connection, &mail, &code, LEASE).await;
    assert_eq!(given.unwrap(), Some(Given::Ready));
    assert!(small().await.unwrap().is_none());
    let waits = "last_error = 'smtp:451' and run_at > now() + interval '50 s'";
    assert!(is(pool, mail.id, waits).await);
}

#[test]
fn lease_constants_are_the_contract() {
    let seconds = [LEASE, HEARTBEAT, HEARTBEAT_TIMEOUT, GIVE_UP, POLL].map(|d| d.as_secs());
    assert_eq!(seconds, [60, 20, 5, 45, 2]);
    assert!(2 * HEARTBEAT + HEARTBEAT_TIMEOUT <= GIVE_UP);
    assert!(GIVE_UP < LEASE);
}
