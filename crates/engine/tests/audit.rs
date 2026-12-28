//! The rows of the report, and what the command line asks the store.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use common::{Db, approved, db, store, tenant};
use emaigrator_core::{Access, ErrorCode};
use emaigrator_engine::{AuditFilter, AuditRow, LEASE, Page, StoreError, queue};
use uuid::Uuid;

const X: &str = "x@new.example.com";

async fn store_subjects(db: &Db, job: Uuid, on: bool) {
    let set = sqlx::query("update jobs set store_subjects = $2 where id = $1");
    let set = set.bind(job).bind(on).execute(&db.pool).await;
    set.unwrap();
}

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
             select mailbox_id, id, $2, $2, $2, $3, $4, 1, case when $4 = 'Failed' then 'graph:gone' when $4 in ('Migrated','Writing') then 'gmail:label-replaced' end, 7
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
    store_subjects(&db, job, true).await;
    let inbox = [
        ("<1@x>", Some("Lunch on Friday"), "Migrated"),
        ("<2@x>", None, "Skipped"),
        ("<3@x>", None, "Failed"),
        ("<4@x>", None, "Pending"),
        ("<6@x>", None, "Writing"),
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
            vec!["<6@x>", "<5@x>"]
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
    assert_eq!(search("").await.len(), 6);
    // A message that is still on its way has not arrived with a change.
    let all = audit(AuditFilter::default(), Page::default()).await;
    let codes = all
        .iter()
        .map(|row| row.error_code.as_ref().map(ErrorCode::as_str));
    let note = Some("gmail:label-replaced");
    let codes: Vec<_> = codes.collect();
    assert_eq!(codes, [note, None, Some("graph:gone"), None, None, note]);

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
    assert_eq!(of_mailbox(row.mailbox).await, 6);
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

/// One row as a person sees it: id, mailbox, folders, message id, subject, whether it failed.
#[derive(Clone, Debug)]
struct Seen {
    id: i64,
    mailbox: Uuid,
    folders: [&'static str; 2],
    message_id: String,
    subject: Option<String>,
    failed: bool,
}

/// Three jobs whose rows lie between each other, each with two mailboxes of two folders.
async fn mixed(db: &Db) -> Vec<(Uuid, Vec<Seen>)> {
    const FOLDERS: [[&str; 2]; 2] = [["Sales/100%", "Sold"], [r#"a\b "🐟""#, "Old/Fish"]];
    let mut jobs = vec![];
    for _ in 0..3 {
        let pairs = [("a@old.example.com", X), ("b@old.example.com", X)];
        let job = approved(db, &pairs).await;
        store_subjects(db, job, true).await;
        jobs.push((job, vec![]));
    }
    let mut places = vec![];
    for (at, (job, _)) in jobs.iter().enumerate() {
        let mailboxes: Vec<Uuid> =
            sqlx::query_scalar("select id from mailboxes where job_id = $1 order by position")
                .bind(job)
                .fetch_all(&db.pool)
                .await
                .unwrap();
        for mailbox in mailboxes {
            for folders in FOLDERS {
                let [source, dest] = folders.map(|path| path.split('/').collect::<Vec<_>>());
                let folder: i64 = sqlx::query_scalar(
                    "insert into folders (mailbox_id, source_path, native, dest_path) values ($1, $2, 'n', $3) returning id",
                )
                .bind(mailbox)
                .bind(sqlx::types::Json(source))
                .bind(sqlx::types::Json(dest))
                .fetch_one(&db.pool)
                .await
                .unwrap();
                places.push((at, mailbox, folder, folders));
            }
        }
    }
    for n in 0..360_usize {
        let (at, mailbox, folder, folders) = places[n * 7 % places.len()];
        let message_id = format!("<{n}@X>");
        // Some of them are long.
        let end = if n % 4 == 1 {
            ". ".repeat(200) + "The end"
        } else {
            String::new()
        };
        let subject = (n % 3 > 0).then(|| format!("Fish {n} \u{1f41f} 5%{end}"));
        let failed = n % 5 == 0;
        let id = sqlx::query_scalar(
            "insert into ledger (mailbox_id, folder_id, identity_key, source_ref, message_id, subject, status, run_no)
             values ($1, $2, $3, $3, $3, $4, case when $5 then 'Failed' else 'Migrated' end, 1) returning id",
        )
        .bind(mailbox)
        .bind(folder)
        .bind(&message_id)
        .bind(&subject)
        .bind(failed)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        jobs[at].1.push(Seen {
            id,
            mailbox,
            folders,
            message_id,
            subject,
            failed,
        });
    }
    // A run writes its rows once more, so they lie in another order than their ids. With the numbers of `analyze`
    // PostgreSQL reads a table this small as it lies.
    let again = sqlx::raw_sql("update ledger set run_no = 1 where id % 3 = 0; analyze ledger");
    again.execute(&db.pool).await.unwrap();
    jobs
}

/// Each filter with each size of a page gives the rows of this job that a person would pick by hand, once and in order.
#[tokio::test]
async fn every_filter_finds_its_rows_among_those_of_other_jobs() {
    let db = db().await;
    let jobs = mixed(&db).await;
    let (job, rows) = &jobs[1];
    let long = "fish".repeat(50_000);
    let texts = [
        "",
        "FISH",
        "sales/100%",
        "100%",
        "%",
        "_",
        "sold",
        "old/fish",
        r"A\B",
        "\"\u{1f41f}\"",
        "\u{1f41f} 5%",
        "@x>",
        "<1",
        // The end of one text and the start of the next.
        "> fish",
        "5% <",
        "[",
        "migrated",
        "the end",
        &long,
    ];
    let texts = texts.map(Some).into_iter().chain([None]);
    let mailboxes = [None, Some(rows[0].mailbox), Some(jobs[0].1[0].mailbox)];
    for (search, limit) in texts.flat_map(|text| [(text, 7), (text, 500)]) {
        for mailbox in mailboxes {
            for failures_only in [false, true] {
                let expected = rows.iter().filter(|row| {
                    let subject = row.subject.as_deref();
                    let texts = row.folders.into_iter().chain(subject);
                    let mut texts = texts.chain([row.message_id.as_str()]);
                    let fits = |text: &str| {
                        texts.any(|own| own.to_lowercase().contains(&text.to_lowercase()))
                    };
                    search.is_none_or(fits)
                        && mailbox.is_none_or(|id| id == row.mailbox)
                        && (row.failed || !failures_only)
                });
                let expected: Vec<_> = expected
                    .map(|row| (row.id, row.mailbox, row.subject.clone()))
                    .collect();
                let mut found = vec![];
                loop {
                    let filter = AuditFilter {
                        search: search.map(Into::into),
                        failures_only,
                        mailbox,
                    };
                    let page = Page {
                        after: found.last().map(|(id, ..): &(i64, _, _)| id.to_string()),
                        limit: Some(limit),
                    };
                    let page = db.store.audit(db.me, *job, filter, page).await.unwrap();
                    let is_last = page.len() < limit as usize;
                    found.extend(
                        page.into_iter()
                            .map(|row| (row.id, row.mailbox, row.subject)),
                    );
                    if is_last {
                        break;
                    }
                }
                let search = search.map(|text| text.chars().take(20).collect::<String>());
                assert_eq!(
                    found, expected,
                    "{search:?} {limit} {mailbox:?} {failures_only}"
                );
            }
        }
    }
}

/// `store_subjects` off means that nobody reads a subject, also one that an earlier setting stored.
#[tokio::test]
async fn a_hidden_subject_is_not_shown_and_not_found() {
    let db = db().await;
    let (job, rows) = mixed(&db).await.swap_remove(0);
    store_subjects(&db, job, false).await;
    let audit = async |search: Option<&str>| {
        let search = search.map(Into::into);
        let filter = AuditFilter {
            search,
            ..AuditFilter::default()
        };
        let limit = Some(500);
        let page = Page { after: None, limit };
        db.store.audit(db.me, job, filter, page).await.unwrap()
    };
    let all = audit(None).await;
    assert_eq!(all.len(), rows.len());
    assert!(all.iter().all(|row| row.subject.is_none()));
    assert!(rows.iter().any(|row| row.subject.is_some()));
    assert!(audit(Some("\u{1f41f} 5%")).await.is_empty());
    // Nobody hides the message id.
    let own = audit(Some(&rows[0].message_id)).await;
    assert_eq!(
        own.iter().map(|row| row.id).collect::<Vec<_>>(),
        [rows[0].id]
    );
    // The rows of the folder with this name, and no other.
    let fish = audit(Some("fish")).await;
    assert!(!fish.is_empty() && fish.len() < rows.len());
    assert!(
        fish.iter()
            .all(|row| row.dest.segments() == ["Old", "Fish"])
    );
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
