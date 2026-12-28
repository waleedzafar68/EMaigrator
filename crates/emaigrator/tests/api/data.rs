//! "Delete my data": no record about a message or a folder stays in any column of any table.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use emaigrator_testkit::{Fault, columns_holding, message};
use reqwest::Method;
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    common::DATE,
    control::{Desk, ready},
    draft::{batch, pair},
    support::TestApp,
};

/// Folder names, a folder filter, a new name for a folder, a subject and a message id. All in lower case, so that no
/// column that lowers its text hides one.
const RECORDS: [&str; 7] = [
    "zqfolder",
    "zqother",
    "zqrefused",
    "zqfilter",
    "zqrenamed",
    "zqsubject",
    "zqmsgid",
];
/// What no column holds at any time.
const NEVER: [&str; 2] = ["zqbody", "zqpassword"];

fn old(user: &str) -> String {
    format!("{user}@old.example.com")
}

fn new(user: &str) -> String {
    format!("{user}@new.example.com")
}

async fn put(desk: &Desk<'_>, path: &str, body: &Value) -> Value {
    desk.ask(Method::PUT, path, body).await.is(200)
}

/// A batch that has ended, all passwords kept until tomorrow. Each mailbox has a password and a folder of its own, and the
/// new mailbox of the third refused its folder.
async fn copied(app: &TestApp) -> Desk<'_> {
    let users = [
        ("a", "zqpassword", "zqfolder: plans"),
        ("b", "zqpassword2", "zqother"),
        ("c", "zqpassword3", "zqrefused"),
    ];
    for (user, password, folder) in users {
        app.imap.add_user(&old(user), password);
        app.graph.add_mailbox(&new(user));
        app.imap.add_folder(&old(user), folder, "");
        let id = format!("<zqmsgid-{user}@example.com>");
        let mime = message(Some(&id), "zqsubject", "zqbody", &[]);
        app.imap.append(&old(user), folder, "", DATE, &mime);
    }
    let client = app.admin().await;
    let id = app.draft(&client).await;
    let desk = Desk { app, client, id };
    let mut source = app.imap_side(&old("a"));
    source["secret"] = json!("zqpassword");
    put(&desk, "/connection/from", &source).await;
    put(&desk, "/connection/to", &TestApp::graph_side(&new("a"))).await;
    let pairs = users.map(|(user, password, _)| {
        let mut pair = pair(&old(user), &new(user));
        pair["sourceSecret"] = json!(password);
        pair
    });
    let mut scope = batch(&pairs);
    scope["sourceConnection"] = json!({ "auth": source["auth"], "settings": source["settings"] });
    scope["storeSubjects"] = json!(true);
    scope["includeFolders"] = json!([["zqfolder: plans"], ["zqother"], ["zqrefused"]]);
    scope["excludeFolders"] = json!([["zqfilter"]]);
    let tomorrow = OffsetDateTime::now_utc() + Duration::days(1);
    scope["keepSecretsUntil"] = json!(tomorrow.format(&Rfc3339).unwrap());
    put(&desk, "/scope", &scope).await;
    for side in ["from", "to"] {
        let test = desk.post(&format!("/connection/{side}/test")).await;
        assert_eq!(test.is(200)["ok"], true);
    }
    let plan = desk.scan().await;
    let issues = plan["issues"].as_array().unwrap();
    let colon = issues
        .iter()
        .find(|issue| issue["issueType"] == "IllegalFolderName");
    let answer = json!({ "issueId": colon.unwrap()["id"], "action": "RenameFolder", "newName": "zqrenamed" });
    let refusal = format!("POST /{}/mailFolders", new("c"));
    app.graph.fault(&refusal, usize::MAX, Fault::Status(400));
    desk.approve(&json!([answer])).await.is(200);
    desk.until("Partial").await;
    desk
}

#[tokio::test(flavor = "multi_thread")]
async fn g85_no_table_holds_a_message_record_after_deletion() {
    let app = TestApp::start().await;
    let desk = copied(&app).await;
    let credentials = "select count(*) from credentials where job_id = $job";
    assert_ne!(desk.value(credentials).await, "0");
    // A second finished job of the same person, with records of its own, in words that are not looked for.
    let other = desk.another().await;
    other
        .sql(
            "update jobs set status = 'Completed', run_no = 1, include_folders = '[[\"kept\"]]',
                 exclude_folders = '[[\"kept\"]]' where id = $job;
             update mailboxes set status = 'Partial', current_folder = '[\"kept\"]' where job_id = $job;
             insert into folder_fixes (mailbox_id, source_path, action, new_name)
                 select id, '[\"kept\"]', 'RenameFolder', 'kept' from mailboxes where job_id = $job;
             insert into folders (mailbox_id, source_path, native, dest_path)
                 select id, '[\"kept\"]', 'kept', '[\"kept\"]' from mailboxes where job_id = $job",
        )
        .await;
    assert_ne!(other.value(credentials).await, "0");
    let others = async || {
        let folders = "select jsonb_agg(to_jsonb(t)) from folders t
             where mailbox_id in (select id from mailboxes where job_id = $job)";
        other.rows().await + &other.value(folders).await
    };
    let before = others().await;
    let refused = columns_holding(&app.pool, "zqrefused").await.0;
    assert!(
        refused.contains(&"mailboxes.current_folder".to_owned()),
        "{refused:?}"
    );
    let mut columns = 0;
    // The scan is not blind.
    for marker in RECORDS {
        let (found, read) = columns_holding(&app.pool, marker).await;
        assert!(!found.is_empty(), "{marker} is in no column");
        columns = read;
    }
    for marker in NEVER {
        assert_eq!(
            columns_holding(&app.pool, marker).await.0,
            [""; 0],
            "{marker}"
        );
    }

    assert_eq!(
        desk.ask(Method::DELETE, "/data", &json!(null))
            .await
            .is(204),
        ""
    );

    for marker in RECORDS.iter().chain(&NEVER) {
        let found = columns_holding(&app.pool, marker).await;
        assert_eq!(found, (vec![], columns), "{marker}");
    }
    assert_eq!(desk.value(credentials).await, "0");
    assert_eq!(others().await, before);
}

/// What the other routes answer after a deletion: `only_a_run_that_has_ended_has_a_report` in `report.rs` (the report),
/// `a_run_has_its_duration_and_the_day_when_its_log_goes` in `results.rs` (results and log) and
/// `a_job_with_deleted_data_never_runs_again` in `control.rs`. Another tenant: the sweep in `draft.rs`.
#[tokio::test(flavor = "multi_thread")]
async fn g57_deleted_records_are_gone_from_the_api() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    desk.sql(
        "insert into folders (mailbox_id, source_path, native, dest_path)
             select id, '[\"Inbox\"]', 'Inbox', '[\"Inbox\"]' from mailboxes where job_id = $job;
         insert into ledger (mailbox_id, folder_id, identity_key, source_ref, status, run_no)
             select mailbox_id, id, 'k', 'r', 'Migrated', 1 from folders;
         update jobs set status = 'Running', run_no = 1, exclude_folders = '[[\"Junk\"]]' where id = $job",
    )
    .await;
    let delete = async || desk.ask(Method::DELETE, "/data", &json!(null)).await;
    let rows = "select count(*) from ledger";

    let refused = delete().await.refused(409, "INVALID_STATE");
    assert_eq!(refused["status"], "Running");
    assert_eq!(desk.value(rows).await, "1");

    desk.sql("update jobs set status = 'Completed' where id = $job")
        .await;
    assert_eq!(delete().await.is(204), "");
    assert_eq!(desk.value(rows).await, "0");
    let shown = desk.get("").await.is(200);
    assert!(shown["dataDeletedAt"].is_string(), "{shown}");
    assert_eq!(shown["excludeFolders"], json!([]));
    delete().await.refused(409, "DATA_DELETED");
}
