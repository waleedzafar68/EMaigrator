//! The rows of the report, and what the command line asks the store.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use common::{Db, approved, db, store, tenant};
use emaigrator_core::Access;
use emaigrator_engine::{AuditFilter, AuditRow, LEASE, Page, StoreError, queue};
use uuid::Uuid;

const X: &str = "x@new.example.com";

/// One folder of the only mailbox, and these rows: message id, subject, status.
async fn folder(db: &Db, job: Uuid, path: &[&str], rows: &[(&str, Option<&str>, &str)]) {
    let folder: i64 = sqlx::query_scalar(
        "insert into folders (mailbox_id, source_path, native, dest_path)
         select id, $2, 'n', $2 from mailboxes where job_id = $1 returning id",
    )
    .bind(job)
    .bind(sqlx::types::Json(path))
    .fetch_one(&db.pool)
    .await
    .unwrap();
    for (id, subject, status) in rows {
        sqlx::query(
            "insert into ledger (mailbox_id, folder_id, identity_key, source_ref, message_id, subject, status, run_no,
                                 error_code, size_bytes)
             select mailbox_id, id, $2, $2, $2, $3, $4, 1, case when $4 = 'Failed' then 'graph:gone' end, 7
             from folders where id = $1",
        )
        .bind(folder)
        .bind(id)
        .bind(subject)
        .bind(status)
        .execute(&db.pool)
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn audit_pages_and_searches() {
    let db = db().await;
    let job = approved(&db, &[("a@old.example.com", X)]).await;
    let inbox = [
        ("<1@x>", Some("Lunch on Friday"), "Migrated"),
        ("<2@x>", None, "Skipped"),
        ("<3@x>", None, "Failed"),
        ("<4@x>", None, "Pending"),
    ];
    folder(&db, job, &["Inbox"], &inbox).await;
    folder(&db, job, &["Sales", "100%"], &[("<5@x>", None, "Migrated")]).await;
    let audit = async |filter: AuditFilter, page: Page| -> Vec<AuditRow> {
        db.store.audit(db.me, job, filter, page).await.unwrap()
    };
    let ids = |rows: &[AuditRow]| -> Vec<String> {
        let ids = rows.iter().map(|row| row.message_id.clone().unwrap());
        ids.collect()
    };

    let (mut after, mut pages) = (None, vec![]);
    loop {
        let limit = Some(2);
        let page = audit(AuditFilter::default(), Page { after, limit }).await;
        let Some(last) = page.last() else { break };
        after = Some(last.id.to_string());
        pages.push(ids(&page));
    }
    assert_eq!(
        pages,
        [
            vec!["<1@x>", "<2@x>"],
            vec!["<3@x>", "<4@x>"],
            vec!["<5@x>"]
        ]
    );

    let search = async |text: &str| {
        let search = Some(text.to_owned());
        let filter = AuditFilter {
            search,
            ..AuditFilter::default()
        };
        ids(&audit(filter, Page::default()).await)
    };
    assert_eq!(search("%").await, ["<5@x>"]);
    assert_eq!(search("lunch ON").await, ["<1@x>"]);
    assert_eq!(search("<3@X>").await, ["<3@x>"]);
    assert_eq!(search("").await.len(), 5);

    let failures_only = AuditFilter {
        failures_only: true,
        ..AuditFilter::default()
    };
    let failed = audit(failures_only, Page::default()).await;
    let [row] = &failed[..] else {
        panic!("{failed:?}")
    };
    assert_eq!((row.status, row.size), ("Failed", Some(7)));
    assert_eq!(row.error_code.as_ref().unwrap().as_str(), "graph:gone");
    assert_eq!(row.source.segments(), ["Inbox"]);
    assert_eq!(row.dest.segments(), ["Inbox"]);

    let of_mailbox = async |mailbox| {
        let filter = AuditFilter {
            mailbox: Some(mailbox),
            ..AuditFilter::default()
        };
        audit(filter, Page::default()).await.len()
    };
    assert_eq!(of_mailbox(row.mailbox).await, 5);
    assert_eq!(of_mailbox(Uuid::now_v7()).await, 0);

    // Input that the caller should have checked is no error of the database.
    for (search, after) in [(Some("a\0b"), None), (None, Some("x"))] {
        let filter = AuditFilter {
            search: search.map(Into::into),
            ..AuditFilter::default()
        };
        let page = Page {
            after: after.map(Into::into),
            limit: None,
        };
        let refused = db.store.audit(db.me, job, filter, page).await;
        assert!(
            matches!(refused, Err(StoreError::NotReady("VALIDATION_FAILED"))),
            "{refused:?}"
        );
    }

    let other = Access::Tenant(tenant(&db.pool).await);
    let hidden = db
        .store
        .audit(other, job, AuditFilter::default(), Page::default())
        .await;
    assert!(matches!(hidden, Err(StoreError::NotFound)), "{hidden:?}");
}

#[tokio::test]
async fn two_starts_make_one_tenant() {
    let pool = emaigrator_testkit::database().await;
    let (one, two) = (store(&pool).await, store(&pool).await);
    one.migrate().await.unwrap();
    let count = async || -> i64 {
        let count = sqlx::query_scalar("select count(*) from tenants");
        count.fetch_one(&pool).await.unwrap()
    };
    // Many rounds, because a race does not show each time.
    for _ in 0..20 {
        let (a, b) = tokio::join!(one.install_tenant(), two.install_tenant());
        assert_eq!(a.unwrap(), b.unwrap());
        assert_eq!(count().await, 1);
        sqlx::query("delete from tenants")
            .execute(&pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_held_lane_is_seen() {
    let db = db().await;
    let mine = approved(&db, &[("a@old.example.com", X)]).await;
    let held = async || db.store.lane_is_held(db.me, mine).await.unwrap();
    let theirs = approved(&db, &[("b@old.example.com", X)]).await;
    assert!(!held().await);

    let pool = db.store.pool();
    let claimed = queue::claim(pool, "other", LEASE, Some(theirs)).await;
    let claimed = claimed.unwrap().unwrap();
    assert!(held().await);

    let over = "update work set lease_until = now() - interval '1 s' where id = $1";
    sqlx::query(over)
        .bind(claimed.id)
        .execute(pool)
        .await
        .unwrap();
    assert!(!held().await);

    sqlx::query("delete from jobs where id = $1")
        .bind(theirs)
        .execute(pool)
        .await
        .unwrap();
    let own = queue::claim(pool, "own", LEASE, Some(mine)).await.unwrap();
    assert!(own.is_some());
    assert!(held().await);

    let other = Access::Tenant(tenant(&db.pool).await);
    let hidden = db.store.lane_is_held(other, mine).await;
    assert!(matches!(hidden, Err(StoreError::NotFound)), "{hidden:?}");
}
