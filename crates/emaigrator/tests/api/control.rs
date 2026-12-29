//! The scan, the approval, and what starts and stops a run.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::time::{Duration, Instant};

use emaigrator_testkit::{Fault, message};
use futures_util::future::join_all;
use reqwest::{Client, Method};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, ConnectOptions};
use tokio::time::{advance, pause, resume, sleep, timeout};
use uuid::Uuid;

use crate::{
    people::Server,
    support::{DEST, SECRET, SOURCE, TestApp},
};

const STATUSES: [&str; 9] = [
    "Draft",
    "PreFlight",
    "AwaitingApproval",
    "Running",
    "Paused",
    "Completed",
    "Partial",
    "Failed",
    "Cancelled",
];

pub struct Answer {
    pub status: u16,
    pub body: Value,
}

impl Answer {
    #[track_caller]
    pub fn is(self, status: u16) -> Value {
        assert_eq!(self.status, status, "{}", self.body);
        self.body
    }

    #[track_caller]
    pub fn refused(self, status: u16, code: &str) -> Value {
        let body = self.is(status);
        assert_eq!(body["code"], code, "{body}");
        body
    }

    /// 409 `INVALID_STATE` that names this status.
    #[track_caller]
    fn invalid(self, status: &str) {
        assert_eq!(self.refused(409, "INVALID_STATE")["status"], status);
    }

    /// The issues that the refusal names.
    #[track_caller]
    pub fn names(self, status: u16, code: &str, issues: &[&str]) -> Value {
        let body = self.refused(status, code);
        let named: Vec<_> = body["fields"].as_object().unwrap().keys().collect();
        assert_eq!(named, issues, "{body}");
        body
    }
}

/// One person, and the job that the calls are about.
#[derive(Clone)]
pub struct Desk<'a> {
    pub app: &'a TestApp,
    pub client: Client,
    pub id: Uuid,
}

impl Desk<'_> {
    pub async fn ask(&self, method: Method, path: &str, body: &Value) -> Answer {
        let url = format!("{}/api/v1/migrations/{}{path}", self.app.url, self.id);
        let mut request = self.client.request(method, url);
        if !body.is_null() {
            request = request.json(body);
        }
        let answer = request.send().await.unwrap();
        let status = answer.status().as_u16();
        let text = answer.text().await.unwrap();
        let body = serde_json::from_str(&text).unwrap_or(json!(text));
        Answer { status, body }
    }

    pub async fn post(&self, path: &str) -> Answer {
        self.ask(Method::POST, path, &json!(null)).await
    }

    pub async fn get(&self, path: &str) -> Answer {
        self.ask(Method::GET, path, &json!(null)).await
    }

    /// The job as the list shows it.
    async fn listed(&self) -> Value {
        let url = format!("{}/api/v1/migrations", self.app.url);
        let list = self.client.get(url).send().await.unwrap();
        let list: Value = list.json().await.unwrap();
        let mut all = list["items"].as_array().unwrap().iter();
        all.find(|shown| shown["id"] == json!(self.id))
            .unwrap()
            .clone()
    }

    async fn approve_scan(&self, number: i32, answers: &Value) -> Answer {
        let body = json!({ "scanNo": number, "resolutions": answers });
        self.ask(Method::POST, "/approve", &body).await
    }

    /// For the plan of the first scan, or of `planned`.
    pub async fn approve(&self, answers: &Value) -> Answer {
        self.approve_scan(1, answers).await
    }

    /// The connection of `job_ready_to_scan` with its secret, saved once more.
    pub async fn renew(&self, side: &str) -> Answer {
        let body = match side {
            "from" => self.app.imap_side(SOURCE),
            _ => TestApp::graph_side(DEST),
        };
        let path = format!("/connection/{side}");
        self.ask(Method::PUT, &path, &body).await
    }

    pub async fn sql(&self, statement: &str) {
        let statement = statement.replace("$job", &format!("'{}'", self.id));
        let done = sqlx::raw_sql(AssertSqlSafe(statement));
        done.execute(&self.app.pool).await.unwrap();
    }

    /// The first column of the first row, as text.
    pub async fn value(&self, query: &str) -> String {
        let query = query.replace("$job", &format!("'{}'", self.id));
        let query = AssertSqlSafe(format!("select coalesce(v::text, '') from ({query}) t(v)"));
        let read = sqlx::query_scalar(query).fetch_one(&self.app.pool);
        read.await.unwrap()
    }

    /// Every row of the job in the six tables that an action writes.
    pub async fn rows(&self) -> String {
        self.value(
            "select concat((select jsonb_agg(to_jsonb(t)) from jobs t where id = $job),
                 (select jsonb_agg(to_jsonb(t) order by t.id) from mailboxes t where job_id = $job),
                 (select jsonb_agg(to_jsonb(t) order by t.side) from connections t where job_id = $job),
                 (select jsonb_agg(to_jsonb(t) order by t.id) from credentials t where job_id = $job),
                 (select jsonb_agg(to_jsonb(t) order by to_jsonb(t)) from folder_fixes t
                     where mailbox_id in (select id from mailboxes where job_id = $job)),
                 (select jsonb_agg(to_jsonb(t) order by t.id) from work t where job_id = $job))",
        )
        .await
    }

    /// A second job like the one of `ready`. Its tests are only written down, because the pacer lets few of them
    /// through in a second.
    pub async fn another(&self) -> Self {
        let id = self.app.draft(&self.client).await;
        let desk = Desk { id, ..self.clone() };
        for side in ["from", "to"] {
            desk.renew(side).await.is(200);
        }
        let scope = json!({ "isBatch": false, "pairs": [] });
        desk.ask(Method::PUT, "/scope", &scope).await.is(200);
        desk.sql("update connections set test_ok = true, tested_at = now() where job_id = $job")
            .await;
        desk
    }

    /// The items of kind `mailbox`.
    async fn runs(&self) -> String {
        self.value("select count(*) from work where job_id = $job and kind = 'mailbox'")
            .await
    }

    /// The job, as soon as it has this status.
    pub async fn until(&self, status: &str) -> Value {
        let since = Instant::now();
        loop {
            let shown = self.get("").await.is(200);
            if shown["status"] == status {
                return shown;
            }
            let waited = since.elapsed();
            assert!(waited < Duration::from_secs(30), "not {status}: {shown}");
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// The plan of a scan that ends well.
    pub async fn scan(&self) -> Value {
        assert_eq!(self.post("/preflight").await.is(202), "");
        self.until("AwaitingApproval").await;
        self.get("/preflight").await.is(200)
    }

    /// The scan is over, and this is its plan. `questions`: the names of folders with a colon.
    async fn planned(&self, questions: &[String]) {
        let mailbox = self
            .value("select id from mailboxes where job_id = $job")
            .await;
        let issues = (1..).zip(questions).map(|(n, name)| {
            json!({
                "id": format!("i{n}"), "issueType": "IllegalFolderName", "severity": "Warning", "mailboxId": mailbox,
                "path": [name], "count": null, "recommendedAction": "SanitizeFolderName",
                "options": ["SanitizeFolderName", "RenameFolder"], "description": "",
            })
        });
        let plan = json!({
            "issues": issues.collect::<Vec<_>>(), "folders": { mailbox: questions.iter().map(|name| [name]).collect::<Vec<_>>() },
            "estimate": { "mailboxCount": 1, "folderCount": 1, "messageCount": 0, "totalBytes": 0, "estimatedDurationSeconds": 0 },
        });
        let set = sqlx::query(
            "update jobs set status = 'AwaitingApproval', preflight_no = 1, plan = $2 where id = $1",
        );
        let set = set.bind(self.id).bind(plan).execute(&self.app.pool);
        set.await.unwrap();
    }

    /// A run whose only mailbox another worker holds.
    async fn held(&self) {
        self.sql(
            "update jobs set status = 'Running', desired_state = 'run', run_no = 1 where id = $job;
             update mailboxes set status = 'Running' where job_id = $job;
             insert into work (id, kind, lane, job_id, mailbox_id, run_no, max_attempts, state, lease_token, lease_owner, lease_until)
                 select gen_random_uuid(), 'mailbox', 'dest:' || id, job_id, id, 1, 300, 'leased', gen_random_uuid(), 'other',
                     now() + interval '1 hour' from mailboxes where job_id = $job",
        )
        .await;
    }

    /// Both calls while somebody holds the job. They get it one after the other, in this order.
    async fn in_order(
        &self,
        first: impl Future<Output = Answer>,
        second: impl Future<Output = Answer>,
    ) -> [Answer; 2] {
        let mut holder = self.app.pool.begin().await.unwrap();
        let hold = sqlx::query("select from jobs where id = $1 for update").bind(self.id);
        hold.execute(&mut *holder).await.unwrap();
        let second = async {
            self.app.waiting(1).await;
            second.await
        };
        let release = async {
            self.app.waiting(2).await;
            holder.commit().await.unwrap();
        };
        let (first, second, ()) = tokio::join!(first, second, release);
        [first, second]
    }
}

/// The admin with a job that is ready for the scan.
pub async fn ready(app: &TestApp) -> Desk<'_> {
    let client = app.admin().await;
    let id = app.job_ready_to_scan(&client).await;
    Desk { app, client, id }
}

/// A run of a few messages can be over before the answer is written.
#[track_caller]
fn started(answer: Answer) {
    let shown = answer.is(200);
    let status = shown["status"].as_str().unwrap();
    assert!(["Running", "Completed"].contains(&status), "{shown}");
}

/// Mail in the Inbox at the source, one for each number.
pub fn mail(app: &TestApp, numbers: std::ops::RangeInclusive<u32>) {
    for n in numbers {
        let id = format!("<{n}@source.com>");
        let mime = message(Some(&id), "subject", "body", &[]);
        app.imap
            .append(SOURCE, "INBOX", "", "05-Jan-2026 10:00:00 +0000", &mime);
    }
}

fn answer(id: &str, action: &str) -> Value {
    json!({ "issueId": id, "action": action })
}

fn rename(id: &str, name: &str) -> Value {
    json!({ "issueId": id, "action": "RenameFolder", "newName": name })
}

const EDIT: &[&str] = &["Draft", "AwaitingApproval"];
const SECRETS: &[&str] = &[
    "Draft",
    "AwaitingApproval",
    "Completed",
    "Partial",
    "Failed",
    "Cancelled",
];
const FINISHED: &[&str] = &["Completed", "Partial", "Failed", "Cancelled"];

#[tokio::test(flavor = "multi_thread")]
async fn g62_every_action_in_a_wrong_status_is_409_and_changes_nothing() {
    let app = TestApp::start().await;
    let (none, single) = (json!(null), json!({ "isBatch": false, "pairs": [] }));
    let both = json!({ "from": "imap", "to": "graph" });
    let (from, to) = (app.imap_side(SOURCE), TestApp::graph_side(DEST));
    let table = [
        (Method::PATCH, "/endpoints", &both, EDIT),
        (Method::PATCH, "/mode", &json!({ "mode": "migrate" }), EDIT),
        (Method::PUT, "/scope", &single, EDIT),
        (Method::PUT, "/connection/from", &from, SECRETS),
        (Method::PUT, "/connection/to", &to, SECRETS),
        (
            Method::POST,
            "/preflight",
            &none,
            &["Draft", "AwaitingApproval", "PreFlight"],
        ),
        (
            Method::POST,
            "/approve",
            &json!({ "scanNo": 1, "resolutions": [] }),
            &["AwaitingApproval"],
        ),
        (Method::POST, "/pause", &none, &["Running"]),
        (Method::POST, "/resume", &none, &["Paused"]),
        (
            Method::POST,
            "/cancel",
            &none,
            &["PreFlight", "AwaitingApproval", "Running", "Paused"],
        ),
        (Method::POST, "/rerun", &none, FINISHED),
        (
            Method::POST,
            "/reconcile",
            &none,
            &["Draft", "Completed", "Partial", "Failed", "Cancelled"],
        ),
        (Method::DELETE, "/data", &none, FINISHED),
        (
            Method::DELETE,
            "",
            &none,
            &[
                "Draft",
                "PreFlight",
                "AwaitingApproval",
                "Running",
                "Paused",
            ],
        ),
    ];
    let desk = ready(&app).await;
    let set = async |desk: &Desk<'_>, status: &str| {
        desk.planned(&[]).await;
        let set = format!("update jobs set status = '{status}', run_no = 1 where id = $job");
        desk.sql(&set).await;
    };
    let mut refused = 0;
    for status in STATUSES {
        set(&desk, status).await;
        let before = desk.rows().await;
        for (method, path, body, allowed) in &table {
            if !allowed.contains(&status) {
                desk.ask(method.clone(), path, body).await.invalid(status);
                assert_eq!(desk.rows().await, before, "{method} {path} in {status}");
                refused += 1;
            }
        }
    }
    assert_eq!(refused, 80);
    let mut taken = 0;
    for (method, path, body, allowed) in table {
        for status in allowed {
            let desk = desk.another().await;
            set(&desk, status).await;
            let done = desk.ask(method.clone(), path, body).await;
            let good = (200..300).contains(&done.status);
            assert!(good, "{method} {path} in {status}: {}", done.body);
            taken += 1;
        }
    }
    assert_eq!(taken, 46);
}

/// Only another cancel is taken until the mailbox stops.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_that_waits_for_a_mailbox_wins() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    for status in ["Running", "Paused"] {
        let desk = desk.another().await;
        desk.held().await;
        if status == "Paused" {
            assert_eq!(desk.post("/pause").await.is(200)["status"], "Paused");
        }
        assert_eq!(desk.get("").await.is(200)["cancelling"], false);
        let cancelling = |shown: &Value| {
            assert_eq!(
                (&shown["status"], &shown["cancelling"]),
                (&json!(status), &json!(true))
            );
        };
        cancelling(&desk.post("/cancel").await.is(200));
        cancelling(&desk.get("").await.is(200));
        cancelling(&desk.listed().await);
        let before = desk.rows().await;
        for path in ["/pause", "/resume", "/rerun"] {
            desk.post(path).await.invalid(status);
        }
        assert_eq!(desk.rows().await, before);
        assert_eq!(desk.post("/cancel").await.is(200)["status"], status);
        // The other worker is gone. This one closes the mailbox.
        desk.sql("update work set lease_until = now() where job_id = $job")
            .await;
        assert_eq!(desk.until("Cancelled").await["cancelling"], false);
        assert_eq!(desk.listed().await["cancelling"], false);
        desk.post("/cancel").await.invalid("Cancelled");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_with_deleted_data_never_runs_again() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    desk.sql(
        "update jobs set status = 'Completed', run_no = 1, data_deleted_at = now() where id = $job",
    )
    .await;
    let before = desk.rows().await;
    for path in ["/rerun", "/reconcile"] {
        desk.post(path).await.refused(409, "DATA_DELETED");
    }
    desk.renew("from").await.refused(409, "DATA_DELETED");
    assert_eq!(desk.rows().await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_cancelled_before_its_first_run_cannot_run() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    desk.scan().await;
    assert_eq!(desk.post("/cancel").await.is(200)["status"], "Cancelled");
    let all = desk.get("/mailboxes").await.is(200);
    let all = all.as_array().unwrap();
    assert_eq!(all.len(), 1);
    assert!(all.iter().all(|mailbox| mailbox["status"] == "Cancelled"));
    for path in ["/rerun", "/reconcile"] {
        desk.post(path).await.invalid("Cancelled");
    }
    assert_eq!(desk.runs().await, "0");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_needs_two_tests_and_a_mailbox() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    let not_ready = async |code: &str| {
        for path in ["/preflight", "/reconcile"] {
            let refused = desk.post(path).await.refused(409, code);
            assert!(refused.get("status").is_none(), "{refused}");
        }
        assert_eq!(desk.get("").await.is(200)["status"], "Draft");
        assert_eq!(desk.value("select count(*) from work").await, "0");
    };
    for side in ["from", "to"] {
        desk.renew(side).await.is(200);
        not_ready("CONNECTION_NOT_TESTED").await;
        let tested = desk.post(&format!("/connection/{side}/test")).await;
        assert_eq!(tested.is(200)["ok"], true);
    }
    desk.sql("delete from mailboxes where job_id = $job").await;
    not_ready("NO_MAILBOXES").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn approve_needs_the_secrets_too() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    assert_eq!(desk.scan().await["issues"], json!([]));
    desk.sql("delete from credentials where job_id = $job")
        .await;
    let refused = desk.approve(&json!([])).await;
    let refused = refused.refused(409, "CONNECTION_NOT_TESTED");
    let text = "A connection must be tested again, or its password typed again. Passwords are deleted \
                when a run ends, and after 30 days in a job that waits. After a change of the \
                master key they open again only with the old key.";
    assert_eq!(refused["message"], text);
    let shown = desk.get("").await.is(200);
    assert_eq!(shown["status"], "AwaitingApproval");
    assert_eq!(desk.runs().await, "0");
    for side in ["from", "to"] {
        assert_eq!(shown["connections"][side]["hasSecret"], false);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_4_a_second_scan_hides_the_old_plan() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    desk.get("/preflight").await.refused(404, "NOT_FOUND");
    app.imap.add_folder(SOURCE, "Q1: Plans", "");
    mail(&app, 1..=2);
    let plan = desk.scan().await;
    assert_eq!(
        (&plan["scanning"], &plan["scanNo"]),
        (&json!(false), &json!(1))
    );
    assert_eq!(plan["issues"][0]["path"], json!(["Q1: Plans"]));
    assert_eq!(plan["estimate"]["messageCount"], 2);
    // Only for those who may see the job.
    let client = app.second_tenant().await;
    let stranger = Desk {
        client,
        ..desk.clone()
    };
    stranger.get("/preflight").await.refused(404, "NOT_FOUND");

    // Longer than the test.
    app.imap
        .fault("LIST", 1, Fault::Delay(Duration::from_secs(600)));
    let number = "select preflight_no from jobs where id = $job";
    assert_eq!(desk.value(number).await, "1");
    for _ in 0..2 {
        assert_eq!(desk.post("/preflight").await.is(202), "");
        let plan = desk.get("/preflight").await.is(200);
        assert_eq!(
            (&plan["scanning"], &plan["issues"]),
            (&json!(true), &json!([]))
        );
        assert_eq!(plan["estimate"]["messageCount"], 0);
        assert_eq!(plan["scanNo"], 2);
        assert_eq!(desk.value(number).await, "2");
    }

    // The plan is gone for good, and the scan leaves none behind.
    assert_eq!(desk.post("/cancel").await.is(200)["status"], "Cancelled");
    let since = Instant::now();
    while desk
        .value("select count(*) from work where state <> 'done'")
        .await
        != "0"
    {
        assert!(since.elapsed() < Duration::from_secs(30), "it scans on");
        sleep(Duration::from_millis(20)).await;
    }
    desk.get("/preflight").await.refused(404, "NOT_FOUND");
    desk.post("/preflight").await.invalid("Cancelled");
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_4_an_approval_of_an_older_plan_is_refused() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    let question = |plan: &Value| {
        assert_eq!(plan["issues"].as_array().unwrap().len(), 1, "{plan}");
        json!([
            plan["scanNo"],
            plan["issues"][0]["id"],
            plan["issues"][0]["path"]
        ])
    };
    let refused = async |desk: &Desk<'_>, number, answers: &Value| {
        let before = desk.rows().await;
        let refused = desk.approve_scan(number, answers).await;
        let refused = refused.refused(409, "PLAN_CHANGED");
        let text = "The folders were scanned again after you opened this page. Look at the new result, then start.";
        assert_eq!(refused["message"], text);
        assert_eq!(desk.rows().await, before);
    };
    app.imap.add_folder(SOURCE, "Q1: Plans", "");
    assert_eq!(
        question(&desk.scan().await),
        json!([1, "i1", ["Q1: Plans"]])
    );
    // A new account with the same name: the first folder is gone.
    app.imap.add_user(SOURCE, SECRET);
    app.imap.add_folder(SOURCE, "Private: 1", "");
    assert_eq!(
        question(&desk.scan().await),
        json!([2, "i1", ["Private: 1"]])
    );
    let answers = json!([rename("i1", "Plans of Q1")]);
    for number in [0, 1, 3] {
        refused(&desk, number, &answers).await;
    }
    let nameless = json!({ "resolutions": answers });
    let nameless = desk.ask(Method::POST, "/approve", &nameless).await;
    nameless.refused(400, "INVALID_JSON");
    assert_eq!(desk.get("").await.is(200)["status"], "AwaitingApproval");
    started(desk.approve_scan(2, &answers).await);

    // Without a question too: a colleague may have changed the scope.
    let none = json!([]);
    app.imap.add_user(SOURCE, SECRET);
    app.imap.add_folder(SOURCE, "Old", "");
    let desk = desk.another().await;
    desk.scan().await;
    let scope = json!({ "isBatch": false, "pairs": [], "excludeFolders": [["Old"]] });
    desk.ask(Method::PUT, "/scope", &scope).await.is(200);
    assert_eq!(desk.scan().await["issues"], none);
    refused(&desk, 1, &none).await;
    started(desk.approve_scan(2, &none).await);
}

/// The approval sees what is committed while it waits, and so do the texts of its refusal.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_during_an_approval_is_seen() {
    let app = TestApp::start().await;
    let first = ready(&app).await;
    let again = "update jobs set preflight_no = 2 where id = $1";

    let desk = first.another().await;
    desk.planned(&[]).await;
    let mut other = app.pool.begin().await.unwrap();
    let scanned = sqlx::query(again).bind(desk.id);
    scanned.execute(&mut *other).await.unwrap();
    let release = async {
        app.waiting(1).await;
        other.commit().await.unwrap();
    };
    let none = json!([]);
    let (approval, ()) = tokio::join!(desk.approve(&none), release);
    approval.refused(409, "PLAN_CHANGED");
    assert_eq!(desk.runs().await, "0");

    // The store refuses the answers of plan 1. Something else is there before the route reads the job for the texts.
    let edit = "update jobs set status = 'Draft', plan = null where id = $1";
    for between in [again, edit] {
        let desk = first.another().await;
        desk.planned(&["Q1: Plans".to_owned()]).await;
        let mut holder = app.pool.begin().await.unwrap();
        let hold = sqlx::query("lock table credentials in access exclusive mode");
        hold.execute(&mut *holder).await.unwrap();
        // Not from the pool: its two connections are the holder and the one that counts.
        let mut other = app.pool.connect_options().connect().await.unwrap();
        let change = async {
            app.waiting(1).await;
            let change = between.replace("$1", &format!("'{}'", desk.id));
            let change =
                format!("begin; lock table jobs in access exclusive mode; {change}; commit");
            let done = sqlx::raw_sql(AssertSqlSafe(change));
            done.execute(&mut other).await.unwrap();
        };
        let release = async {
            app.waiting(2).await;
            holder.commit().await.unwrap();
        };
        let (approval, (), ()) = tokio::join!(desk.approve(&none), change, release);
        if between == again {
            approval.refused(409, "PLAN_CHANGED");
        } else {
            approval.invalid("Draft");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_19_two_folders_of_one_type_get_two_answers() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    for folder in ["Q1: Plans", "Q2: Plans"] {
        app.imap.add_folder(SOURCE, folder, "");
    }
    let plan = desk.scan().await;
    let issues = plan["issues"].as_array().unwrap();
    let asked: Vec<_> = issues
        .iter()
        .map(|issue| json!([issue["id"], issue["issueType"], issue["path"]]))
        .collect();
    let expected = [
        json!(["i1", "IllegalFolderName", ["Q1: Plans"]]),
        json!(["i2", "IllegalFolderName", ["Q2: Plans"]]),
    ];
    assert_eq!(asked, expected);
    let answers = json!([
        answer("i1", "SanitizeFolderName"),
        rename("i2", "Rechnungen 2024")
    ]);
    started(desk.approve(&answers).await);
    let fixes = "select jsonb_agg(jsonb_build_array(source_path, action, new_name) order by source_path) from folder_fixes";
    let expected = json!([
        [["Q1: Plans"], "SanitizeFolderName", null],
        [["Q2: Plans"], "RenameFolder", "Rechnungen 2024"]
    ]);
    let fixes: Value = serde_json::from_str(&desk.value(fixes).await).unwrap();
    assert_eq!(fixes, expected);
    desk.until("Completed").await;
    let folders = app.graph.folders(DEST);
    for name in ["Q1_ Plans", "Rechnungen 2024"] {
        assert!(folders.contains(&vec![name.to_owned()]), "{folders:?}");
    }
    assert!(!folders.contains(&vec!["Q2_ Plans".to_owned()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_20_an_action_must_be_one_of_the_offered_ones() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    for folder in ["Q1: Plans", "Q2: Plans", "Taken"] {
        app.imap.add_folder(SOURCE, folder, "");
    }
    desk.scan().await;
    let before = desk.rows().await;
    let good = answer("i2", "SanitizeFolderName");
    let unknown = answer("i1", "99");
    let refused = desk.approve(&json!([unknown, good])).await;
    refused.refused(400, "INVALID_JSON");
    let long = "n".repeat(20_000);
    for (first, issues) in [
        (answer("i1", "MergeFolder"), &["i1"][..]),
        // Wrong comes before missing.
        (answer("i9", "SanitizeFolderName"), &["i9"]),
        (answer("i1", "RenameFolder"), &["i1"]),
        (rename("i1", ""), &["i1"]),
        (rename("i1", "  "), &["i1"]),
        (rename("i1", "a:b"), &["i1"]),
        (rename("i1", "a/b"), &["i1"]),
        (rename("i1", "a\\b"), &["i1"]),
        (rename("i1", "a\0b"), &["i1"]),
        (rename("i1", &long), &["i1"]),
        // A folder that nobody was asked about has it, in any letter case.
        (rename("i1", "taken"), &["i1"]),
        // So has the folder of the other answer.
        (rename("i1", "Q2_ Plans"), &["i1"]),
        // Nobody could see these.
        (rename("i1", "\u{200b}"), &["i1"]),
        (rename("i1", "Plans\nof Q1"), &["i1"]),
        (rename("i1", "Plans\tof Q1"), &["i1"]),
        (rename("i1", "Plans\u{202e} of Q1"), &["i1"]),
        // A name for an action that takes none.
        (
            json!({ "issueId": "i1", "action": "SanitizeFolderName", "newName": "Plans" }),
            &["i1"],
        ),
        // The same issue twice, also with the same answer.
        (good.clone(), &["i2"]),
    ] {
        let refused = desk.approve(&json!([first, good])).await;
        refused.names(400, "VALIDATION_FAILED", issues);
        assert_eq!(desk.rows().await, before, "{first}");
    }
    let one = json!([answer("i1", "SanitizeFolderName")]);
    for (answers, issues) in [(one, &["i2"][..]), (json!([]), &["i1", "i2"])] {
        let refused = desk.approve(&answers).await;
        let refused = refused.names(409, "UNRESOLVED_ISSUES", issues);
        let text = json!(["Choose what to do with this folder."]);
        assert_eq!(refused["fields"]["i2"], text);
        assert_eq!(desk.rows().await, before);
    }
    assert_eq!(desk.get("").await.is(200)["status"], "AwaitingApproval");
}

#[tokio::test(flavor = "multi_thread")]
async fn ten_thousand_answers_fit_into_one_approval() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    let names: Vec<_> = (0..10_000).map(|n| format!("Folder: {n}")).collect();
    desk.planned(&names).await;
    let all = |name: &dyn Fn(usize) -> String| -> Value {
        let answers = (0..names.len()).map(|n| rename(&format!("i{}", n + 1), &name(n)));
        answers.collect()
    };
    // One name for all of them. The first folder keeps it.
    let clash = |_| "Folder".to_owned();
    let refused = desk.approve(&all(&clash)).await;
    let refused = refused.refused(400, "VALIDATION_FAILED");
    assert_eq!(refused["fields"].as_object().unwrap().len(), 9_999);
    let good = |n| format!("Folder {n}");
    desk.approve(&all(&good)).await.is(200);
    let fixes = "select count(*) from folder_fixes where action = 'RenameFolder'";
    assert_eq!(desk.value(fixes).await, "10000");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_scan_goes_back_to_draft_with_a_reason() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    desk.scan().await;
    // Somebody changed it after the test of the connection.
    app.imap.add_user(SOURCE, "another password");
    assert_eq!(desk.post("/preflight").await.is(202), "");
    let shown = desk.until("Draft").await;
    assert_eq!(shown["error"]["code"], "IMAP_AUTH_FAILED", "{shown}");
    desk.get("/preflight").await.refused(404, "NOT_FOUND");
    desk.approve(&json!([])).await.invalid("Draft");
}

/// The counts of the last run and its percentage.
fn progress(shown: &Value) -> [&Value; 4] {
    ["total", "migrated", "skipped", "percent"].map(|key| &shown["progress"][key])
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_runs_from_draft_to_completed_over_http() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    mail(&app, 1..=3);
    desk.scan().await;
    started(desk.approve(&json!([])).await);
    let ended = desk.until("Completed").await;
    assert_eq!(progress(&ended), [3.0, 3.0, 0.0, 100.0]);
    assert_eq!(app.graph.folder(DEST, &["Inbox"]).len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_job_runs_again_after_new_secrets() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    mail(&app, 1..=3);
    desk.scan().await;
    desk.approve(&json!([])).await.is(200);
    desk.until("Completed").await;
    let secrets = "select count(*) from credentials";
    assert_eq!(desk.value(secrets).await, "0");
    for path in ["/rerun", "/reconcile"] {
        desk.post(path).await.refused(409, "CONNECTION_NOT_TESTED");
    }
    desk.renew("from").await.is(200);
    desk.post("/rerun")
        .await
        .refused(409, "CONNECTION_NOT_TESTED");
    desk.renew("to").await.is(200);
    started(desk.post("/rerun").await);
    let ended = desk.until("Completed").await;
    assert_eq!(progress(&ended), [3.0, 0.0, 3.0, 100.0]);
    assert_eq!(app.graph.folder(DEST, &["Inbox"]).len(), 3);
    assert_eq!(desk.value("select run_no from jobs").await, "2");
}

/// Both orders of each pair. The one who comes second sees what the first one did.
#[tokio::test(flavor = "multi_thread")]
async fn two_people_who_press_different_buttons_get_one_result() {
    let app = TestApp::start().await;
    let first = ready(&app).await;
    let none = json!([]);

    let desk = first.another().await;
    desk.planned(&[]).await;
    let [cancel, approve] = desk
        .in_order(desk.post("/cancel"), desk.approve(&none))
        .await;
    assert_eq!(cancel.is(200)["status"], "Cancelled");
    approve.invalid("Cancelled");
    assert_eq!(desk.runs().await, "0");
    let desk = first.another().await;
    desk.planned(&[]).await;
    let [approve, cancel] = desk
        .in_order(desk.approve(&none), desk.post("/cancel"))
        .await;
    approve.is(200);
    cancel.is(200);
    desk.until("Cancelled").await;

    let desk = first.another().await;
    desk.held().await;
    let [cancel, pause] = desk
        .in_order(desk.post("/cancel"), desk.post("/pause"))
        .await;
    cancel.is(200);
    pause.invalid("Running");
    let desk = first.another().await;
    desk.held().await;
    let [pause, cancel] = desk
        .in_order(desk.post("/pause"), desk.post("/cancel"))
        .await;
    pause.is(200);
    assert_eq!(cancel.is(200)["status"], "Paused");
    desk.post("/resume").await.invalid("Paused");

    let mode = json!({ "mode": "reconcile" });
    let desk = first.another().await;
    let edit = desk.ask(Method::PATCH, "/mode", &mode);
    let [scan, edit] = desk.in_order(desk.post("/preflight"), edit).await;
    scan.is(202);
    edit.invalid("PreFlight");
    assert_eq!(desk.until("AwaitingApproval").await["mode"], "migrate");
    let desk = first.another().await;
    let edit = desk.ask(Method::PATCH, "/mode", &mode);
    let [edit, scan] = desk.in_order(edit, desk.post("/preflight")).await;
    edit.is(200);
    scan.is(202);
    assert_eq!(desk.until("AwaitingApproval").await["mode"], "reconcile");

    // A run never starts with half of its secrets, and never loses one.
    let finished = "update jobs set status = 'Completed', run_no = 1 where id = $job";
    let desk = first.another().await;
    desk.sql(finished).await;
    let [rerun, renew] = desk.in_order(desk.post("/rerun"), desk.renew("from")).await;
    rerun.is(200);
    renew.invalid("Running");
    desk.until("Completed").await;
    let desk = first.another().await;
    desk.sql(finished).await;
    desk.sql("delete from credentials where job_id = $job and side = 'from'")
        .await;
    let [rerun, renew] = desk.in_order(desk.post("/rerun"), desk.renew("from")).await;
    rerun.refused(409, "CONNECTION_NOT_TESTED");
    assert_eq!(renew.is(200)["status"], "Completed");
    desk.post("/rerun").await.is(200);
    desk.until("Completed").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_double_click_starts_one_run() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    let scans = "select count(*) from work where kind = 'preflight'";
    let twice = desk.in_order(desk.post("/preflight"), desk.post("/preflight"));
    for scan in twice.await {
        scan.is(202);
    }
    assert_eq!(desk.value(scans).await, "1");
    desk.until("AwaitingApproval").await;

    // Another worker has the destination, so the run does not end before the second click.
    let wall = desk.another().await;
    wall.held().await;
    wall.sql("update work set lane = 'dest:graph:' || encode(sha256('alice@dest.com'), 'hex') where job_id = $job")
        .await;
    let none = json!([]);
    let [one, two] = desk
        .in_order(desk.approve(&none), desk.approve(&none))
        .await;
    assert_eq!(one.is(200)["status"], "Running");
    two.invalid("Running");
    assert_eq!(desk.runs().await, "1");
    for (path, status) in [("/pause", "Paused"), ("/resume", "Running")] {
        let [one, two] = desk.in_order(desk.post(path), desk.post(path)).await;
        assert_eq!(one.is(200)["status"], status);
        two.invalid(status);
    }
    let [one, two] = desk
        .in_order(desk.post("/cancel"), desk.post("/cancel"))
        .await;
    assert_eq!(one.is(200)["status"], "Cancelled");
    two.invalid("Cancelled");

    for side in ["from", "to"] {
        desk.renew(side).await.is(200);
    }
    let [one, two] = desk
        .in_order(desk.post("/rerun"), desk.post("/rerun"))
        .await;
    assert_eq!(one.is(200)["status"], "Running");
    two.invalid("Running");
    assert_eq!(desk.runs().await, "2");
}

/// One thread, so that the clock can be moved.
#[tokio::test]
async fn an_action_that_waits_too_long_changes_nothing() {
    let app = TestApp::start_with(|settings| settings.database.max_connections = 12).await;
    let desk = ready(&app).await;
    let before = desk.rows().await;
    let mut holder = app.pool.begin().await.unwrap();
    let lock = "lock table jobs in access exclusive mode";
    sqlx::query(lock).execute(&mut *holder).await.unwrap();
    let none = json!(null);
    let approval = json!({ "scanNo": 1, "resolutions": [] });
    let asked = [
        (Method::POST, "/preflight", &none),
        (Method::GET, "/preflight", &none),
        (Method::GET, "/results", &none),
        (Method::GET, "/audit", &none),
        (Method::POST, "/approve", &approval),
        (Method::POST, "/pause", &none),
        (Method::POST, "/resume", &none),
        (Method::POST, "/cancel", &none),
        (Method::POST, "/rerun", &none),
        (Method::POST, "/reconcile", &none),
    ];
    let waiting = app.waiting(10);
    let answers = join_all(asked.map(|(method, path, body)| desk.ask(method, path, body)));
    let late = async {
        waiting.await;
        pause();
        advance(Duration::from_secs(60)).await;
        resume();
    };
    let answers = async { timeout(Duration::from_secs(90), answers).await };
    let (answers, ()) = tokio::join!(answers, late);
    for answer in answers.unwrap() {
        answer.refused(500, "INTERNAL");
    }
    holder.commit().await.unwrap();
    assert_eq!(desk.rows().await, before);
}

/// The real program, with its most talkative log.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_of_an_approval_is_in_the_log() {
    let mut app = TestApp::start().await;
    let client = app.admin().await;
    let id = app.job_ready_to_scan(&client).await;
    let server = Server::start(&app.pool, &[]).await;
    app.url.clone_from(&server.url);
    let client = app.second_tenant().await;
    let desk = Desk {
        app: &app,
        client,
        id,
    };
    // This program knows only the real Microsoft 365, so no run may start here.
    desk.sql(
        "update jobs set tenant_id = (select max(tenant_id::text)::uuid from users) where id = $job;
         create function fail() returns trigger language plpgsql as $$ begin raise exception '%', new; end $$;
         create trigger t before insert on folder_fixes for each row execute function fail()",
    )
    .await;
    desk.planned(&["Hidden: 1".to_owned()]).await;
    let refused = desk.approve(&json!([rename("i1", "hidden/2")])).await;
    refused.names(400, "VALIDATION_FAILED", &["i1"]);
    let failed = desk.approve(&json!([rename("i1", "hidden 3")])).await;
    failed.refused(500, "INTERNAL");
    assert_eq!(desk.runs().await, "0");
    let log = server.text().to_lowercase();
    assert_eq!(log.matches("a request failed").count(), 1, "{log}");
    for private in ["hidden", "alice", SECRET] {
        assert!(!log.contains(&private.to_lowercase()), "{private}: {log}");
    }
}
