//! F-4: mail that comes during a move is copied by a second run, before the old mailbox goes.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::time::Duration;

use emaigrator_core::RetentionSettings;
use emaigrator_engine::sweep;
use emaigrator_testkit::{Fault, message};
use reqwest::Method;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    common::DATE,
    control::{Desk, mail, ready},
    support::{DEST, SOURCE, TestApp},
};

const SECRETS: &str = "select count(*) from credentials where job_id = $job";
const LEDGER: &str = "select jsonb_agg(to_jsonb(l) order by l.id) from ledger l";

/// Ten messages are copied. `days`: how long the passwords stay after that.
async fn first_pass(app: &TestApp, days: Option<i64>) -> Desk<'_> {
    let desk = ready(app).await;
    mail(app, 1..=10);
    let until = days.map(|days| OffsetDateTime::now_utc() + time::Duration::days(days));
    let until = until.map(|until| until.format(&Rfc3339).unwrap());
    let scope = json!({ "isBatch": false, "pairs": [], "keepSecretsUntil": until });
    desk.ask(Method::PUT, "/scope", &scope).await.is(200);
    desk.scan().await;
    desk.approve(&json!([])).await.is(200);
    desk.until("Completed").await;
    desk
}

async fn has_secrets(desk: &Desk<'_>) -> [bool; 2] {
    let shown = desk.get("").await.is(200);
    ["from", "to"].map(|side| shown["connections"][side]["hasSecret"] == json!(true))
}

/// Runs it again, to this end. Gives the run, its results, and its total, copied, already there and failed.
async fn again(desk: &Desk<'_>, end: &str) -> (String, Value, [i64; 4]) {
    desk.post("/rerun").await.is(200);
    desk.until(end).await;
    let shown = desk.get("/results").await.is(200);
    let counts = ["total", "migrated", "skipped", "failed"];
    let counts = counts.map(|key| shown["counts"][key].as_i64().unwrap());
    let run = desk.value("select run_no from jobs where id = $job").await;
    (run, shown, counts)
}

#[tokio::test(flavor = "multi_thread")]
async fn f4_second_pass_copies_only_new_mail() {
    for is_deleted in [true, false] {
        let app = TestApp::start().await;
        let desk = first_pass(&app, Some(2)).await;
        let there = |folder: &str| app.graph.folder(DEST, &[folder]);
        let old = there("Inbox");
        assert_eq!(old.len(), 10);
        app.imap.add_folder(SOURCE, "Later", "");
        // The last one has the Message-ID of the first message.
        for (folder, id) in [("INBOX", "11"), ("Later", "12"), ("INBOX", "1")] {
            let mime = message(Some(&format!("<{id}@source.com>")), "new", "later", &[]);
            app.imap.append(SOURCE, folder, "", DATE, &mime);
        }
        let gone = &old[4];
        if is_deleted {
            app.graph.remove(DEST, &["Inbox"], &gone.id);
        }

        let end = if is_deleted { "Partial" } else { "Completed" };
        let (run, shown, counts) = again(&desk, end).await;
        assert_eq!((&*run, counts), ("2", [13, 3, 10, 0]), "{shown}");
        assert_eq!(shown["matched"], json!(!is_deleted), "{shown}");
        let folders = shown["folders"].as_array().unwrap();
        let missing = folders.iter().map(|row| row["destMissing"].as_i64());
        assert_eq!(missing.sum::<Option<i64>>(), Some(i64::from(is_deleted)));
        // Nothing twice, and what a person deleted does not come back.
        let inbox = there("Inbox");
        assert_eq!(
            (inbox.len(), there("Later").len()),
            (12 - usize::from(is_deleted), 1)
        );
        let copies = inbox
            .iter()
            .filter(|copy| copy.internet_message_id == gone.internet_message_id);
        assert_eq!(copies.count(), usize::from(!is_deleted));
        assert_eq!(
            inbox.iter().filter(|copy| copy.id == gone.id).count(),
            usize::from(!is_deleted)
        );
    }
}

/// The page sends a person to a new migration when the end date of the first one has passed.
#[tokio::test(flavor = "multi_thread")]
async fn f4_a_new_migration_copies_the_mail_after_the_end_date_and_nothing_twice() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    mail(&app, 1..=10);
    // Without a Message-ID a copy is known by its content.
    let bare = message(None, "no id", "text", &[]);
    app.imap.append(SOURCE, "INBOX", "", DATE, &bare);
    let until = OffsetDateTime::now_utc() + time::Duration::days(2);
    let until = until.format(&Rfc3339).unwrap();
    let limited = json!({ "isBatch": false, "pairs": [], "before": "2026-02-01T00:00:00Z", "keepSecretsUntil": until });
    desk.ask(Method::PUT, "/scope", &limited).await.is(200);
    desk.scan().await;
    desk.approve(&json!([])).await.is(200);
    desk.until("Completed").await;
    let newer = message(Some("<new@source.com>"), "new", "text", &[]);
    let march = "05-Mar-2026 10:00:00 +0000";
    app.imap.append(SOURCE, "INBOX", "", march, &newer);
    let there = || app.graph.folder(DEST, &["Inbox"]).len();
    let (_, shown, [_, copied, _, failed]) = again(&desk, "Completed").await;
    assert_eq!(([copied, failed], there()), ([0, 0], 11), "{shown}");
    assert_eq!(shown["matched"], json!(true)); // the page has to say what this leaves out

    let next = Desk {
        app: &app,
        client: desk.client.clone(),
        id: app.another_job(&desk.client).await,
    };
    next.scan().await;
    next.approve(&json!([])).await.is(200);
    next.until("Completed").await;
    let shown = next.get("/results").await.is(200);
    assert_eq!(shown["matched"], json!(true), "{shown}");
    assert_eq!(shown["counts"]["migrated"], json!(1), "{shown}");
    assert_eq!(there(), 12);
}

#[tokio::test(flavor = "multi_thread")]
async fn f4_passwords_go_on_the_chosen_day() {
    let app = TestApp::start().await;
    let desk = first_pass(&app, Some(2)).await;
    let round = async || {
        let settings = RetentionSettings::default();
        sweep(&app.state.store, settings).await.unwrap();
    };
    let is_over =
        "update jobs set keep_secrets_until = now() - interval '1 second' where id = $job";
    round().await;
    assert_eq!(desk.value(SECRETS).await, "2");
    assert_eq!(has_secrets(&desk).await, [true; 2]);

    // The day comes while a pass is on its way.
    mail(&app, 11..=11);
    let slow = Fault::Delay(Duration::from_secs(4));
    app.graph.fault("POST /messages", 1, slow);
    desk.post("/rerun").await.is(200);
    desk.sql(is_over).await;
    round().await;
    assert_eq!(desk.value(SECRETS).await, "2");
    assert_eq!(desk.get("").await.is(200)["status"], "Running");
    desk.until("Completed").await;
    assert_eq!(desk.value(SECRETS).await, "0");

    // It comes after the pass.
    for side in ["from", "to"] {
        desk.renew(side).await.is(200);
    }
    desk.sql("update jobs set keep_secrets_until = now() + interval '1 day' where id = $job")
        .await;
    again(&desk, "Completed").await;
    round().await;
    assert_eq!(desk.value(SECRETS).await, "2");
    desk.sql(is_over).await;
    round().await;
    assert_eq!(desk.value(SECRETS).await, "0");
    assert_eq!(has_secrets(&desk).await, [false; 2]);
}

#[tokio::test(flavor = "multi_thread")]
async fn f4_second_pass_without_passwords_changes_nothing() {
    let app = TestApp::start().await;
    let desk = first_pass(&app, None).await;
    assert_eq!(desk.value(SECRETS).await, "0");
    let state = async || {
        let run = "select concat(status, ' ', run_no) from jobs where id = $job";
        (desk.value(run).await, desk.value(LEDGER).await)
    };
    let before = state().await;
    assert_eq!(before.0, "Completed 1");
    desk.post("/rerun")
        .await
        .refused(409, "CONNECTION_NOT_TESTED");
    assert_eq!(state().await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn f4_second_pass_works_with_new_passwords() {
    let app = TestApp::start().await;
    let desk = first_pass(&app, None).await;
    for side in ["from", "to"] {
        assert_eq!(desk.renew(side).await.is(200)["status"], "Completed");
    }
    assert_eq!(has_secrets(&desk).await, [true; 2]);
    mail(&app, 11..=11);
    let (run, shown, counts) = again(&desk, "Completed").await;
    assert_eq!((&*run, counts), ("2", [11, 1, 10, 0]), "{shown}");
    assert_eq!(shown["matched"], json!(true));
    assert_eq!(app.graph.folder(DEST, &["Inbox"]).len(), 11);
    assert_eq!(desk.value(SECRETS).await, "0");
}
