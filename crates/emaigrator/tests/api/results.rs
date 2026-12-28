//! What a run has done, as the web app asks for it.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::{collections::BTreeSet, time::Duration};

use emaigrator_core::{ErrorCode, explain};
use emaigrator_testkit::{Fault, message};
use futures_util::future::join_all;
use reqwest::Method;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::time::{advance, pause, resume, timeout};
use uuid::Uuid;

use crate::{
    common::DATE,
    control::{Desk, ready},
    people::Server,
    support::{ADMIN, PASSWORD, SECRET, SOURCE, TestApp},
};

const SUBJECTS: [&str; 4] = ["Alpha", "Beta", "Gamma", "Delta"];

/// Four messages were in the source, and the destination refused one of them. The job stores subjects.
async fn partial(app: &TestApp) -> Desk<'_> {
    let desk = ready(app).await;
    for subject in SUBJECTS {
        let id = format!("<{subject}@source.com>");
        let mime = message(Some(&id), subject, "body", &[]);
        app.imap.append(SOURCE, "INBOX", "", DATE, &mime);
    }
    let scope = json!({ "isBatch": false, "pairs": [], "storeSubjects": true });
    desk.ask(Method::PUT, "/scope", &scope).await.is(200);
    app.graph.fault("POST /messages", 1, Fault::Status(413));
    desk.scan().await;
    desk.approve(&json!([])).await.is(200);
    desk.until("Partial").await;
    desk
}

impl Desk<'_> {
    async fn results(&self) -> Value {
        self.get("/results").await.is(200)
    }

    /// The items of one page, and its `nextAfter`.
    async fn audit(&self, query: &str) -> (Vec<Value>, Value) {
        let mut page = self.get(&format!("/audit{query}")).await.is(200);
        let next = page["nextAfter"].take();
        (page["items"].as_array().unwrap().clone(), next)
    }

    async fn found(&self, query: &str) -> usize {
        self.audit(query).await.0.len()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g23_every_message_of_a_run_is_in_the_log() {
    let app = TestApp::start().await;
    let desk = partial(&app).await;
    let (all, next) = desk.audit("").await;
    assert_eq!(next, json!(null));
    let of = |key: &str| -> Vec<String> {
        let mut all: Vec<_> = all.iter().map(|row| row[key].to_string()).collect();
        all.sort();
        all
    };
    let words = ["\"Failed\"", "\"Migrated\"", "\"Migrated\"", "\"Migrated\""];
    assert_eq!(of("status"), words);
    let subjects: BTreeSet<_> = SUBJECTS.map(|text| format!("\"{text}\"")).into();
    assert_eq!(of("subject").into_iter().collect::<BTreeSet<_>>(), subjects);
    for row in &all {
        let subject = row["subject"].as_str().unwrap();
        assert!(row["id"].is_string(), "{row}");
        assert_eq!(row["messageId"], format!("{subject}@source.com"));
        assert_eq!(row["date"], "2026-01-05T10:00:00Z", "{row}");
        assert_eq!(row["sourceFolder"], json!(["INBOX"]));
        assert_eq!(row["destFolder"], json!(["INBOX"]));
        assert!(row["sizeBytes"].as_i64().unwrap() > 0);
        assert_eq!(row["error"].is_null(), row["status"] == "Migrated", "{row}");
    }

    let (failed, _) = desk.audit("?failuresOnly=true").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["status"], "Failed");
    assert_eq!(desk.found("?failuresOnly=false").await, 4);

    for (limit, sizes) in [(3, vec![3, 1]), (2, vec![2, 2, 0]), (4, vec![4, 0])] {
        let (mut after, mut seen) = (String::new(), vec![]);
        for size in sizes {
            let (items, next) = desk.audit(&format!("?limit={limit}{after}")).await;
            assert_eq!(items.len(), size, "{limit}");
            assert_eq!(next.is_null(), size < limit, "{limit}: {next}");
            after = format!("&after={}", next.as_str().unwrap_or_default());
            seen.extend(items);
        }
        assert_eq!(seen, all, "{limit}");
    }
    let mailbox = all[0]["mailboxId"].as_str().unwrap();
    assert_eq!(desk.found(&format!("?mailboxId={mailbox}")).await, 4);
    let other = Uuid::now_v7();
    assert_eq!(desk.found(&format!("?mailboxId={other}")).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn g22_failures_carry_a_diagnosis_and_a_suggestion() {
    let app = TestApp::start().await;
    let desk = partial(&app).await;
    let shown = desk.results().await;
    let counts = json!({ "total": 4, "migrated": 3, "skipped": 0, "failed": 1 });
    assert_eq!(shown["counts"], counts);
    assert_eq!(
        (&shown["status"], &shown["matched"]),
        (&json!("Partial"), &json!(false))
    );
    let failures = shown["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1, "{shown}");
    assert_eq!(failures[0]["count"], 1);
    let error = &failures[0]["error"];
    let detail = error["detail"].as_str().unwrap();
    assert!(detail.starts_with("graph:413"), "{detail}");
    let rule = explain(&ErrorCode::new(detail)).unwrap();
    assert_eq!(error["diagnosis"], rule.diagnosis);
    assert_eq!(error["suggestion"], rule.suggestion);
    let (failed, _) = desk.audit("?failuresOnly=true").await;
    assert_eq!(&failed[0]["error"], error);

    let checked = |shown: &Value| {
        let at = shown["checkedAt"].as_str().unwrap();
        OffsetDateTime::parse(at, &Rfc3339).unwrap()
    };
    let ended = desk.get("").await.is(200)["finishedAt"].clone();
    let ended = OffsetDateTime::parse(ended.as_str().unwrap(), &Rfc3339).unwrap();
    assert!(checked(&shown) <= ended, "{shown}");
    assert_eq!(shown["folders"][0]["sourceCount"], 4);
    assert_eq!(shown["folders"][0]["destFound"], 3);

    // No number of the check is one of the ledger, and a second folder has a reason of its own.
    desk.sql(
        "update folders set source_count = 14, dest_found = 12, dest_missing = 2, dest_path = '[\"Post\"]',
             verified_at = '2027-01-31 08:00Z';
         insert into folders (mailbox_id, source_path, native, dest_path, verified_run, verified_at, source_count, dest_found, dest_missing)
             select mailbox_id, '[\"Sent\"]', 'Sent', '[\"Sent\"]', verified_run, '2027-01-31 07:00Z', 1, 0, 0 from folders;
         insert into ledger (mailbox_id, folder_id, identity_key, source_ref, status, run_no, error_code)
             select mailbox_id, id, 'k', 'r', 'Failed', verified_run, 'engine:message-crashed' from folders where native = 'Sent'",
    )
    .await;
    let shown = desk.results().await;
    let expected = OffsetDateTime::parse("2027-01-31T07:00:00Z", &Rfc3339).unwrap();
    assert_eq!(checked(&shown), expected);
    let reasons = shown["failures"].as_array().unwrap().iter();
    let reasons: Vec<_> = reasons.map(|row| row["error"]["code"].clone()).collect();
    assert_eq!(reasons, ["MESSAGE_CRASHED", "GRAPH_MESSAGE_TOO_LARGE"]);
    let folders = shown["folders"].as_array().unwrap();
    assert_eq!(folders.len(), 2, "{shown}");
    assert_eq!(folders[1]["source"], json!(["Sent"]));
    for (key, expected) in [
        ("source", json!(["INBOX"])),
        ("dest", json!(["Post"])),
        ("total", json!(4)),
        ("migrated", json!(3)),
        ("skipped", json!(0)),
        ("failed", json!(1)),
        ("toCompare", json!(0)),
        ("sourceCount", json!(14)),
        ("destFound", json!(12)),
        ("destMissing", json!(2)),
        ("error", json!(null)),
        ("mailboxId", failed[0]["mailboxId"].clone()),
    ] {
        assert_eq!(folders[0][key], expected, "{key}");
    }
    let (log, _) = desk.audit("?limit=1").await;
    assert_eq!(log[0]["sourceFolder"], json!(["INBOX"]));
    assert_eq!(log[0]["destFolder"], json!(["Post"]));

    // The copy is there, and a person has to compare it. The number of failed messages stays as it is.
    for code in [
        "engine:same-message-id",
        "engine:attachments-differ",
        "engine:attachment-unreadable",
        "engine:message-crashed",
    ] {
        desk.sql(&format!(
            "update ledger set error_code = '{code}' where error_code like 'engine:%'"
        ))
        .await;
        let sent = &desk.results().await["folders"][1];
        let compare = i32::from(code != "engine:message-crashed");
        assert_eq!(
            (&sent["failed"], &sent["toCompare"]),
            (&json!(1), &json!(compare)),
            "{code}"
        );
    }

    // Nobody has compared the folders: no number, above all no "0 missing", and no moment.
    desk.sql("update folders set verified_run = null").await;
    let shown = desk.results().await;
    assert_eq!(shown["checkedAt"], json!(null));
    for key in ["sourceCount", "destFound", "destMissing"] {
        assert_eq!(shown["folders"][0][key], json!(null), "{key}");
    }

    desk.sql("update folders set error_code = 'imap:command-no'")
        .await;
    let shown = desk.results().await;
    let refused = explain(&ErrorCode::new("imap:command-no")).unwrap();
    let error = &shown["folders"][0]["error"];
    assert_eq!(error["detail"], "imap:command-no");
    assert_eq!(error["diagnosis"], refused.diagnosis);
    assert_eq!(shown["matched"], json!(null));
}

/// Worth knowing, and no failure: no other part of the answer changes.
#[tokio::test(flavor = "multi_thread")]
async fn mail_new_16_a_note_is_no_failure() {
    let app = TestApp::start().await;
    let desk = partial(&app).await;
    let before = desk.results().await;
    assert_eq!(before["notes"], json!([]));
    desk.sql("update ledger set error_code = 'gmail:date-from-header' where status = 'Migrated'")
        .await;
    let mut shown = desk.results().await;
    let notes = shown["notes"].take();
    let note = explain(&ErrorCode::new("gmail:date-from-header")).unwrap();
    assert_eq!(notes.as_array().map(Vec::len), Some(1), "{notes}");
    assert_eq!(notes[0]["count"], 3);
    assert_eq!(notes[0]["error"]["code"], "GMAIL_DATE_FROM_HEADER");
    assert_eq!(notes[0]["error"]["diagnosis"], note.diagnosis);
    shown["notes"] = json!([]);
    assert_eq!(shown, before);

    // The log names it with the message, which is no failed one.
    assert_eq!(desk.found("?failuresOnly=true").await, 1);
    let (log, _) = desk.audit("").await;
    let of_note = |row: &&Value| row["error"]["code"] == "GMAIL_DATE_FROM_HEADER";
    let named: Vec<_> = log.iter().filter(of_note).collect();
    assert_eq!(named.len(), 3);
    assert!(named.iter().all(|row| row["status"] == "Migrated"));
}

#[tokio::test(flavor = "multi_thread")]
async fn wrk_new_19_a_page_opened_later_shows_the_failures() {
    let app = TestApp::start().await;
    let desk = partial(&app).await;
    let first = desk.results().await;
    let client = app.client();
    let sign_in = client.post(format!("{}/api/v1/auth/login", app.url));
    let sign_in = sign_in.json(&json!({ "email": ADMIN, "password": PASSWORD }));
    assert_eq!(sign_in.send().await.unwrap().status(), 200);
    let later = Desk { client, ..desk };
    let shown = later.results().await;
    assert_eq!(shown, first);
    assert_eq!(shown["failures"][0]["count"], 1);
    let text = shown.to_string();
    for private in ["Exception", "@", "Alpha", "Beta", "Gamma", "Delta"] {
        assert!(!text.contains(private), "{private}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_17_search_never_reveals_a_hidden_subject() {
    let app = TestApp::start().await;
    let desk = partial(&app).await;
    // The names of the messages must not give the subjects away here.
    desk.sql("update ledger set message_id = id || '@x'").await;
    for (text, count) in [("alpha", 1), ("ALPHA", 1), ("%25", 0), ("INBOX", 4)] {
        assert_eq!(desk.found(&format!("?q={text}")).await, count, "{text}");
    }
    let (items, _) = desk.audit("?q=alpha").await;
    assert_eq!(items[0]["subject"], "Alpha");

    desk.sql("update jobs set store_subjects = false").await;
    let stored = "select count(*) from ledger where subject is not null";
    assert_eq!(desk.value(stored).await, "4");
    for more in ["", "&failuresOnly=true", "&limit=1", "&after=1"] {
        let of = async |text: &str| {
            let answer = desk.get(&format!("/audit?q={text}{more}")).await;
            (answer.status, answer.body)
        };
        let hidden = of("alpha").await;
        assert_eq!(hidden, of("nobody-wrote-this").await, "{more}");
        assert_eq!(hidden.1, json!({ "items": [], "nextAfter": null }));
    }
    let (items, _) = desk.audit("?q=inbox").await;
    assert_eq!(items.len(), 4);
    assert!(items.iter().all(|row| row["subject"].is_null()));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_odd_query_is_refused_by_name_and_never_a_500() {
    let app = TestApp::start().await;
    let desk = partial(&app).await;
    for (query, field) in [
        ("q=%00", "q"),
        ("q=a%00b", "q"),
        ("failuresOnly=", "failuresOnly"),
        ("failuresOnly=1", "failuresOnly"),
        ("mailboxId=1", "mailboxId"),
        ("mailboxId=", "mailboxId"),
        ("after=", "after"),
        ("after=x", "after"),
        ("after=1.5", "after"),
        ("after=9223372036854775808", "after"),
        ("limit=", "limit"),
        ("limit=0", "limit"),
        ("limit=-1", "limit"),
        ("limit=501", "limit"),
        ("limit=65536", "limit"),
    ] {
        let refused = desk.get(&format!("/audit?{query}")).await;
        refused.names(400, "VALIDATION_FAILED", &[field]);
    }
    let all = "/audit?q=%00&failuresOnly=x&mailboxId=x&after=x&limit=x";
    let names = ["after", "failuresOnly", "limit", "mailboxId", "q"];
    let refused = desk.get(all).await;
    refused.names(400, "VALIDATION_FAILED", &names);
    // A misspelled filter must not show every row as if it were the answer.
    for query in ["failures=true", "q=a&q=b", "q=%FF%FE&x"] {
        desk.get(&format!("/audit?{query}")).await.is(400);
    }

    let long = "alpha".repeat(10_000);
    let subject = "subject".repeat(30);
    desk.sql(&format!(
        "update ledger set subject = '{subject}x' where subject = 'Beta'"
    ))
    .await;
    for (query, count) in [
        ("q=", 4),
        ("q=%20", 4),
        ("q=%09%20", 4),
        ("q=%20alpha%20", 1),
        ("q=%3CAlpha@source.com%3E", 1),
        ("q=%20%3CAlpha@source.com%3E%20", 1),
        ("q=%3CAlpha", 0),
        // Only one pair goes.
        ("q=%3C%3CAlpha@source.com%3E%3E", 0),
        // As long as the subject, and other only at its end.
        (&format!("q={subject}x"), 1),
        (&format!("q={subject}y"), 0),
        ("q=%5C", 0),
        ("q=%F0%9F%90%9F", 0),
        ("q=%27%3B--", 0),
        ("q=%FF", 0),
        ("limit=500", 4),
        ("after=0", 4),
        ("after=-1", 4),
        ("after=-9223372036854775808", 4),
        ("after=9223372036854775807", 0),
        (&format!("q={long}"), 0),
    ] {
        let query = format!("?{query}");
        assert_eq!(desk.found(&query).await, count, "{query:.40}");
    }
}

/// One such message must not hide the 499 others of its page.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_from_an_impossible_year_is_shown_without_a_date() {
    let app = TestApp::start().await;
    let desk = partial(&app).await;
    let first = "where id = (select min(id) from ledger)";
    desk.sql(&format!(
        "update ledger set message_date = '0044-03-15 12:00:00+00 BC' {first};
         update ledger set message_date = '1969-07-20 20:17Z' where id = (select id from ledger order by id offset 2 limit 1)"
    ))
    .await;
    let (items, _) = desk.audit("").await;
    assert_eq!(items.len(), 4);
    assert_eq!(items[0]["date"], json!(null));
    // Before the first day of the computers, and a year like any other.
    assert_eq!(items[2]["date"], "1969-07-20T20:17:00Z");
    assert_eq!(items[1]["date"], "2026-01-05T10:00:00Z");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_has_its_duration_and_the_day_when_its_log_goes() {
    // The last one is for ever: no calendar has such a day.
    for (kept, days) in [(None, Some(90)), (Some(7), Some(7)), (Some(u32::MAX), None)] {
        let app = TestApp::start_with(|settings| {
            if let Some(kept) = kept {
                settings.retention.ledger_days = kept;
            }
        })
        .await;
        let desk = ready(&app).await;
        let shown = desk.results().await;
        assert_eq!(shown["durationSeconds"], json!(null));
        assert_eq!(shown["logDeletesAt"], json!(null));
        assert_eq!(
            (&shown["status"], &shown["matched"]),
            (&json!("Draft"), &json!(null))
        );

        desk.sql(
            "insert into mailboxes (id, job_id, position, source_account, dest_account, status, started_at, finished_at, total, migrated)
                 values (gen_random_uuid(), $job, 2, 'b@old.example.com', 'b@new.example.com', 'Completed',
                     '2027-01-31 08:00Z', '2027-01-31 08:01Z', 2, 2);
             update mailboxes set status = 'Running', total = 3, migrated = 3, started_at = '2027-01-31 08:00:30Z' where position = 1;
             update jobs set status = 'Running', run_no = 1, started_at = '2027-01-31 08:00Z'",
        )
        .await;
        // The first mailbox is still at work.
        let shown = desk.results().await;
        for key in ["durationSeconds", "logDeletesAt", "matched"] {
            assert_eq!(shown[key], json!(null), "{key}");
        }

        // The second began first, and the first ended last.
        desk.sql(
            "update mailboxes set status = 'Completed', finished_at = '2027-01-31 08:01:30.9Z' where position = 1;
             update jobs set status = 'Completed', finished_at = '2027-01-31 08:01:31Z'",
        )
        .await;
        let shown = desk.results().await;
        assert_eq!(shown["durationSeconds"], 90);
        let ended = OffsetDateTime::parse("2027-01-31T08:01:31Z", &Rfc3339).unwrap();
        let goes = days.map(|days| {
            (ended + time::Duration::days(days))
                .format(&Rfc3339)
                .unwrap()
        });
        assert_eq!(shown["logDeletesAt"], json!(goes));

        // Cancelled before a worker took it.
        desk.sql(
            "update mailboxes set started_at = null, status = 'Cancelled' where position = 2;
             update jobs set status = 'Cancelled'",
        )
        .await;
        let shown = desk.results().await;
        assert_eq!(shown["status"], "Cancelled");
        for key in ["durationSeconds", "matched"] {
            assert_eq!(shown[key], json!(null), "{key}");
        }

        // The records are gone, the numbers stay, and nothing is left to delete.
        let store = &app.state.store;
        store
            .delete_data(emaigrator_core::Access::System, desk.id)
            .await
            .unwrap();
        let shown = desk.results().await;
        assert_eq!(shown["counts"]["migrated"], 5);
        for key in ["matched", "logDeletesAt"] {
            assert_eq!(shown[key], json!(null), "{key}");
        }
        assert_eq!(
            (&shown["folders"], &shown["failures"]),
            (&json!([]), &json!([]))
        );
        assert_eq!(desk.found("").await, 0);
    }
}

/// The log of a person who has left belongs to the organization, not to other ones.
#[tokio::test(flavor = "multi_thread")]
async fn the_job_of_a_person_who_has_left_is_still_there_for_the_others() {
    let app = TestApp::start().await;
    let desk = partial(&app).await;
    let before = desk.results().await;
    let colleague = app.second_tenant().await;
    desk.sql(
        "update users set tenant_id = (select tenant_id from jobs where id = $job) where email like '%@second.example.com'",
    )
    .await;
    desk.sql(&format!("delete from users where email = '{ADMIN}'"))
        .await;
    for path in ["/results", "/audit"] {
        desk.get(path).await.refused(401, "UNAUTHENTICATED");
    }
    let client = colleague;
    let desk = Desk { client, ..desk };
    assert_eq!(desk.results().await, before);
    assert_eq!(desk.found("").await, 4);
}

/// One thread, so that the clock can be moved.
#[tokio::test]
async fn a_page_that_waits_too_long_gives_its_connection_back() {
    let app = TestApp::start_with(|settings| settings.database.max_connections = 8).await;
    let desk = ready(&app).await;
    let mut holder = app.pool.begin().await.unwrap();
    // The last table that both read, so that the transaction is open.
    let lock = "lock table folders, ledger in access exclusive mode";
    sqlx::query(lock).execute(&mut *holder).await.unwrap();
    let paths = ["/results", "/results", "/results", "/audit", "/audit"];
    let asked = join_all(paths.map(|path| desk.get(path)));
    let pass = async |seconds: u64| {
        pause();
        advance(Duration::from_secs(seconds)).await;
        resume();
        let live = format!("{}/health/live", app.url);
        assert_eq!(app.client().get(live).send().await.unwrap().status(), 200);
    };
    let late = async {
        app.waiting(5).await;
        pass(60).await;
    };
    let asked = async { timeout(Duration::from_secs(90), asked).await };
    let (answers, ()) = tokio::join!(asked, late);
    for answer in answers.unwrap() {
        answer.refused(500, "INTERNAL");
    }
    // The tables are still locked. The engine listens on one of the eight.
    for _ in 0..8 {
        pass(1).await;
    }
    let places = join_all((0..7).map(|_| app.state.store.pool().acquire()));
    let places = timeout(Duration::from_secs(5), places).await.unwrap();
    assert!(places.iter().all(Result::is_ok));
}

/// The real program, with its most talkative log.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_of_the_results_is_in_the_log() {
    let mut app = TestApp::start().await;
    let id = partial(&app).await.id;
    let server = Server::start(&app.pool, &[]).await;
    app.url.clone_from(&server.url);
    let client = app.second_tenant().await;
    let app = &app;
    let desk = Desk { app, client, id };
    desk.sql("update jobs set tenant_id = (select max(tenant_id::text)::uuid from users) where id = $job")
        .await;
    desk.results().await;
    assert_eq!(desk.found("?q=Alpha").await, 1);
    desk.get("/audit?q=Gamma%00").await.is(400);
    desk.get("/audit?q=Gamma&limit=0").await.is(400);
    desk.sql("alter table ledger rename to gone").await;
    desk.get("/results").await.refused(500, "INTERNAL");
    desk.get("/audit?q=Delta").await.refused(500, "INTERNAL");
    let log = server.text().to_lowercase();
    assert_eq!(log.matches("a request failed").count(), 2, "{log}");
    let hidden = ["alpha", "gamma", "delta", "source.com", "inbox", SECRET];
    for private in hidden {
        assert!(!log.contains(&private.to_lowercase()), "{private}: {log}");
    }
}
