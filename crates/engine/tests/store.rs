#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use common::{Db, db, store, tenant};
use emaigrator_core::{Access, FolderPath, JobStatus, MailboxStatus, Mode};
use emaigrator_engine::{Counts, Job, Page, StoreError};
use emaigrator_testkit::database;
use sqlx::PgPool;
use uuid::Uuid;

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
