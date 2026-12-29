#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use common::{Db, Log, PlainKey, approved, db, settings, store, tenant};
use emaigrator_core::{Access, FolderPath, JobStatus, MailboxStatus, Mode, TenantId};
use emaigrator_engine::{Counts, Event, Job, KeyWrapper, Page, SecretError, Store, StoreError};
use emaigrator_testkit::database;
use futures_util::StreamExt;
use sqlx::{AssertSqlSafe, ConnectOptions, PgPool};
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zeroize::Zeroizing;

/// `contracts/schema.sql`.
const TABLES: [&str; 14] = [
    "auth_attempts",
    "connections",
    "credentials",
    "folder_fixes",
    "folders",
    "job_emails",
    "jobs",
    "ledger",
    "mailboxes",
    "one_time_codes",
    "sessions",
    "tenants",
    "users",
    "work",
];

async fn tables(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "select table_name::text from information_schema.tables
         where table_schema = 'public' and table_name <> '_sqlx_migrations' order by 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn migrate_from_two_processes_gives_one_schema() {
    let pool = database().await;
    let (one, two) = (store(&pool).await, store(&pool).await);
    assert!(matches!(
        one.ready().await,
        Err(StoreError::NotReady("SCHEMA_OUT_OF_DATE"))
    ));

    let (a, b) = tokio::join!(one.migrate(), two.migrate());
    a.unwrap();
    b.unwrap();
    one.ready().await.unwrap();
    two.ready().await.unwrap();
    assert_eq!(tables(&pool).await, TABLES);
    let applied: i64 = sqlx::query_scalar("select count(*) from _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(applied, 1);

    // A schema behind the program.
    sqlx::query("update _sqlx_migrations set version = 0")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        one.ready().await,
        Err(StoreError::NotReady("SCHEMA_OUT_OF_DATE"))
    ));
}

#[tokio::test]
async fn migrate_refuses_a_database_of_the_dotnet_version() {
    let pool = database().await;
    sqlx::query(r#"create table "__EFMigrationsHistory" (id int)"#)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        store(&pool).await.migrate().await,
        Err(StoreError::NotReady("DOTNET_DATABASE"))
    ));
    assert_eq!(tables(&pool).await, ["__EFMigrationsHistory"]);
}

#[tokio::test]
async fn another_tenants_job_is_not_found() {
    let Db {
        store,
        pool,
        tenant: a,
        ..
    } = db().await;
    let b = Access::Tenant(tenant(&pool).await);
    let job = store.create_job(a, None).await.unwrap();
    let mailbox = Uuid::now_v7();
    sqlx::query(
        "insert into mailboxes (id, job_id, position, source_account, dest_account, total, current_folder)
         values ($1, $2, 1, 'a@old.example.com', 'a@new.example.com', 7, '[\"Inbox\", \"2025\"]')",
    )
    .bind(mailbox)
    .bind(job.id)
    .execute(&pool)
    .await
    .unwrap();

    assert!(matches!(
        store.job(b, job.id).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        store.mailboxes(b, job.id).await,
        Err(StoreError::NotFound)
    ));
    assert!(
        store
            .jobs(b, None, None, Page::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.job(Access::System, job.id).await.unwrap().tenant, a);

    let read = store.mailboxes(Access::System, job.id).await.unwrap();
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].id, mailbox);
    assert_eq!(read[0].source.as_str(), "a@old.example.com");
    assert_eq!(read[0].dest.as_str(), "a@new.example.com");
    assert_eq!(read[0].status, MailboxStatus::Pending);
    assert_eq!(
        read[0].counts,
        Counts {
            total: 7,
            ..Counts::default()
        }
    );
    assert_eq!(
        read[0].current_folder,
        Some(FolderPath(vec!["Inbox".into(), "2025".into()]))
    );
}

fn ids(jobs: &[Job]) -> Vec<Uuid> {
    jobs.iter().map(|job| job.id).collect()
}

#[tokio::test]
async fn jobs_are_newest_first_and_page_by_the_last_id() {
    let Db {
        store,
        pool,
        tenant,
        me,
    } = db().await;
    let mut made = Vec::new();
    for _ in 0..3 {
        made.push(store.create_job(tenant, None).await.unwrap().id);
    }
    let page = |after: Option<String>, limit| Page { after, limit };
    let list = async |status, search, page| store.jobs(me, status, search, page).await;

    let first = list(None, None, page(None, Some(2))).await.unwrap();
    assert_eq!(ids(&first), [made[2], made[1]]);
    let next = page(Some(made[1].to_string()), Some(2));
    assert_eq!(ids(&list(None, None, next).await.unwrap()), [made[0]]);
    assert!(matches!(
        list(None, None, page(Some("2".into()), None)).await,
        Err(StoreError::NotReady("VALIDATION_FAILED"))
    ));
    // The limit is clamped to 1 or more.
    let one = list(None, None, page(None, Some(0))).await.unwrap();
    assert_eq!(ids(&one), [made[2]]);

    // Both filters.
    sqlx::query("update jobs set status = 'PreFlight' where id = $1")
        .bind(made[0])
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "insert into mailboxes (id, job_id, position, source_account, dest_account)
         values ($1, $2, 1, 'Ann@old.example.com', 'x@new.example.com')",
    )
    .bind(Uuid::now_v7())
    .bind(made[1])
    .execute(&pool)
    .await
    .unwrap();
    let scans = list(Some(JobStatus::PreFlight), None, Page::default());
    assert_eq!(ids(&scans.await.unwrap()), [made[0]]);
    let found = list(None, Some("aNN@"), Page::default()).await.unwrap();
    assert_eq!(ids(&found), [made[1]]);
    // An empty text is no search: drafts without a mailbox stay in the list.
    let all = list(None, Some(""), Page::default()).await.unwrap();
    assert_eq!(all.len(), 3);
    assert!(matches!(
        list(None, Some("a\0"), Page::default()).await,
        Err(StoreError::NotReady("VALIDATION_FAILED"))
    ));

    // 501 jobs: the limit is 100 when none is given, and never over 500.
    sqlx::query(
        "insert into jobs (id, tenant_id) select gen_random_uuid(), $1 from generate_series(1, 498)",
    )
    .bind(tenant.get())
    .execute(&pool)
    .await
    .unwrap();
    for (limit, rows) in [(None, 100), (Some(500), 500), (Some(501), 500)] {
        let read = list(None, None, page(None, limit)).await.unwrap();
        assert_eq!(read.len(), rows, "{limit:?}");
    }
}

/// The ids of the page after `after`.
async fn older(store: &Store, tenant: TenantId, after: Uuid, limit: u16) -> Vec<Uuid> {
    let page = Page {
        after: Some(after.to_string()),
        limit: Some(limit),
    };
    let jobs = store.jobs(Access::Tenant(tenant), None, None, page).await;
    ids(&jobs.unwrap())
}

#[tokio::test]
async fn the_job_list_pages_by_the_id_alone() {
    let Db {
        store,
        pool,
        tenant: mine,
        ..
    } = db().await;
    let theirs = tenant(&pool).await;
    let old = store.create_job(mine, None).await.unwrap().id;
    let foreign = store.create_job(theirs, None).await.unwrap().id;
    // An id of the same age that no row has.
    let unknown = Uuid::now_v7();
    let new = store.create_job(mine, None).await.unwrap().id;

    // Another tenant's id says no more than any id of its age.
    assert_eq!(older(&store, mine, foreign, 10).await, [old]);
    assert_eq!(older(&store, mine, unknown, 10).await, [old]);

    // The last job of page 1 is deleted before page 2 is read.
    sqlx::query("delete from jobs where id = $1")
        .bind(new)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(older(&store, mine, new, 1).await, [old]);
}

#[tokio::test]
async fn every_connection_ends_a_silent_transaction() {
    let Db { store, .. } = db().await;
    let mut all = Vec::new();
    for _ in 0..4 {
        all.push(store.pool().acquire().await.unwrap());
    }
    for connection in &mut all {
        for (name, value) in [
            ("idle_in_transaction_session_timeout", "30s"),
            ("tcp_keepalives_idle", "30"),
            ("tcp_keepalives_interval", "10"),
            ("tcp_keepalives_count", "3"),
            ("client_connection_check_interval", "5s"),
        ] {
            let shown: String = sqlx::query_scalar("select current_setting($1)")
                .bind(name)
                .fetch_one(&mut **connection)
                .await
                .unwrap();
            assert_eq!(shown, value, "{name}");
        }
    }
}

#[tokio::test]
async fn a_statement_that_nobody_waits_for_ends() {
    const HOLD: &str = "select id from jobs where id = $1 for update";
    let Db {
        store,
        pool,
        tenant,
        ..
    } = db().await;
    let mine = store.create_job(tenant, None).await.unwrap().id;
    let theirs = store.create_job(tenant, None).await.unwrap().id;
    let is_free = async |job: Uuid| {
        let free = sqlx::query(AssertSqlSafe(format!("{HOLD} skip locked"))).bind(job);
        free.fetch_optional(&pool).await.unwrap().is_some()
    };
    let mut other = pool.begin().await.unwrap();
    let hold = sqlx::query(HOLD).bind(theirs);
    hold.execute(&mut *other).await.unwrap();

    let both = async {
        let mut tx = store.pool().begin().await.unwrap();
        for job in [mine, theirs] {
            let hold = sqlx::query(HOLD).bind(job);
            hold.execute(&mut *tx).await.unwrap();
        }
    };
    let waits = async {
        let waiting = "select exists (select from pg_stat_activity where datname = current_database() and wait_event_type = 'Lock')";
        while !sqlx::query_scalar::<_, bool>(waiting)
            .fetch_one(&pool)
            .await
            .unwrap()
        {
            sleep(Duration::from_millis(10)).await;
        }
        assert!(!is_free(mine).await);
    };
    tokio::select! {
        () = both => panic!("nobody held the row"),
        () = waits => {}
    }
    let since = Instant::now();
    while !is_free(mine).await {
        assert!(since.elapsed() < Duration::from_secs(15), "the locks stay");
        sleep(Duration::from_millis(100)).await;
    }
    assert!(!is_free(theirs).await);
}

#[tokio::test]
async fn a_new_job_is_an_empty_draft() {
    let Db {
        store, tenant, me, ..
    } = db().await;
    let made = store.create_job(tenant, None).await.unwrap();
    let job = store.job(me, made.id).await.unwrap();
    assert_eq!(job.id.get_version_num(), 7);
    assert_eq!(job.tenant, tenant);
    assert_eq!(job.status, JobStatus::Draft);
    assert_eq!(job.mode, Mode::Migrate);
    assert_eq!((job.wizard_step, job.run_no, job.version), (1, 0, 1));
    assert!(!job.store_subjects && !job.is_batch);
    assert_eq!((job.from, job.to), (None, None));
    assert!(job.plan.is_none() && job.error_code.is_none());
    assert!(job.include.is_empty() && job.exclude.is_empty());
}

#[tokio::test]
async fn an_unknown_status_is_an_error() {
    let Db {
        store,
        pool,
        tenant,
        me,
    } = db().await;
    let job = store.create_job(tenant, None).await.unwrap().id;
    sqlx::raw_sql(
        "alter table jobs drop constraint jobs_status_check; update jobs set status = 'Nope'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(matches!(
        store.job(me, job).await,
        Err(StoreError::Database(sqlx::Error::Decode(_)))
    ));
    assert!(matches!(
        store.jobs(me, None, None, Page::default()).await,
        Err(StoreError::Database(sqlx::Error::Decode(_)))
    ));
}

/// A key service that gives back another key.
struct OtherKey;

#[async_trait]
impl KeyWrapper for OtherKey {
    fn key_id(&self) -> &'static str {
        "other"
    }
    async fn wrap(&self, data_key: &[u8; 32]) -> Result<Vec<u8>, SecretError> {
        PlainKey.wrap(data_key).await
    }
    async fn unwrap(&self, _: &str, _: &[u8]) -> Result<Zeroizing<[u8; 32]>, SecretError> {
        Ok(Zeroizing::new([0; 32]))
    }
}

#[tokio::test]
async fn ready_needs_the_same_key_back() {
    let Db { pool, .. } = db().await;
    let other = Store::connect(&settings(&pool), Arc::new(OtherKey))
        .await
        .unwrap();
    assert!(matches!(
        other.ready().await,
        Err(StoreError::Secret(SecretError::Broken))
    ));
}

/// `migrate()` of a second process, which must not wait for the first one.
#[expect(clippy::expect_used, reason = "a test helper")]
async fn migrate_again(pool: &PgPool) -> Result<(), StoreError> {
    let second = store(pool).await;
    tokio::time::timeout(Duration::from_secs(5), second.migrate())
        .await
        .expect("the lock of the first migrate() was not given back")
}

#[tokio::test]
async fn a_failed_migration_is_reported_and_keeps_no_lock() {
    let Db { store, pool, .. } = db().await;
    sqlx::query(
        "insert into _sqlx_migrations (version, description, success, checksum, execution_time)
         values (0, 'x', false, '\\x00', 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(matches!(
        store.ready().await,
        Err(StoreError::NotReady("SCHEMA_OUT_OF_DATE"))
    ));
    assert!(matches!(
        store.migrate().await,
        Err(StoreError::Database(_))
    ));
    assert!(matches!(
        migrate_again(&pool).await,
        Err(StoreError::Database(_))
    ));
}

#[tokio::test]
async fn a_schema_newer_than_the_program_is_named() {
    let Db { store, pool, .. } = db().await;
    sqlx::query(
        "insert into _sqlx_migrations (version, description, success, checksum, execution_time)
         values (999, 'x', true, '\\x00', 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    for result in [
        store.ready().await,
        store.migrate().await,
        migrate_again(&pool).await,
    ] {
        assert!(matches!(
            result,
            Err(StoreError::NotReady("SCHEMA_OUT_OF_DATE"))
        ));
    }
}

#[tokio::test]
async fn connect_writes_nothing_of_the_address_to_the_log() {
    let pool = database().await;
    let log = Log::default();
    let _guard = log.catch();
    // A mistyped name, and an `&` in a password that was not escaped.
    let mut settings = settings(&pool);
    let url = pool.connect_options().to_url_lossy();
    settings.url = format!("{url}&pass=canary-one&canary-two").into();
    Store::connect(&settings, Arc::new(PlainKey)).await.unwrap();

    tracing::warn!("the log works");
    let written = log.text();
    assert!(written.contains("the log works"), "{written}");
    assert!(!written.contains("canary"), "{written}");
}

/// A server that trusts everybody proves little here; the one in CI asks for the password.
#[tokio::test]
async fn database_password_wins_over_the_address() {
    let pool = database().await;
    let role = format!("em_pw_{}", Uuid::now_v7().simple());
    let create = format!("create role {role} login password 'p@ss/w:rd#1'");
    sqlx::query(AssertSqlSafe(create))
        .execute(&pool)
        .await
        .unwrap();

    let mut settings = settings(&pool);
    let options = pool.connect_options().as_ref().clone().username(&role);
    settings.url = options.to_url_lossy().to_string().into();
    settings.password = Some("p@ss/w:rd#1".to_owned().into());
    let user: Result<String, StoreError> = async {
        let store = Store::connect(&settings, Arc::new(PlainKey)).await?;
        let user = sqlx::query_scalar("select current_user::text")
            .fetch_one(store.pool())
            .await?;
        store.pool().close().await;
        Ok(user)
    }
    .await;

    let drop = format!("drop role {role}");
    sqlx::query(AssertSqlSafe(drop))
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(user.unwrap(), role);
}

/// A value that this version of the program does not know, for example of a newer one.
#[tokio::test]
async fn a_job_that_cannot_be_read_ends_only_its_own_streams() {
    let db = db().await;
    let pair = &[("a@old.example.com", "x@new.example.com")];
    let (good, bad) = (approved(&db, pair).await, approved(&db, pair).await);
    let log = Log::default();
    let _guard = log.catch();
    let limit = Duration::from_secs(60);
    let open = |jobs| db.store.events(db.me, jobs);
    let run = async |statement: String| {
        let done = sqlx::raw_sql(AssertSqlSafe(statement));
        done.execute(&db.pool).await.unwrap();
    };
    let mut other = open(Some(vec![good]));
    let first = timeout(limit, other.next()).await.unwrap();
    assert!(matches!(first, Some(Ok(Event::Snapshot(_)))), "{first:?}");
    let mut copied = 0;
    for (n, (breaks, heals)) in [
        (
            "update jobs set include_folders = '[5]'",
            "update jobs set include_folders = '[]'",
        ),
        (
            "update mailboxes set current_folder = '5'",
            "update mailboxes set current_folder = null",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let of_bad = if breaks.contains("jobs") {
            "id"
        } else {
            "job_id"
        };
        let mut streams = [
            open(Some(vec![bad])),
            open(Some(vec![good, bad])),
            open(None),
        ];
        for stream in &mut streams {
            let first = timeout(limit, stream.next()).await.unwrap();
            assert!(matches!(first, Some(Ok(Event::Snapshot(_)))), "{first:?}");
        }
        run(format!(
            "{breaks} where {of_bad} = '{bad}'; select pg_notify('em_events', '')"
        ))
        .await;
        for stream in &mut streams {
            let end = timeout(limit, stream.next()).await.unwrap();
            assert!(matches!(end, Some(Err(StoreError::Database(_)))), "{end:?}");
        }
        // The page tries again and again.
        for _ in 0..3 {
            let first = timeout(limit, open(Some(vec![bad])).next()).await.unwrap();
            assert!(
                matches!(first, Some(Err(StoreError::Database(_)))),
                "{first:?}"
            );
        }
        copied += 1;
        run(format!("update mailboxes set migrated = {copied} where job_id = '{good}'; select pg_notify('em_events', '')")).await;
        let next = timeout(limit, other.next()).await.unwrap();
        assert!(
            matches!(&next, Some(Ok(Event::Progress(now))) if now.view.counts.migrated == copied),
            "{next:?}"
        );
        let text = log.text();
        assert_eq!(text.matches("cannot be read").count(), n + 1, "{text}");
        assert_eq!(text.matches(&format!("job={bad}")).count(), n + 1, "{text}");
        assert!(!text.contains("the event streams end"), "{text}");

        run(format!("{heals} where {of_bad} = '{bad}'")).await;
        let first = timeout(limit, open(Some(vec![bad])).next()).await.unwrap();
        assert!(matches!(first, Some(Ok(Event::Snapshot(_)))), "{first:?}");
    }
}
