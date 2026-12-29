//! A job of many mailboxes, where each source mailbox has its own password.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::time::{Duration, Instant};

use emaigrator_testkit::{FakeGraph, message};
use reqwest::Method;
use serde_json::{Value, json};

use crate::{
    common::TEST_KEY,
    control::{Answer, Desk},
    draft::{batch, form, pair},
    support::TestApp,
};

const USERS: [&str; 3] = ["a", "b", "c"];
/// The rows of the source side and of the other side.
const SECRETS: &str = "select count(*) from credentials where job_id = $job";
const HEAD: &str = "source_mailbox,destination_mailbox,source_password\n";
const CHANGED: &str = "The source connection has changed. Type the passwords again.";

fn old(user: &str) -> String {
    format!("{user}@old.example.com")
}

fn new(user: &str) -> String {
    format!("{user}@new.example.com")
}

/// The pair of this user, with this password if there is one.
fn of(user: &str, password: Option<&str>) -> Value {
    let mut pair = pair(&old(user), &new(user));
    if let Some(password) = password {
        pair["sourceSecret"] = json!(password);
    }
    pair
}

/// The body of `PUT /scope` with passwords that were typed for this source.
fn typed(source: &Value, pairs: &[Value]) -> Value {
    let mut scope = batch(pairs);
    scope["sourceConnection"] = json!({ "auth": source["auth"], "settings": source["settings"] });
    scope
}

/// No answer to anybody shows a password.
async fn ask(desk: &Desk<'_>, method: Method, path: &str, body: &Value) -> Answer {
    let answer = desk.ask(method, path, body).await;
    clean(answer)
}

fn clean(answer: Answer) -> Answer {
    let text = answer.body.to_string();
    for secret in ["pw-", "wrong", FakeGraph::SECRET] {
        assert!(!text.contains(secret), "a password is in the answer");
    }
    answer
}

async fn scope(desk: &Desk<'_>, body: &Value) -> Answer {
    ask(desk, Method::PUT, "/scope", body).await
}

async fn upload(desk: &Desk<'_>, parts: &[(&str, &str)]) -> Answer {
    let (kind, body) = form(parts);
    let url = format!("{}/api/v1/migrations/{}/scope", desk.app.url, desk.id);
    let request = desk.client.put(url).header("content-type", kind);
    let answer = request.body(body).send().await.unwrap();
    clean(Answer {
        status: answer.status().as_u16(),
        body: answer.json().await.unwrap(),
    })
}

/// Users `a`, `b` and `c` with 3, 2 and 1 messages, and a draft whose source is connected as `a`.
/// Returns the body of `PUT connection/from` too.
async fn connected(app: &TestApp) -> (Desk<'_>, Value) {
    for (user, count) in USERS.iter().zip([3, 2, 1]) {
        app.imap.add_user(&old(user), &format!("pw-{user}"));
        app.graph.add_mailbox(&new(user));
        for n in 1..=count {
            let mime = message(Some(&format!("<{user}{n}@old.example.com>")), "s", "b", &[]);
            let date = "05-Jan-2026 10:00:00 +0000";
            app.imap.append(&old(user), "INBOX", "", date, &mime);
        }
    }
    let client = app.admin().await;
    let id = app.draft(&client).await;
    let desk = Desk { app, client, id };
    let mut source = app.imap_side(&old("a"));
    source["secret"] = json!("pw-a");
    connect(&desk, "from", &source).await;
    (desk, source)
}

async fn connect(desk: &Desk<'_>, side: &str, body: &Value) {
    let path = format!("/connection/{side}");
    ask(desk, Method::PUT, &path, body).await.is(200);
}

/// Both connections are tested, as before a scan.
async fn tested(desk: &Desk<'_>) {
    connect(desk, "to", &TestApp::graph_side(&new("a"))).await;
    for side in ["from", "to"] {
        let test = format!("/connection/{side}/test");
        let test = ask(desk, Method::POST, &test, &json!(null)).await.is(200);
        assert_eq!(test["ok"], true, "{test}");
    }
}

/// The code of each mailbox, in the order of the pairs.
async fn errors(desk: &Desk<'_>) -> Vec<Value> {
    let all = ask(desk, Method::GET, "/mailboxes", &json!(null)).await;
    let all = all.is(200);
    let all = all.as_array().unwrap().iter();
    all.map(|mailbox| mailbox["error"]["code"].clone())
        .collect()
}

/// The Message-IDs in the new Inbox, sorted.
fn arrived(app: &TestApp, user: &str) -> Vec<String> {
    let folder = app.graph.folder(&new(user), &["Inbox"]).into_iter();
    let ids = folder.map(|mail| mail.internet_message_id.unwrap());
    let mut ids: Vec<_> = ids
        .map(|id| id.trim_matches(['<', '>']).to_owned())
        .collect();
    ids.sort();
    ids
}

#[tokio::test(flavor = "multi_thread")]
async fn g63_a_missing_password_is_refused_and_never_borrowed() {
    let app = TestApp::start().await;
    let (desk, _) = connected(&app).await;
    let text = "No password for 'b@old.example.com' at row 2.";
    let refused = scope(&desk, &batch(&[of("a", None), of("b", None)])).await;
    let refused = refused.names(400, "VALIDATION_FAILED", &["pairs"]);
    assert_eq!(refused["fields"]["pairs"], json!([text]));
    // An empty password is none.
    let refused = scope(&desk, &batch(&[of("a", Some("")), of("b", Some(""))])).await;
    let refused = refused.names(400, "VALIDATION_FAILED", &["pairs"]);
    assert_eq!(refused["fields"]["pairs"], json!([text]));

    // Line 1 of a file is its header.
    let (a, b) = (
        format!("{},{}", old("a"), new("a")),
        format!("{},{}", old("b"), new("b")),
    );
    let text = "No password for 'b@old.example.com' at row 3.";
    let no_column =
        "The file has no column source_password. Add it with the password of each old mailbox.";
    for (file, text) in [
        (
            format!("source_mailbox,destination_mailbox\n{a}\n{b}\n"),
            no_column,
        ),
        (format!("{HEAD}{a},\n{b},\n"), text),
        (format!("{HEAD}{a},pw-a\n{b}\n"), text),
    ] {
        let refused = upload(&desk, &[("file", &file)]).await;
        let refused = refused.names(400, "INVALID_CSV", &["pairs"]);
        assert_eq!(refused["fields"]["pairs"], json!([text]));
    }
    assert_eq!(app.imap.commands(), Vec::<String>::new());
    let shown = desk.get("").await.is(200);
    assert_eq!(shown["mailboxCount"], 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn g63_one_bad_password_is_named_by_the_scan() {
    let app = TestApp::start().await;
    let (desk, source) = connected(&app).await;
    let pairs = [of("a", None), of("b", Some("wrong")), of("c", Some("pw-c"))];
    scope(&desk, &typed(&source, &pairs)).await.is(200);
    tested(&desk).await;
    desk.post("/preflight").await.is(202);
    let shown = desk.until("Draft").await;
    assert_eq!(shown["error"]["code"], "IMAP_AUTH_FAILED");
    let bad = json!("IMAP_AUTH_FAILED");
    assert_eq!(errors(&desk).await, [Value::Null, bad, Value::Null]);
    let approval = json!({ "scanNo": 1, "resolutions": [] });
    let refused = ask(&desk, Method::POST, "/approve", &approval).await;
    assert_eq!(refused.refused(409, "INVALID_STATE")["status"], "Draft");

    // Only the bad one is typed again.
    let pairs = [of("a", None), of("b", Some("pw-b")), of("c", None)];
    scope(&desk, &typed(&source, &pairs)).await.is(200);
    assert_eq!(errors(&desk).await, [Value::Null, Value::Null, Value::Null]);
    desk.post("/preflight").await.is(202);
    desk.until("AwaitingApproval").await;
    let plan = ask(&desk, Method::GET, "/preflight", &json!(null)).await;
    assert_eq!(plan.is(200)["estimate"]["messageCount"], 6);
}

#[tokio::test(flavor = "multi_thread")]
async fn f1_saving_the_scope_again_keeps_the_passwords() {
    let app = TestApp::start().await;
    let (desk, source) = connected(&app).await;
    let first = [of("a", None), of("b", Some("pw-b"))];
    scope(&desk, &typed(&source, &first)).await.is(200);
    let own = "select id from credentials where mailbox_id =
        (select id from mailboxes where source_account = 'b@old.example.com')";
    let stored = desk.value(own).await;

    let mut again = batch(&[of("a", None), of("b", None)]);
    again["excludeFolders"] = json!([["Junk"]]);
    scope(&desk, &again).await.is(200);
    assert_eq!(desk.value(own).await, stored);
    // The same in a file without the third column.
    let file = format!(
        "source_mailbox,destination_mailbox\n{},{}\nB@old.example.com,{}\n",
        old("a"),
        new("a"),
        new("b")
    );
    upload(&desk, &[("file", &file)]).await.is(200);
    let own = own.replace("'b@", "'B@");
    assert_eq!(desk.value(&own).await, stored);

    tested(&desk).await;
    // The fake knows the user in small letters only.
    scope(&desk, &again).await.is(200);
    desk.scan().await;
    ask(
        &desk,
        Method::POST,
        "/approve",
        &json!({ "scanNo": 1, "resolutions": [] }),
    )
    .await
    .is(200);
    desk.until("Completed").await;
    assert_eq!(
        arrived(&app, "b"),
        ["b1@old.example.com", "b2@old.example.com"]
    );
}

/// A run of all three that is over, and its secrets with it.
async fn finished(app: &TestApp) -> (Desk<'_>, Value) {
    let (desk, source) = connected(app).await;
    let pairs = [of("a", None), of("b", Some("pw-b")), of("c", Some("pw-c"))];
    scope(&desk, &typed(&source, &pairs)).await.is(200);
    tested(&desk).await;
    desk.scan().await;
    desk.approve(&json!([])).await.is(200);
    desk.until("Completed").await;
    assert_eq!(desk.value(SECRETS).await, "0");
    (desk, source)
}

#[tokio::test(flavor = "multi_thread")]
async fn g63_new_passwords_reach_a_finished_batch() {
    let app = TestApp::start().await;
    let (desk, source) = finished(&app).await;
    connect(&desk, "from", &source).await;
    connect(&desk, "to", &TestApp::graph_side(&new("a"))).await;
    desk.post("/rerun")
        .await
        .refused(409, "CONNECTION_NOT_TESTED");

    // Refused, and nothing is stored: no password at all, and a mailbox of nobody.
    let none = [of("a", None), of("b", None), of("c", None)];
    let refused = scope(&desk, &typed(&source, &none)).await;
    assert_eq!(refused.refused(409, "INVALID_STATE")["status"], "Completed");
    let stranger = [of("d", Some("pw-d"))];
    let refused = scope(&desk, &typed(&source, &stranger)).await;
    let refused = refused.names(400, "VALIDATION_FAILED", &["pairs"]);
    let text = "'d@old.example.com' is not a mailbox of this migration at row 1.";
    assert_eq!(refused["fields"]["pairs"], json!([text]));
    assert_eq!(desk.value(SECRETS).await, "2");

    let two = [of("b", Some("pw-b")), of("c", Some("pw-c"))];
    let shown = scope(&desk, &typed(&source, &two)).await.is(200);
    assert_eq!(
        (&shown["status"], &shown["mailboxCount"]),
        (&json!("Completed"), &json!(3))
    );
    assert_eq!(desk.value(SECRETS).await, "4");
    desk.post("/rerun").await.is(200);
    let ended = desk.until("Completed").await;
    let run = "select run_no from jobs where id = $job";
    assert_eq!(desk.value(run).await, "2");
    let counts = ["migrated", "skipped"].map(|key| ended["progress"][key].clone());
    assert_eq!(counts, [json!(0), json!(6)]);
    assert_eq!(arrived(&app, "a").len(), 3);
}

/// Whether each mailbox has a password of its own, in the order of the pairs.
async fn own_passwords(desk: &Desk<'_>) -> Vec<bool> {
    let all = ask(desk, Method::GET, "/mailboxes", &json!(null)).await;
    let all = all.is(200);
    let all = all.as_array().unwrap().iter();
    all.map(|mailbox| mailbox["hasSecret"].as_bool().unwrap())
        .collect()
}

/// The base64 of 32 bytes `42`.
const OTHER_KEY: &str = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=";

#[tokio::test(flavor = "multi_thread")]
async fn a_draft_asks_again_for_a_password_that_no_key_opens_and_keeps_it() {
    let app = TestApp::start().await;
    let (desk, source) = connected(&app).await;
    let first = [of("a", None), of("b", Some("pw-b"))];
    scope(&desk, &typed(&source, &first)).await.is(200);
    assert_eq!(own_passwords(&desk).await, [false, true]);
    let all = "select string_agg(id::text || created_at || encode(sealed, 'hex'), ',' order by id) from credentials";
    let stored = desk.value(all).await;
    let (client, id) = (desk.client.clone(), desk.id);

    let app = app.with_key(OTHER_KEY).await;
    let app_desk = Desk {
        app: &app,
        client: client.clone(),
        id,
    };
    assert_eq!(own_passwords(&app_desk).await, [false, false]);
    let kept = batch(&[of("a", None), of("b", None)]);
    let refused = scope(&app_desk, &kept).await;
    let refused = refused.names(400, "VALIDATION_FAILED", &["pairs"]);
    let text = "No password for 'b@old.example.com' at row 2.";
    assert_eq!(refused["fields"]["pairs"], json!([text]));
    assert_eq!(app_desk.value(all).await, stored);

    let app = &app.with_key(TEST_KEY).await;
    let desk = Desk { app, client, id };
    assert_eq!(own_passwords(&desk).await, [false, true]);
    scope(&desk, &kept).await.is(200);
    assert_eq!(desk.value(all).await, stored);
}

/// The page leads to the passwords with this code. The list of mailboxes itself is right.
#[tokio::test(flavor = "multi_thread")]
async fn a_scan_asks_for_the_password_of_a_mailbox_that_has_lost_it() {
    let app = TestApp::start().await;
    let (desk, source) = connected(&app).await;
    let pairs = [of("a", None), of("b", Some("pw-b"))];
    scope(&desk, &typed(&source, &pairs)).await.is(200);
    tested(&desk).await;
    desk.sql("delete from credentials where mailbox_id is not null")
        .await;
    for path in ["/preflight", "/reconcile"] {
        let answer = desk.post(path).await;
        answer.refused(409, "CONNECTION_NOT_TESTED");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_batch_runs_again_with_another_key() {
    let app = TestApp::start().await;
    let (desk, source) = finished(&app).await;
    let again = async |desk: &Desk<'_>| {
        connect(desk, "from", &source).await;
        connect(desk, "to", &TestApp::graph_side(&new("a"))).await;
        let two = [of("b", Some("pw-b")), of("c", Some("pw-c"))];
        scope(desk, &typed(&source, &two)).await.is(200);
    };
    again(&desk).await;
    assert_eq!(own_passwords(&desk).await, [false, true, true]);
    let (client, id) = (desk.client.clone(), desk.id);

    let app = &app.with_key(OTHER_KEY).await;
    let desk = Desk { app, client, id };
    assert_eq!(own_passwords(&desk).await, [false; 3]);
    let refused = async || {
        let answer = desk.post("/rerun").await;
        answer.refused(409, "CONNECTION_NOT_TESTED");
    };
    refused().await;
    assert_eq!(desk.value(SECRETS).await, "4");
    connect(&desk, "from", &source).await;
    connect(&desk, "to", &TestApp::graph_side(&new("a"))).await;
    refused().await;
    let one = typed(&source, &[of("b", Some("pw-b"))]);
    scope(&desk, &one).await.is(200);
    assert_eq!(own_passwords(&desk).await, [false, true, false]);
    refused().await;
    again(&desk).await;
    assert_eq!(own_passwords(&desk).await, [false, true, true]);
    desk.post("/rerun").await.is(200);
    desk.until("Completed").await;
    assert_eq!(desk.value("select run_no from jobs").await, "2");
}

/// What a refused request changes: nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_batch_takes_only_passwords_of_its_own_mailboxes() {
    let app = TestApp::start().await;
    let (desk, source) = finished(&app).await;
    let good = [of("b", Some("pw-b")), of("c", Some("pw-c"))];
    let crossed = |source: &str, dest: &str| {
        let mut pair = pair(&old(source), &new(dest));
        pair["sourceSecret"] = json!("pw-b");
        pair
    };
    // One wrong pair among good ones refuses all of them.
    for (pairs, text) in [
        (
            vec![good[0].clone(), good[1].clone(), of("d", None)],
            "'d@old.example.com' is not a mailbox of this migration at row 3.",
        ),
        (
            vec![good[1].clone(), crossed("b", "c")],
            "'b@old.example.com' has another destination in this migration at row 2.",
        ),
        (
            vec![good[0].clone(), good[0].clone()],
            "Row 2: the source mailbox b@old.example.com is there twice.",
        ),
    ] {
        let refused = scope(&desk, &typed(&source, &pairs)).await;
        let refused = refused.names(400, "VALIDATION_FAILED", &["pairs"]);
        assert_eq!(refused["fields"]["pairs"], json!([text]));
    }
    // At most 100 are named.
    let many: Vec<_> = (0..150).map(|n| of(&format!("x{n}"), Some("pw"))).collect();
    let refused = scope(&desk, &typed(&source, &many)).await;
    let refused = refused.names(400, "VALIDATION_FAILED", &["pairs"]);
    assert_eq!(refused["fields"]["pairs"].as_array().unwrap().len(), 100);
    // Typed for another server, another account, or for nobody knows what.
    let mut elsewhere = typed(&source, &good);
    elsewhere["sourceConnection"]["settings"]["host"] = json!("imap.other.example.com");
    let mut other = typed(&source, &good);
    other["sourceConnection"]["settings"]["accountEmail"] = json!(old("b"));
    for body in [elsewhere, other, batch(&good)] {
        let refused = scope(&desk, &body).await;
        let refused = refused.names(400, "VALIDATION_FAILED", &["pairs"]);
        assert_eq!(refused["fields"]["pairs"], json!([CHANGED]));
    }
    // The same in a file. Its rows count from the header.
    let part = typed(&source, &[]).to_string();
    let stranger = format!("{HEAD}{},{},pw-d\n", old("d"), new("d"));
    let refused = upload(&desk, &[("scope", &part), ("file", &stranger)]).await;
    let refused = refused.names(400, "INVALID_CSV", &["pairs"]);
    let text = "'d@old.example.com' is not a mailbox of this migration at row 2.";
    assert_eq!(refused["fields"]["pairs"], json!([text]));
    let empty = format!("{HEAD}{},{},\n", old("b"), new("b"));
    let refused = upload(&desk, &[("scope", &part), ("file", &empty)]).await;
    refused.refused(409, "INVALID_STATE");
    assert_eq!(desk.value(SECRETS).await, "0");

    // In any letter case. The rest of the body means nothing: a finished job keeps its scope.
    let file = format!("{HEAD}B@OLD.example.com,B@New.example.com,pw-b\n");
    let mut part = typed(&source, &[]);
    part["excludeFolders"] = json!([["Junk"]]);
    part["since"] = json!("2026-01-02T00:00:00Z");
    part["before"] = json!("2026-01-01T00:00:00Z");
    let before = desk.get("").await.is(200);
    let sent = upload(&desk, &[("scope", &part.to_string()), ("file", &file)]).await;
    assert_eq!(sent.is(200), before);
    assert_eq!(desk.value(SECRETS).await, "1");
    let own = "select m.source_account from credentials c join mailboxes m on m.id = c.mailbox_id";
    assert_eq!(desk.value(own).await, old("b"));

    // Its data is deleted: it can never run again.
    desk.sql("update jobs set data_deleted_at = now() where id = $job")
        .await;
    let refused = scope(&desk, &typed(&source, &good)).await;
    refused.refused(409, "DATA_DELETED");
    // Running: neither a new scope nor a new password.
    desk.sql("update jobs set data_deleted_at = null, status = 'Running' where id = $job")
        .await;
    let refused = scope(&desk, &typed(&source, &good)).await;
    assert_eq!(refused.refused(409, "INVALID_STATE")["status"], "Running");
    assert_eq!(desk.value(SECRETS).await, "1");
}

/// Another tenant neither reads which mailboxes a job has nor gives them a password.
#[tokio::test(flavor = "multi_thread")]
async fn a_finished_batch_of_another_tenant_is_not_there() {
    let app = TestApp::start().await;
    let (desk, source) = finished(&app).await;
    let stranger = Desk {
        client: app.second_tenant().await,
        ..desk.clone()
    };
    for user in ["b", "d"] {
        let body = typed(&source, &[of(user, Some("pw-b"))]);
        scope(&stranger, &body).await.refused(404, "NOT_FOUND");
    }
    assert_eq!(desk.value(SECRETS).await, "0");
}

/// Whatever is wrong with a body, the answer does not repeat it.
#[tokio::test(flavor = "multi_thread")]
async fn a_broken_body_shows_no_password() {
    let app = TestApp::start().await;
    let (desk, source) = connected(&app).await;
    let good = typed(&source, &[of("a", None), of("b", Some("pw-b"))]);
    let send = async |kind: &str, body: String| {
        let url = format!("{}/api/v1/migrations/{}/scope", app.url, desk.id);
        let request = desk.client.put(url).header("content-type", kind);
        let answer = request.body(body).send().await.unwrap();
        clean(Answer {
            status: answer.status().as_u16(),
            body: answer.json().await.unwrap(),
        })
    };
    let text = good.to_string();
    for broken in [
        text.replace(r#""pw-b""#, r#"["pw-b"]"#),
        text.replace("sourceSecret", "pw-b"),
        text.replace(r#""pw-b""#, r#""pw-b\q""#),
        text[..text.find("pw-b").unwrap() + 4].to_owned(),
        text.replace("ImapBasic", "pw-b"),
    ] {
        assert_ne!(broken, text);
        send("application/json", broken)
            .await
            .refused(400, "INVALID_JSON");
    }
    let mut settings = good.clone();
    settings["sourceConnection"]["settings"]["port"] = json!("pw-b");
    scope(&desk, &settings).await.is(400);

    let file = format!("{HEAD}{},{},pw-b\n", old("b"), new("b"));
    let (kind, whole) = form(&[("scope", &text), ("file", &file)]);
    let end = whole.find("pw-b\n").unwrap();
    for cut in [&whole[..end + 2], &whole[..end + 5]] {
        send(kind, cut.to_owned()).await.refused(400, "INVALID_CSV");
    }
    assert_eq!(desk.value("select count(*) from mailboxes").await, "0");
    send("application/json", text).await.is(200);
}

/// The most pairs of one job. A request has 3 minutes.
#[tokio::test(flavor = "multi_thread")]
async fn ten_thousand_passwords_fit_into_one_request() {
    let app = TestApp::start().await;
    let (desk, source) = connected(&app).await;
    let all = |password: Option<&str>| {
        let all = (0..10_000).map(|n| of(&format!("u{n}"), password));
        all.collect::<Vec<_>>()
    };
    let in_time = async |body: &Value| {
        let since = Instant::now();
        scope(&desk, body).await.is(200);
        assert!(since.elapsed() < Duration::from_secs(60));
    };
    in_time(&typed(&source, &all(Some("pw-x")))).await;
    in_time(&batch(&all(None))).await;
    desk.sql(
        "update jobs set status = 'Completed', run_no = 1 where id = $job;
         delete from credentials where job_id = $job",
    )
    .await;
    in_time(&typed(&source, &all(Some("pw-x")))).await;
    assert_eq!(desk.value(SECRETS).await, "10000");
}
