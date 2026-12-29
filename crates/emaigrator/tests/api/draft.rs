//! Drafts: providers, connections, mailboxes, and who may see them.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};

use emaigrator_core::Access;
use emaigrator_engine::StoreError;
use emaigrator_testkit::FakeGraph;
use reqwest::{Client, Method, RequestBuilder, header::HeaderMap};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::JoinSet,
    time::{advance, pause, resume, sleep, timeout},
};
use uuid::Uuid;

use crate::{
    people::Server,
    support::{ADMIN, DEST, PASSWORD, SECRET, SOURCE, TestApp},
};

/// The password of one pair.
const OWN: &str = "own-hunter2";
const HEAD: &str = "source_mailbox,destination_mailbox\n";
const MIB: usize = 1024 * 1024;

struct Answer {
    status: u16,
    headers: HeaderMap,
    body: Value,
}

impl Answer {
    #[track_caller]
    fn is(self, status: u16) -> Value {
        assert_eq!(self.status, status, "{}", self.body);
        self.body
    }

    #[track_caller]
    fn refused(self, status: u16, code: &str) -> Value {
        let body = self.is(status);
        assert_eq!(body["code"], code, "{body}");
        body
    }

    /// 400 `VALIDATION_FAILED` that names these fields and no other.
    #[track_caller]
    fn names(self, fields: &[&str]) -> Value {
        let body = self.refused(400, "VALIDATION_FAILED");
        let named: Vec<_> = body["fields"].as_object().unwrap().keys().collect();
        assert_eq!(named, fields, "{body}");
        body
    }
}

/// No answer shows a secret, whatever was asked.
async fn send(request: RequestBuilder) -> Answer {
    let answer = request.send().await.unwrap();
    let (status, headers) = (answer.status().as_u16(), answer.headers().clone());
    let text = answer.text().await.unwrap();
    for secret in [SECRET, OWN, FakeGraph::SECRET] {
        assert!(!text.contains(secret), "a secret is in the answer");
    }
    Answer {
        status,
        headers,
        body: serde_json::from_str(&text).unwrap_or_default(),
    }
}

/// One person, and the job that the calls are about.
struct Desk<'a> {
    app: &'a TestApp,
    client: Client,
    id: Uuid,
}

impl Desk<'_> {
    fn at(&self, method: Method, path: &str) -> RequestBuilder {
        let url = format!("{}/api/v1/migrations/{}{path}", self.app.url, self.id);
        self.client.request(method, url)
    }

    async fn shown(&self) -> Value {
        send(self.at(Method::GET, "")).await.is(200)
    }

    async fn put(&self, path: &str, body: &Value) -> Answer {
        send(self.at(Method::PUT, path).json(body)).await
    }

    async fn test(&self, side: &str) -> Value {
        let path = format!("/connection/{side}/test");
        send(self.at(Method::POST, &path)).await.is(200)
    }

    /// `PUT scope` with a form, as a browser sends it.
    async fn upload(&self, parts: &[(&str, &str)]) -> Answer {
        let (kind, body) = form(parts);
        let request = self.at(Method::PUT, "/scope").header("content-type", kind);
        send(request.body(body)).await
    }

    async fn sql(&self, statement: &str) {
        let statement = statement.replace("$job", &format!("'{}'", self.id));
        let done = sqlx::raw_sql(AssertSqlSafe(statement));
        done.execute(&self.app.pool).await.unwrap();
    }

    /// Every row of the job, as text.
    async fn rows(&self) -> String {
        rows(&self.app.pool, self.id).await
    }

    /// The rows of `credentials`, with their ids.
    async fn secrets(&self) -> Vec<(Uuid, String, Option<Uuid>)> {
        let rows = sqlx::query_as(
            "select id, side, mailbox_id from credentials where job_id = $1 order by side, id",
        );
        rows.bind(self.id).fetch_all(&self.app.pool).await.unwrap()
    }
}

async fn rows(pool: &PgPool, job: Uuid) -> String {
    let rows = sqlx::query_scalar(
        "select concat((select row_to_json(j) from jobs j where id = $1),
             (select json_agg(m order by position) from mailboxes m where job_id = $1),
             (select json_agg(c order by side) from connections c where job_id = $1),
             (select json_agg(k order by id) from credentials k where job_id = $1))",
    );
    rows.bind(job).fetch_one(pool).await.unwrap()
}

/// The content type and the body.
pub fn form(parts: &[(&str, &str)]) -> (&'static str, String) {
    let mut body = String::new();
    for (name, text) in parts {
        let file = if *name == "file" {
            "; filename=\"pairs.csv\"\r\nContent-Type: text/csv"
        } else {
            ""
        };
        write!(
            body,
            "--cut\r\nContent-Disposition: form-data; name=\"{name}\"{file}\r\n\r\n{text}\r\n"
        )
        .unwrap();
    }
    ("multipart/form-data; boundary=cut", body + "--cut--\r\n")
}

pub fn pair(source: &str, dest: &str) -> Value {
    json!({ "sourceMailbox": source, "destMailbox": dest })
}

pub fn batch(pairs: &[Value]) -> Value {
    json!({ "isBatch": true, "pairs": pairs })
}

/// The admin with a draft that has its providers.
async fn draft(app: &TestApp) -> Desk<'_> {
    let client = app.admin().await;
    let id = app.draft(&client).await;
    Desk { app, client, id }
}

/// The admin with a job that is ready for the scan.
async fn ready(app: &TestApp) -> Desk<'_> {
    let client = app.admin().await;
    let id = app.job_ready_to_scan(&client).await;
    Desk { app, client, id }
}

#[tokio::test(flavor = "multi_thread")]
async fn g57_subjects_are_stored_only_when_asked() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let made = send(client.post(format!("{}/api/v1/migrations", app.url))).await;
    let place = made.headers["location"].to_str().unwrap().to_owned();
    let made = made.is(201);
    assert_eq!(made["storeSubjects"], false);
    assert_eq!(
        (&made["wizardStep"], &made["status"]),
        (&json!(1), &json!("Draft"))
    );
    assert_eq!(
        (&made["progress"], &made["mailboxCount"]),
        (&json!(null), &json!(0))
    );
    let id = made["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(place, format!("/api/v1/migrations/{id}"));
    let maker = "select email from users u join jobs j on j.created_by = u.id where j.id = $1";
    let maker = sqlx::query_scalar::<_, String>(maker).bind(id);
    assert_eq!(maker.fetch_one(&app.pool).await.unwrap(), ADMIN);
    let desk = Desk {
        app: &app,
        client,
        id,
    };
    assert_eq!(desk.shown().await, made);

    let mut scope = batch(&[pair("a@old.com", "a@new.com")]);
    scope["storeSubjects"] = json!(true);
    assert_eq!(
        desk.put("/scope", &scope).await.is(200)["storeSubjects"],
        true
    );
    assert_eq!(desk.shown().await["storeSubjects"], true);
    scope.as_object_mut().unwrap().remove("storeSubjects");
    assert_eq!(
        desk.put("/scope", &scope).await.is(200)["storeSubjects"],
        false
    );
    assert_eq!(desk.shown().await["storeSubjects"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn g64_a_changed_connection_loses_its_test_result() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    app.imap.add_user(SOURCE, SECRET);
    let saved = desk
        .put("/connection/from", &app.imap_side(SOURCE))
        .await
        .is(200);
    let from = &saved["connections"]["from"];
    assert_eq!(
        (&from["testOk"], &from["testedAt"]),
        (&json!(null), &json!(null))
    );
    let tested = desk.test("from").await;
    assert_eq!(
        (&tested["ok"], &tested["error"]),
        (&json!(true), &json!(null))
    );
    assert_eq!(
        (&tested["folderCount"], &tested["messageCount"]),
        (&json!(1), &json!(0))
    );
    let from = desk.shown().await["connections"]["from"].clone();
    assert_eq!(
        (&from["testOk"], &from["testError"]),
        (&json!(true), &json!(null))
    );
    let at = OffsetDateTime::parse(from["testedAt"].as_str().unwrap(), &Rfc3339).unwrap();
    assert!((OffsetDateTime::now_utc() - at).abs() < time::Duration::minutes(1));

    let other = app.imap_side("bob@source.com");
    let changed = desk.put("/connection/from", &other).await.is(200);
    let from = &changed["connections"]["from"];
    assert_eq!(
        (&from["testOk"], &from["testedAt"]),
        (&json!(null), &json!(null))
    );

    // Nobody has that name. The refusal is an answer, and it is kept too.
    let tested = desk.test("from").await;
    assert_eq!(tested["ok"], false);
    assert_eq!(tested["error"]["code"], "IMAP_AUTH_FAILED", "{tested}");
    let help = "https://emaigrator.com/docs/connectors/workmail-imap/";
    assert_eq!(tested["error"]["helpUrl"], help);
    // Nobody counted anything, so no number of messages is shown (MAIL-S6).
    assert_eq!(
        (&tested["folderCount"], &tested["messageCount"]),
        (&json!(0), &json!(null))
    );
    let from = desk.shown().await["connections"]["from"].clone();
    assert_eq!(
        (&from["testOk"], &from["testError"]),
        (&json!(false), &tested["error"])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_14_json_pairs_get_the_same_checks_as_a_csv() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    desk.put("/scope", &batch(&[pair("old@old.com", "old@new.com")]))
        .await
        .is(200);
    let before = desk.rows().await;
    let good = pair("a@old.com", "a@new.com");
    for (pairs, text) in [
        (vec![pair("a@old.com", "")], "Row 1: a mailbox is missing."),
        (
            vec![pair("alice", "a@new.com")],
            "Row 1: a mailbox address is not valid.",
        ),
        (
            vec![good.clone(), good],
            "Row 2: the source mailbox a@old.com is there twice.",
        ),
    ] {
        let refused = desk.put("/scope", &batch(&pairs)).await.names(&["pairs"]);
        assert_eq!(refused["fields"]["pairs"], json!([text]));
    }
    let none = desk.put("/scope", &batch(&[])).await.names(&["pairs"]);
    assert_eq!(
        none["fields"]["pairs"],
        json!(["at least one mailbox pair is required"])
    );
    assert_eq!(desk.rows().await, before);

    // The limit of the pairs is one for both ways in.
    let many: Vec<_> = (0..10_001)
        .map(|n| pair(&format!("{n}@o.c"), "a@n.c"))
        .collect();
    desk.put("/scope", &batch(&many))
        .await
        .refused(413, "TOO_LARGE");
    assert_eq!(desk.rows().await, before);
    let most = desk.put("/scope", &batch(&many[1..])).await.is(200);
    assert_eq!(most["mailboxCount"], 10_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_16_a_missing_secret_keeps_the_stored_one() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    app.imap.add_user(SOURCE, SECRET);
    let mut body = app.imap_side(SOURCE);
    desk.put("/connection/from", &body).await.is(200);
    let stored = desk.secrets().await;
    assert_eq!(stored.len(), 1);
    for secret in [None, Some("")] {
        body.as_object_mut().unwrap().remove("secret");
        if let Some(text) = secret {
            body["secret"] = json!(text);
        }
        let saved = desk.put("/connection/from", &body).await.is(200);
        assert_eq!(saved["connections"]["from"]["hasSecret"], true);
        assert_eq!(desk.test("from").await["ok"], true);
        assert_eq!(desk.secrets().await, stored);

        let mut other = body.clone();
        other["settings"]["accountEmail"] = json!("bob@source.com");
        let refused = desk
            .put("/connection/from", &other)
            .await
            .names(&["secret"]);
        assert_eq!(
            refused["fields"]["secret"],
            json!([
                "Type the password or secret. A saved one is used only for the same server and account."
            ])
        );
    }
    let from = desk.shown().await["connections"]["from"].clone();
    assert_eq!(
        (&from["testOk"], &from["settings"]["accountEmail"]),
        (&json!(true), &json!(SOURCE))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_job_takes_only_a_new_secret() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    for status in ["Completed", "Partial", "Failed", "Cancelled"] {
        desk.sql(&format!(
            "update jobs set status = '{status}', run_no = 1 where id = $job; delete from credentials where job_id = $job"
        ))
        .await;
        let shown = desk.shown().await;
        for side in ["from", "to"] {
            assert_eq!(shown["connections"][side]["hasSecret"], false);
        }
        let from = &shown["connections"]["from"];
        let mut body = json!({ "auth": from["auth"], "settings": from["settings"] });
        desk.put("/connection/from", &body).await.names(&["secret"]);
        body["secret"] = json!("");
        desk.put("/connection/from", &body).await.names(&["secret"]);
        assert_eq!(desk.secrets().await.len(), 0);
        body["secret"] = json!(SECRET);
        let mut renewed = desk.put("/connection/from", &body).await.is(200);
        assert_eq!(renewed["connections"]["from"]["hasSecret"], true);
        // Nothing else changed.
        renewed["connections"]["from"]["hasSecret"] = json!(false);
        assert_eq!(renewed, shown);
        assert_eq!(
            (&shown["status"], &from["testOk"]),
            (&json!(status), &json!(true))
        );
        let stored = desk.secrets().await;
        assert_eq!(stored.len(), 1);

        let before = desk.rows().await;
        for (key, value) in [
            ("accountEmail", "bob@source.com"),
            ("host", "127.0.0.1"),
            ("port", "143"),
            ("security", "starttls"),
        ] {
            let mut other = body.clone();
            other["settings"][key] = json!(value);
            let refused = desk.put("/connection/from", &other).await;
            assert_eq!(refused.refused(409, "INVALID_STATE")["status"], status);
        }
        // A test could not be stored any more, so it does not reach the mail server.
        let asked = app.imap.commands().len();
        let test = desk.at(Method::POST, "/connection/from/test");
        let refused = send(test).await.refused(409, "INVALID_STATE");
        let why = "This is not possible at this point of the migration.";
        assert_eq!(refused["message"], why);
        assert_eq!(refused["status"], status);
        assert_eq!(app.imap.commands().len(), asked);
        assert_eq!(desk.rows().await, before);
    }
    let from = desk.shown().await["connections"]["from"].clone();
    let body = json!({ "auth": from["auth"], "settings": from["settings"], "secret": SECRET });
    desk.sql("update jobs set status = 'Running' where id = $job")
        .await;
    let before = desk.rows().await;
    let refused = desk.put("/connection/from", &body).await;
    assert_eq!(refused.refused(409, "INVALID_STATE")["status"], "Running");
    // Nor is a secret asked for.
    let same = json!({ "auth": from["auth"], "settings": from["settings"] });
    let refused = desk.put("/connection/from", &same).await;
    refused.refused(409, "INVALID_STATE");
    assert_eq!(desk.rows().await, before);
    // It can never run again, so it takes no secret and asks for none.
    for (change, code) in [
        ("status = 'Cancelled', run_no = 0", "INVALID_STATE"),
        (
            "status = 'Failed', run_no = 1, data_deleted_at = now()",
            "DATA_DELETED",
        ),
    ] {
        desk.sql(&format!("update jobs set {change} where id = $job"))
            .await;
        let before = desk.rows().await;
        for body in [&body, &same] {
            desk.put("/connection/from", body).await.refused(409, code);
        }
        assert_eq!(desk.rows().await, before);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_25_the_job_list_is_newest_first_and_paged() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let mut made = Vec::new();
    for _ in 0..3 {
        made.push(app.draft(&client).await);
    }
    let page = async |client: &Client, query: &str| {
        send(client.get(format!("{}/api/v1/migrations{query}", app.url))).await
    };
    let ids = |body: &Value| -> Vec<Uuid> {
        let items = body["items"].as_array().unwrap().iter();
        items
            .map(|job| job["id"].as_str().unwrap().parse().unwrap())
            .collect()
    };
    let first = page(&client, "?limit=2").await.is(200);
    assert_eq!(ids(&first), [made[2], made[1]]);
    assert_eq!(first["nextAfter"], json!(made[1]));
    let second = page(&client, &format!("?after={}&limit=2", made[1]))
        .await
        .is(200);
    assert_eq!(ids(&second), [made[0]]);
    assert_eq!(second["nextAfter"], json!(null));
    let all = page(&client, "").await.is(200);
    assert_eq!(ids(&all), [made[2], made[1], made[0]]);
    assert_eq!(all["nextAfter"], json!(null));

    for (query, field) in [
        ("?limit=0", "limit"),
        ("?limit=501", "limit"),
        ("?limit=two", "limit"),
        ("?status=Queued", "status"),
        ("?after=2", "after"),
        ("?q=%00", "q"),
    ] {
        page(&client, query).await.names(&[field]);
    }
    page(&client, "?stauts=Draft")
        .await
        .refused(400, "VALIDATION_FAILED");

    // The filters of the store.
    let desk = Desk {
        app: &app,
        client: client.clone(),
        id: made[1],
    };
    desk.put("/scope", &batch(&[pair("Ann@old.com", "x@new.com")]))
        .await
        .is(200);
    desk.sql("update jobs set status = 'Paused' where id = $job")
        .await;
    for (query, count) in [
        ("?q=aNN%40", 1),
        ("?q=nobody", 0),
        ("?q=", 3),
        ("?status=Paused", 1),
        ("?status=Draft", 2),
        ("?status=Draft&q=ann", 0),
        ("?limit=500", 3),
    ] {
        let found = page(&client, query).await.is(200);
        assert_eq!(ids(&found).len(), count, "{query}");
    }
    // The list and the one job show the same. The list does not read the plan: this one is no plan.
    desk.sql("update jobs set plan = '{}' where id = $job")
        .await;
    let found = page(&client, "?status=Paused").await.is(200);
    desk.sql("update jobs set plan = null where id = $job")
        .await;
    assert_eq!(found["items"][0], desk.shown().await);

    desk.sql(
        "insert into jobs (id, tenant_id) select gen_random_uuid(), tenant_id from jobs, generate_series(1, 100) where id = $job",
    )
    .await;
    let found = page(&client, "").await.is(200);
    assert_eq!(ids(&found).len(), 100);
    assert_eq!(found["nextAfter"], found["items"][99]["id"]);

    let theirs = page(&app.second_tenant().await, "").await.is(200);
    assert_eq!(theirs, json!({ "items": [], "nextAfter": null }));
}

/// A new route with `{id}` gets a row here: a body that would be valid, and what the owner of a job that is ready for
/// the scan gets for it.
#[tokio::test(flavor = "multi_thread")]
async fn another_tenants_id_is_404_on_every_route() {
    let app = TestApp::start().await;
    let imap = app.imap_side(SOURCE);
    let table = [
        ("get", "", json!(null), 200),
        ("delete", "", json!(null), 204),
        (
            "patch",
            "/endpoints",
            json!({ "from": "imap", "to": "graph" }),
            200,
        ),
        ("patch", "/mode", json!({ "mode": "reconcile" }), 200),
        ("put", "/connection/{side}", imap, 200),
        ("post", "/connection/{side}/test", json!(null), 200),
        ("put", "/scope", batch(&[pair(SOURCE, "a@new.com")]), 200),
        ("get", "/mailboxes", json!(null), 200),
        ("post", "/preflight", json!(null), 202),
        // Its own job has no plan yet. `api_new_4_…` asks for one of another tenant.
        ("get", "/preflight", json!(null), 404),
        (
            "post",
            "/approve",
            json!({ "scanNo": 1, "resolutions": [] }),
            409,
        ),
        ("post", "/pause", json!(null), 409),
        ("post", "/resume", json!(null), 409),
        ("post", "/cancel", json!(null), 409),
        ("post", "/rerun", json!(null), 409),
        ("post", "/reconcile", json!(null), 200),
        // Off without `[ai]`. `f20_explains_…` asks for the job of another tenant with it.
        ("post", "/explain", json!({ "code": "graph:unknown" }), 404),
        ("get", "/results", json!(null), 200),
        ("get", "/audit", json!(null), 200),
        // Its own job is not finished.
        ("delete", "/data", json!(null), 409),
        // Its own job has had no run.
        ("get", "/report", json!(null), 409),
    ];
    let document = send(app.client().get(format!("{}/openapi.json", app.url))).await;
    let mut routes = Vec::new();
    for (path, methods) in document.is(200)["paths"].as_object().unwrap() {
        if path.contains("{id}") {
            let methods = methods.as_object().unwrap().keys();
            routes.extend(methods.map(|method| (method.clone(), path.clone())));
        }
    }
    let mut rows: Vec<_> = table
        .iter()
        .map(|(method, path, ..)| {
            (
                (*method).to_owned(),
                format!("/api/v1/migrations/{{id}}{path}"),
            )
        })
        .collect();
    // The id of a person. `a_person_of_another_tenant_is_not_there` asks these two.
    rows.extend(["delete", "patch"].map(|method| (method.into(), "/api/v1/people/{id}".into())));
    routes.sort();
    rows.sort();
    assert_eq!(rows, routes, "each route with an id needs one row");

    let (owner, stranger) = (app.admin().await, app.second_tenant().await);
    let theirs = app.job_ready_to_scan(&owner).await;
    let before = self::rows(&app.pool, theirs).await;
    for (method, path, body, expected) in table {
        let method = Method::from_bytes(method.to_uppercase().as_bytes()).unwrap();
        let path = path.replace("{side}", "from");
        let ask = async |client: &Client, id: Uuid| {
            let desk = Desk {
                app: &app,
                client: client.clone(),
                id,
            };
            let mut request = desk.at(method.clone(), &path);
            if !body.is_null() {
                request = request.json(&body);
            }
            send(request).await
        };
        let mut foreign = ask(&stranger, theirs).await.refused(404, "NOT_FOUND");
        assert_eq!(
            self::rows(&app.pool, theirs).await,
            before,
            "{method} {path}"
        );
        // The same words as for an id that nobody has.
        let mut unknown = ask(&stranger, Uuid::now_v7())
            .await
            .refused(404, "NOT_FOUND");
        for answer in [&mut foreign, &mut unknown] {
            answer.as_object_mut().unwrap().remove("traceId");
        }
        assert_eq!(foreign, unknown);
        let own = app.job_ready_to_scan(&owner).await;
        ask(&owner, own).await.is(expected);
    }
    // The way in that is no JSON.
    let desk = Desk {
        app: &app,
        client: stranger,
        id: theirs,
    };
    let file = format!("{HEAD}a@old.com,a@new.com\n");
    desk.upload(&[("file", &file)])
        .await
        .refused(404, "NOT_FOUND");
    assert_eq!(self::rows(&app.pool, theirs).await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_csv_upload_replaces_the_mailboxes() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    desk.put("/scope", &batch(&[pair("old@old.com", "old@new.com")]))
        .await
        .is(200);
    let file = format!("{HEAD}a@old.com,a@new.com\nb@old.com, b@new.com\nc@old.com,c@new.com\n");
    let saved = desk.upload(&[("file", &file)]).await.is(200);
    assert_eq!(
        (&saved["isBatch"], &saved["mailboxCount"]),
        (&json!(true), &json!(3))
    );
    assert_eq!(
        (&saved["wizardStep"], &saved["storeSubjects"]),
        (&json!(3), &json!(false))
    );
    let all = send(desk.at(Method::GET, "/mailboxes")).await.is(200);
    let all: Vec<_> = all
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (&m["source"], &m["dest"]))
        .collect();
    let [a, b, c] =
        ["a", "b", "c"].map(|n| (json!(format!("{n}@old.com")), json!(format!("{n}@new.com"))));
    assert_eq!(all, [(&a.0, &a.1), (&b.0, &b.1), (&c.0, &c.1)]);

    // The other fields come in a part of their own. Its `pairs` and its `isBatch` mean nothing.
    let scope = json!({ "isBatch": false, "pairs": [pair("z", "")], "storeSubjects": true, "excludeFolders": [["Archive", "2020"]] });
    let saved = desk
        .upload(&[("scope", &scope.to_string()), ("file", &file)])
        .await
        .is(200);
    assert_eq!(
        (&saved["isBatch"], &saved["mailboxCount"]),
        (&json!(true), &json!(3))
    );
    assert_eq!(
        (&saved["storeSubjects"], &saved["excludeFolders"]),
        (&json!(true), &json!([["Archive", "2020"]]))
    );

    let before = desk.rows().await;
    let twice = format!("{HEAD}a@old.com,a@new.com\na@old.com,c@new.com\n");
    let refused = desk
        .upload(&[("file", &twice)])
        .await
        .refused(400, "INVALID_CSV");
    let text = "Row 3: the source mailbox a@old.com is there twice.";
    assert_eq!(refused["fields"], json!({ "pairs": [text] }));
    let text = "The file has mistakes. Correct it, then choose it again.";
    assert_eq!(refused["message"], text);
    let mut many = HEAD.to_owned();
    for n in 0..10_001 {
        writeln!(many, "{n}@o.c,a@n.c").unwrap();
    }
    desk.upload(&[("file", &many)])
        .await
        .refused(413, "TOO_LARGE");

    let scope = scope.to_string();
    let misspelled = json!({ "isBatch": true, "pairs": [], "excludeFoldesr": [] }).to_string();
    for (parts, code) in [
        (
            &[("file", &*file), ("scope", &*misspelled)][..],
            "INVALID_JSON",
        ),
        (&[("file", &*file), ("scope", "{")], "INVALID_JSON"),
        (&[("scope", &*scope)], "INVALID_CSV"),
        (&[("file", &*file), ("file", &*file)], "INVALID_CSV"),
        (&[("file", &*file), ("flie", &*file)], "INVALID_CSV"),
        (
            &[("scope", "{}"), ("scope", &*scope), ("file", &*file)],
            "INVALID_CSV",
        ),
        (&[], "INVALID_CSV"),
        (&[("file", "")], "INVALID_CSV"),
    ] {
        desk.upload(parts).await.refused(400, code);
    }
    for (kind, body) in [
        ("multipart/form-data", form(&[("file", &file)]).1),
        (
            "multipart/form-data; boundary=cut",
            "--cut\r\nhunter2".to_owned(),
        ),
    ] {
        let request = desk.at(Method::PUT, "/scope").header("content-type", kind);
        send(request.body(body)).await.refused(400, "INVALID_CSV");
    }
    assert_eq!(desk.rows().await, before);
}

/// The head of an upload on a connection of its own, as one of the simple clients that write first and read later.
async fn connect(desk: &Desk<'_>, length: usize) -> TcpStream {
    let host = desk.app.url.strip_prefix("http://").unwrap();
    let body = json!({ "email": ADMIN, "password": PASSWORD });
    let login = desk
        .app
        .client()
        .post(format!("{}/api/v1/auth/login", desk.app.url));
    let answer = login.json(&body).send().await.unwrap();
    let cookie = answer.headers()["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap();
    let mut stream = TcpStream::connect(host).await.unwrap();
    let head = format!(
        "PUT /api/v1/migrations/{}/scope HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\nConnection: close\r\n\
         Content-Type: multipart/form-data; boundary=cut\r\nContent-Length: {length}\r\n\r\n",
        desk.id
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_sends_too_much_still_sees_the_413() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    let size_of = |length: usize| {
        let line = "a@old.com,a@new.com";
        // A note at the end of the only row fills the file.
        format!(
            "{HEAD}{line},{}",
            "n".repeat(length - HEAD.len() - line.len() - 1)
        )
    };
    let whole = desk.upload(&[("file", &size_of(5 * MIB))]).await.is(200);
    assert_eq!(whole["mailboxCount"], 1);
    let before = desk.rows().await;
    for (file, wait) in [
        (5 * MIB + 1, Duration::ZERO),
        (9 * MIB, Duration::ZERO),
        // Slow: the answer waits for the end.
        (9 * MIB, Duration::from_millis(10)),
    ] {
        let body = form(&[("file", &size_of(file))]).1;
        for _ in 0..if wait.is_zero() { 3 } else { 1 } {
            let mut stream = connect(&desk, body.len()).await;
            for piece in body.as_bytes().chunks(64 * 1024) {
                stream.write_all(piece).await.unwrap();
                sleep(wait).await;
            }
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            assert!(answer.starts_with("HTTP/1.1 413 "), "{answer}");
            assert!(answer.contains("\"TOO_LARGE\""), "{answer}");
        }
    }
    // JSON has the limit of the file.
    let long = format!("{{\"isBatch\":true,\"pairs\":[]{}}}", " ".repeat(5 * MIB));
    let request = desk
        .at(Method::PUT, "/scope")
        .header("content-type", "application/json");
    send(request.body(long)).await.refused(413, "TOO_LARGE");
    assert_eq!(desk.rows().await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_never_stops_is_cut_off() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    let mut stream = connect(&desk, 1 << 40).await;
    let head = form(&[("file", HEAD)]).1;
    let head = head.strip_suffix("\r\n--cut--\r\n").unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    let piece = vec![b'n'; 64 * 1024];
    let mut sent = 0;
    let since = Instant::now();
    while let Ok(Ok(())) = timeout(Duration::from_secs(10), stream.write_all(&piece)).await {
        sent += piece.len();
        // What the server read, and what fits between the two.
        assert!(sent < 40 * MIB, "{sent}");
    }
    assert!(sent >= 9 * MIB, "{sent}");
    assert!(since.elapsed() < Duration::from_secs(10));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_single_job_takes_the_addresses_of_its_connections() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    let single = json!({ "isBatch": false, "pairs": [] });
    let text =
        "connect both the source and destination (with an account email) before setting scope";
    let refused = desk.put("/scope", &single).await.names(&["connection"]);
    assert_eq!(refused["fields"]["connection"], json!([text]));
    desk.put("/connection/from", &app.imap_side(SOURCE))
        .await
        .is(200);
    desk.put("/scope", &single).await.names(&["connection"]);
    let mut to = TestApp::graph_side(DEST);
    to["settings"]
        .as_object_mut()
        .unwrap()
        .remove("accountEmail");
    desk.put("/connection/to", &to).await.is(200);
    desk.put("/scope", &single).await.names(&["connection"]);
    desk.put("/connection/to", &TestApp::graph_side(DEST))
        .await
        .is(200);
    let saved = desk.put("/scope", &single).await.is(200);
    assert_eq!(
        (&saved["isBatch"], &saved["mailboxCount"]),
        (&json!(false), &json!(1))
    );
    let all = send(desk.at(Method::GET, "/mailboxes")).await.is(200);
    assert_eq!(
        (&all[0]["source"], &all[0]["dest"]),
        (&json!(SOURCE), &json!(DEST))
    );
    assert_eq!(all[0]["status"], "Pending");

    // One pair may be named, two are a batch.
    let (one, two) = (pair(SOURCE, "new@biz.com"), pair("b@biz.com", "c@biz.com"));
    let named = json!({ "isBatch": false, "pairs": [one] });
    assert_eq!(desk.put("/scope", &named).await.is(200)["mailboxCount"], 1);
    let both = json!({ "isBatch": false, "pairs": [one, two] });
    desk.put("/scope", &both).await.names(&["pairs"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_password_for_a_changed_source_is_refused() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    let side = |host: &str| {
        let settings = json!({ "host": host, "accountEmail": "a@old.com" });
        json!({ "auth": "ImapBasic", "settings": settings, "secret": SECRET })
    };
    let (one, two) = (side("one.example.com"), side("two.example.com"));
    let pairs = [
        pair("a@old.com", "a@new.com"),
        pair("b@old.com", "b@new.com"),
    ];
    // Nobody needs a password before the source is connected.
    desk.put("/scope", &batch(&pairs)).await.is(200);
    desk.put("/connection/from", &one).await.is(200);
    let shown = async || {
        let from = desk.shown().await["connections"]["from"].clone();
        json!({ "auth": from["auth"], "settings": from["settings"] })
    };
    let first = shown().await;
    desk.put("/connection/from", &two).await.is(200);
    let before = desk.rows().await;

    let mut scope = batch(&pairs);
    scope["pairs"][1]["sourceSecret"] = json!(OWN);
    // Another provider in an old tab says the same.
    let graph =
        json!({ "auth": "GraphAppOAuth", "settings": TestApp::graph_side(DEST)["settings"] });
    for typed_for in [Some(first), None, Some(graph)] {
        scope.as_object_mut().unwrap().remove("sourceConnection");
        if let Some(typed_for) = typed_for {
            scope["sourceConnection"] = typed_for;
        }
        let refused = desk.put("/scope", &scope).await.names(&["pairs"]);
        let text = "The source connection has changed. Type the passwords again.";
        assert_eq!(refused["fields"]["pairs"], json!([text]));
        assert_eq!(desk.rows().await, before);
    }
    scope["sourceConnection"] = shown().await;
    let mut unknown = scope.clone();
    unknown["sourceConnection"]["settings"]["hots"] = json!("hunter2");
    let refused = desk
        .put("/scope", &unknown)
        .await
        .names(&["sourceConnection"]);
    assert_eq!(
        refused["fields"]["sourceConnection"],
        json!(["hots: Unknown setting."])
    );

    desk.put("/scope", &scope).await.is(200);
    let own = desk.secrets().await;
    assert_eq!(
        own.iter()
            .filter(|(_, _, mailbox)| mailbox.is_some())
            .count(),
        1
    );
    let listed = async || {
        let all = send(desk.at(Method::GET, "/mailboxes")).await.is(200);
        let has = all.as_array().unwrap().iter().map(|one| &one["hasSecret"]);
        json!(has.collect::<Vec<_>>())
    };
    assert_eq!(listed().await, json!([false, true]));
    // The password of one mailbox is not the secret of the connection.
    desk.sql("delete from credentials where job_id = $job and mailbox_id is null")
        .await;
    let from = desk.shown().await["connections"]["from"].clone();
    assert_eq!(from["hasSecret"], false);
    desk.put("/connection/from", &two).await.is(200);
    // No text is no password, so the connection does not matter.
    scope["pairs"][1]["sourceSecret"] = json!("");
    scope.as_object_mut().unwrap().remove("sourceConnection");
    desk.put("/scope", &scope).await.is(200);
    // The one that was typed before is still there, with its id.
    let kept = desk.secrets().await;
    let of_pair = |all: &[(Uuid, String, Option<Uuid>)]| {
        let found = all.iter().find(|(_, _, mailbox)| mailbox.is_some());
        found.unwrap().0
    };
    assert_eq!((kept.len(), of_pair(&kept)), (2, of_pair(&own)));
}

#[tokio::test(flavor = "multi_thread")]
async fn since_after_before_is_400() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    let good = batch(&[pair("a@old.com", "a@new.com")]);
    desk.put("/scope", &good).await.is(200);
    let before = desk.rows().await;
    let in_days = |days: i64, more: i64| {
        let at =
            OffsetDateTime::now_utc() + time::Duration::days(days) + time::Duration::minutes(more);
        json!(at.format(&Rfc3339).unwrap())
    };
    let (january, february) = (json!("2026-01-01T00:00:00Z"), json!("2026-02-01T00:00:00Z"));
    for (more, fields) in [
        (
            json!({ "since": february, "before": january }),
            &["before"][..],
        ),
        (json!({ "since": january, "before": january }), &["before"]),
        (
            json!({ "keepSecretsUntil": in_days(0, -1) }),
            &["keepSecretsUntil"],
        ),
        (
            json!({ "keepSecretsUntil": in_days(14, 1) }),
            &["keepSecretsUntil"],
        ),
        (
            json!({ "includeFolders": [["a"], []] }),
            &["includeFolders"],
        ),
        (
            json!({ "excludeFolders": [["a", ""]] }),
            &["excludeFolders"],
        ),
        (json!({ "excludeFolders": [["a\0"]] }), &["excludeFolders"]),
        // Years that the answer cannot write any more, or that no clock has.
        (json!({ "since": "0000-01-01T00:00:00+01:00" }), &["since"]),
        // Year 0 in UTC, which the answer would show.
        (json!({ "since": "0001-01-01T00:00:00+23:59" }), &["since"]),
        (
            json!({ "before": "9998-12-31T23:59:59-01:00" }),
            &["before"],
        ),
        (
            json!({ "before": "9999-12-31T23:59:59-01:00" }),
            &["before"],
        ),
        (
            json!({ "keepSecretsUntil": "9999-12-31T23:59:59-01:00" }),
            &["keepSecretsUntil"],
        ),
        // Everything that is wrong at once.
        (
            json!({ "since": february, "before": january, "excludeFolders": [[]], "pairs": [pair("", "")] }),
            &["before", "excludeFolders", "pairs"],
        ),
    ] {
        let mut scope = good.clone();
        scope
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let refused = desk.put("/scope", &scope).await.names(fields);
        if more.get("since").is_some() && more.get("before").is_some() {
            let text = "Choose a time after “Only mail since”.";
            assert_eq!(refused["fields"]["before"], json!([text]));
        }
    }
    assert_eq!(desk.rows().await, before);

    let mut scope = good;
    let until = in_days(14, -1);
    let more = json!({
        "since": january, "before": february, "keepSecretsUntil": until,
        "includeFolders": [["Projects", "2024"]], "excludeFolders": [["Archive"]],
    });
    scope
        .as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    let saved = desk.put("/scope", &scope).await.is(200);
    for key in ["since", "before", "includeFolders", "excludeFolders"] {
        assert_eq!(saved[key], more[key], "{key}");
    }
    let read = |text: &Value| OffsetDateTime::parse(text.as_str().unwrap(), &Rfc3339).unwrap();
    let off = read(&saved["keepSecretsUntil"]) - read(&until);
    assert!(off.abs() < time::Duration::milliseconds(1), "{off}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_side_takes_only_what_it_can_use() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let list = send(client.get(format!("{}/api/v1/providers", app.url)))
        .await
        .is(200);
    let expected = json!([
        { "id": "imap", "canBeSource": true, "canBeDestination": false, "canBatch": false, "supportedAuth": ["ImapBasic"] },
        { "id": "graph", "canBeSource": false, "canBeDestination": true, "canBatch": true, "supportedAuth": ["GraphAppOAuth"] },
    ]);
    assert_eq!(list, expected);
    let made = send(client.post(format!("{}/api/v1/migrations", app.url)))
        .await
        .is(201);
    let id = made["id"].as_str().unwrap().parse().unwrap();
    let desk = Desk {
        app: &app,
        client,
        id,
    };
    let imap = app.imap_side(SOURCE);
    desk.put("/connection/from", &imap).await.names(&["from"]);
    desk.put("/connection/to", &imap).await.names(&["to"]);
    for (from, to, fields) in [
        ("graph", "graph", &["from"][..]),
        ("imap", "imap", &["to"]),
        ("graph", "imap", &["from", "to"]),
        ("gmail", "graph", &["from"]),
        ("imap", "gmail", &["to"]),
    ] {
        let body = json!({ "from": from, "to": to });
        let request = desk.at(Method::PATCH, "/endpoints").json(&body);
        send(request).await.names(fields);
    }
    assert_eq!(desk.shown().await, made);
    let both = json!({ "from": "imap", "to": "graph" });
    let set = send(desk.at(Method::PATCH, "/endpoints").json(&both))
        .await
        .is(200);
    assert_eq!(
        (&set["from"], &set["to"], &set["wizardStep"]),
        (&json!("imap"), &json!("graph"), &json!(2))
    );
    let reconcile = json!({ "mode": "reconcile" });
    let set = send(desk.at(Method::PATCH, "/mode").json(&reconcile))
        .await
        .is(200);
    assert_eq!(set["mode"], "reconcile");

    // Nothing is saved on this side yet.
    let test = desk.at(Method::POST, "/connection/from/test");
    send(test).await.refused(404, "NOT_FOUND");
    for side in ["From", "source"] {
        let path = format!("/connection/{side}");
        desk.put(&path, &imap).await.refused(400, "INVALID_SIDE");
        let test = desk.at(Method::POST, &format!("{path}/test"));
        send(test).await.refused(400, "INVALID_SIDE");
    }
    // Every wrong field at once, a key that nobody knows too. No value comes back.
    let mut wrong = imap.clone();
    wrong["settings"] =
        json!({ "port": "0", "accountEmail": "hunter2", "hots": "hunter2", "password": "hunter2" });
    let refused = desk.put("/connection/from", &wrong).await;
    let refused = refused.names(&["accountEmail", "host", "hots", "password", "port"]);
    assert_eq!(refused["fields"]["hots"], json!(["Unknown setting."]));
    assert!(!refused.to_string().contains("hunter2"), "{refused}");
    wrong["auth"] = json!("GraphAppOAuth");
    wrong["settings"] = imap["settings"].clone();
    desk.put("/connection/from", &wrong).await.names(&["auth"]);
    assert_eq!(desk.secrets().await.len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_draft_is_thrown_away_with_its_rows() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    assert_eq!(desk.secrets().await.len(), 2);
    desk.sql("update jobs set status = 'Completed' where id = $job")
        .await;
    let refused = send(desk.at(Method::DELETE, "")).await;
    assert_eq!(refused.refused(409, "INVALID_STATE")["status"], "Completed");
    desk.sql("update jobs set status = 'Draft' where id = $job")
        .await;
    send(desk.at(Method::DELETE, "")).await.is(204);
    send(desk.at(Method::GET, ""))
        .await
        .refused(404, "NOT_FOUND");
    send(desk.at(Method::DELETE, ""))
        .await
        .refused(404, "NOT_FOUND");
    assert_eq!(desk.rows().await, "");
}

/// One join over mailboxes and folders would count a mailbox once for each of its folders.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_shows_the_sums_of_its_mailboxes_and_folders() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    let pairs = [
        pair("a@old.com", "a@new.com"),
        pair("b@old.com", "b@new.com"),
    ];
    desk.put("/scope", &batch(&pairs)).await.is(200);
    // A second job of the same tenant, with numbers that belong only to it.
    let other = app.draft(&desk.client).await;
    let other = Desk {
        app: &app,
        client: desk.client.clone(),
        id: other,
    };
    other.put("/scope", &batch(&pairs)).await.is(200);
    for desk in [&desk, &other] {
        // Folder 2 of each mailbox is of this run, folder 1 still of the run before it.
        desk.sql(
            "update jobs set status = 'Running', mode = 'reconcile', run_no = 2, error_code = 'engine:unreachable' where id = $job;
             update mailboxes set status = 'Running', total = 10, migrated = 1, skipped = 4, failed = 1, msgs_per_min = 30,
                 current_folder = '[\"Inbox\"]', throttled_until = now() + interval '1 minute' * (3 - 2 * position)
                 where job_id = $job;
             insert into folders (mailbox_id, source_path, native, dest_path, enumerated_run, reconciled_run, backfilled)
                 select m.id, to_jsonb(array[n::text]), n, '[]', least(n, 2), least(n, 2), n from mailboxes m, generate_series(1, 3) n
                 where m.job_id = $job",
        )
        .await;
    }
    let shown = desk.shown().await;
    assert_eq!(shown["mailboxCount"], 2);
    let expected = json!({
        "total": 20, "migrated": 2, "skipped": 8, "failed": 2, "percent": 60.0, "msgPerMin": 60, "throttled": true,
        "reconcile": { "foldersDone": 4, "folderTotal": 6, "copied": 2, "backfilled": 10, "skipped": 0 },
    });
    assert_eq!(shown["progress"], expected);
    assert_eq!(shown["error"]["code"], "SERVER_UNREACHABLE");
    let all = send(desk.at(Method::GET, "/mailboxes")).await.is(200);
    assert_eq!(all[0]["currentFolder"], json!(["Inbox"]));
    assert_eq!(
        (&all[0]["total"], &all[0]["msgPerMin"]),
        (&json!(10), &json!(30))
    );

    // Waits that are over do not count.
    desk.sql(
        "update mailboxes set throttled_until = now() - interval '1 second' where job_id = $job",
    )
    .await;
    desk.sql("update jobs set mode = 'migrate' where id = $job")
        .await;
    let shown = desk.shown().await;
    assert_eq!(
        (
            &shown["progress"]["throttled"],
            &shown["progress"]["reconcile"]
        ),
        (&json!(false), &json!(null))
    );

    // More than the columns of one mailbox hold.
    for done in ["migrated", "skipped", "failed"] {
        desk.sql(&format!(
            "update mailboxes set total = 2000000000, migrated = 0, skipped = 0, failed = 0 where job_id = $job;
             update mailboxes set {done} = total where job_id = $job"
        ))
        .await;
        let progress = desk.shown().await["progress"].clone();
        assert_eq!(
            (&progress["total"], &progress[done], &progress["percent"]),
            (&json!(i32::MAX), &json!(i32::MAX), &json!(100.0))
        );
    }
}

/// Good and broken ones, with `OWN` as the password of a pair. `good`: a file without one. `from`: the connection.
async fn scopes_with_passwords(desk: &Desk<'_>, good: &str, from: &Value) {
    desk.upload(&[("file", good)]).await.is(200);
    let bad = format!("{HEAD}{SOURCE},{DEST}\n{SOURCE},{DEST}\nhidden,hidden\n");
    desk.upload(&[("file", &bad)]).await.is(400);
    let mut own = pair(SOURCE, DEST);
    own["sourceSecret"] = json!(OWN);
    desk.put("/scope", &batch(&[own.clone()])).await.is(400);
    let source = json!({ "auth": from["auth"], "settings": from["settings"] });
    let mut scope = batch(&[own]);
    scope["sourceConnection"] = source;
    let three = "source_mailbox,destination_mailbox,source_password\n";
    let file = format!("{three}{SOURCE},{DEST},{OWN}\n");
    let json = scope.to_string();
    desk.upload(&[("scope", &json), ("file", &file)])
        .await
        .is(200);
    for file in [
        format!("{three}{SOURCE},{DEST},{OWN},{OWN}\n"),
        format!("{three}{SOURCE},{DEST},\"{OWN}\n"),
        format!("{three}{OWN},{DEST},{OWN}\n"),
    ] {
        desk.upload(&[("scope", &json), ("file", &file)])
            .await
            .is(400);
    }
    let (kind, cut) = form(&[("scope", &json), ("file", &file)]);
    let request = desk.at(Method::PUT, "/scope").header("content-type", kind);
    send(request.body(cut.replace("\r\n--cut--", "")))
        .await
        .is(400);
    let request = desk.at(Method::PUT, "/scope");
    let request = request.header("content-type", "application/json");
    send(request.body(json[..json.len() - 1].to_owned()))
        .await
        .is(400);
}

/// The real program, with its most talkative log.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_of_a_draft_is_in_the_log() {
    let mut app = TestApp::start().await;
    let (port, ca) = (app.imap.port().to_string(), app.imap.ca_file());
    let env = [
        ("EMAIGRATOR_IMAP__ALLOWED_PRIVATE_HOSTS", "localhost"),
        ("EMAIGRATOR_IMAP__ALLOWED_PORTS", &port),
        ("EMAIGRATOR_IMAP__EXTRA_CA_FILE", ca.to_str().unwrap()),
    ];
    let server = Server::start(&app.pool, &env).await;
    app.url.clone_from(&server.url);
    let client = app.second_tenant().await;
    let id = app.draft(&client).await;
    let desk = Desk {
        app: &app,
        client,
        id,
    };

    // A sign-in that works, one that is refused, and a host that does not exist.
    app.imap.add_user(SOURCE, SECRET);
    let mut from = app.imap_side(SOURCE);
    desk.put("/connection/from", &from).await.is(200);
    assert_eq!(desk.test("from").await["ok"], true);
    from["secret"] = json!(OWN);
    desk.put("/connection/from", &from).await.is(200);
    let refused = desk.test("from").await;
    assert_eq!(refused["error"]["code"], "IMAP_AUTH_FAILED", "{refused}");
    from["settings"]["host"] = json!("mail.hidden.invalid");
    desk.put("/connection/from", &from).await.is(200);
    assert_eq!(desk.test("from").await["ok"], false);
    from["settings"]["hidden"] = json!("hidden");
    desk.put("/connection/from", &from).await.is(400);
    desk.put("/connection/to", &TestApp::graph_side(DEST))
        .await
        .is(200);

    let good = format!("{HEAD}{SOURCE},{DEST}\n");
    from["settings"].as_object_mut().unwrap().remove("hidden");
    scopes_with_passwords(&desk, &good, &from).await;
    let list = format!("{}/api/v1/migrations?q=alice", app.url);
    let list = send(desk.client.get(list)).await.is(200);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);

    // The text of a database error can hold a whole row.
    desk.sql(
        "create function fail() returns trigger language plpgsql as $$ begin raise exception '%', new; end $$;
         create trigger t before insert on mailboxes for each row execute function fail();
         create trigger t before insert or update on connections for each row execute function fail()",
    )
    .await;
    desk.upload(&[("file", &good)])
        .await
        .refused(500, "INTERNAL");
    desk.put("/connection/from", &from)
        .await
        .refused(500, "INTERNAL");

    let log = server.text();
    assert_eq!(log.matches("a request failed").count(), 2, "{log}");
    // Not of these routes: with --verbose the connector names the server of each sign-in.
    let of_this_test =
        |line: &&str| !(line.contains(" DEBUG ") && line.contains(": IMAP sign-in "));
    let log: Vec<_> = log.lines().filter(of_this_test).collect();
    let log = log.join("\n");
    for private in [
        "alice",
        "source.com",
        "dest.com",
        "hidden",
        SECRET,
        OWN,
        FakeGraph::SECRET,
        FakeGraph::CLIENT,
    ] {
        assert!(!log.contains(private), "{private}: {log}");
    }
}

/// One thread, so that the clock can be moved.
#[tokio::test]
async fn an_upload_and_a_test_have_3_minutes_and_the_others_60_seconds() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    let mut locked = app.pool.begin().await.unwrap();
    let lock = "lock table jobs in access exclusive mode";
    sqlx::query(lock).execute(&mut *locked).await.unwrap();
    let scope = desk.at(Method::PUT, "/scope");
    let scope = scope.json(&batch(&[pair(SOURCE, DEST)]));
    let test = desk.at(Method::POST, "/connection/from/test");
    let mut asking = JoinSet::new();
    let shown = desk.at(Method::GET, "");
    for (name, request) in [("show", shown), ("scope", scope), ("test", test)] {
        asking.spawn(async move { (name, send(request).await) });
    }
    app.waiting(3).await;
    // Whose answers are there now.
    let mut after = async |seconds: u64| {
        pause();
        advance(Duration::from_secs(seconds)).await;
        resume();
        let mut answers = Vec::new();
        while let Ok(answer) = timeout(Duration::from_millis(200), asking.join_next()).await {
            let Some(answer) = answer else { break };
            let (name, answer) = answer.unwrap();
            answer.refused(500, "INTERNAL");
            answers.push(name);
        }
        answers.sort_unstable();
        answers
    };
    assert_eq!(after(58).await, [""; 0]);
    assert_eq!(after(2).await, ["show"]);
    assert_eq!(after(118).await, [""; 0]);
    assert_eq!(after(2).await, ["scope", "test"]);
}

/// Else the mail goes to the account of before, which no page shows.
#[tokio::test(flavor = "multi_thread")]
async fn a_single_job_never_copies_to_the_account_of_before() {
    const BOB: &str = "bob@dest.com";
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    let (store, single) = (&app.state.store, json!({ "isBatch": false, "pairs": [] }));
    let mail = b"Message-ID: <1@source.com>\r\nSubject: One\r\n\r\nHello\r\n";
    app.imap
        .append(SOURCE, "INBOX", "", "01-Jan-2026 10:00:00 +0000", mail);
    app.graph.add_mailbox(BOB);
    let boxes = async || send(desk.at(Method::GET, "/mailboxes")).await.is(200);
    let first = boxes().await;

    // The same account, in other letters too, is no change.
    let mut same = app.imap_side("Alice@source.com");
    desk.put("/connection/from", &same).await.is(200);
    same["settings"]["accountEmail"] = json!(SOURCE);
    let kept = desk.put("/connection/from", &same).await.is(200);
    assert_eq!(
        (&kept["mailboxCount"], &kept["wizardStep"]),
        (&json!(1), &json!(3))
    );
    assert_eq!(boxes().await, first);
    assert_eq!(desk.test("from").await["ok"], true);

    let to_bob = TestApp::graph_side(BOB);
    let changed = desk.put("/connection/to", &to_bob).await.is(200);
    assert_eq!(
        (&changed["mailboxCount"], &changed["wizardStep"]),
        (&json!(0), &json!(2))
    );
    assert_eq!(desk.test("to").await["ok"], true);
    let refused = store.start_preflight(Access::System, desk.id).await;
    assert!(matches!(refused, Err(StoreError::NotReady("NO_MAILBOXES"))));

    desk.put("/scope", &single).await.is(200);
    assert_eq!(boxes().await[0]["dest"], BOB);
    let until = async |status: &str| {
        let since = Instant::now();
        while desk.shown().await["status"] != status {
            assert!(since.elapsed() < Duration::from_secs(20), "not {status}");
            sleep(Duration::from_millis(50)).await;
        }
    };
    store
        .start_preflight(Access::System, desk.id)
        .await
        .unwrap();
    until("AwaitingApproval").await;
    store
        .approve(Access::System, desk.id, 1, vec![])
        .await
        .unwrap();
    until("Completed").await;
    let count = |address| app.graph.folder(address, &["Inbox"]).len();
    assert_eq!((count(BOB), count(DEST)), (1, 0));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_a_single_job_loses_its_mailbox_with_an_account() {
    let app = TestApp::start().await;
    let desk = ready(&app).await;
    let single = json!({ "isBatch": false, "pairs": [] });
    let from = app.imap_side("bob@source.com");
    let saved = desk.put("/connection/from", &from).await.is(200);
    assert_eq!(saved["mailboxCount"], 0);
    desk.put("/scope", &single).await.is(200);
    // A side that had no connection.
    desk.sql("delete from connections where job_id = $job and side = 'to'")
        .await;
    let to = TestApp::graph_side(DEST);
    let saved = desk.put("/connection/to", &to).await.is(200);
    assert_eq!(saved["mailboxCount"], 0);

    desk.put("/scope", &batch(&[pair("bob@source.com", "a@new.com")]))
        .await
        .is(200);
    let to = TestApp::graph_side("bob@dest.com");
    let saved = desk.put("/connection/to", &to).await.is(200);
    assert_eq!(
        (&saved["mailboxCount"], &saved["wizardStep"]),
        (&json!(1), &json!(3))
    );

    // The scope of a single job and a new account at the same moment.
    let mut held = app.pool.begin().await.unwrap();
    let lock = "select 1 from jobs where id = $1 for update";
    let lock = sqlx::query(lock).bind(desk.id);
    lock.execute(&mut *held).await.unwrap();
    let asked = tokio::spawn(send(desk.at(Method::PUT, "/scope").json(&single)));
    app.waiting(1).await;
    let change = "update connections set settings = replace(settings::text, 'bob@dest', 'eve@dest')::jsonb where job_id = $1";
    let change = sqlx::query(change).bind(desk.id);
    change.execute(&mut *held).await.unwrap();
    held.commit().await.unwrap();
    asked.await.unwrap().is(200);
    let all = send(desk.at(Method::GET, "/mailboxes")).await.is(200);
    assert_eq!(all[0]["dest"], "eve@dest.com");

    // Another provider at the same moment. The secret was sent, so nobody asks for it.
    let mut held = app.pool.begin().await.unwrap();
    let change = sqlx::query("update jobs set from_provider = 'gmail' where id = $1");
    let change = change.bind(desk.id);
    change.execute(&mut *held).await.unwrap();
    let from = desk.at(Method::PUT, "/connection/from");
    let asked = tokio::spawn(send(from.json(&app.imap_side(SOURCE))));
    app.waiting(1).await;
    held.commit().await.unwrap();
    let refused = asked.await.unwrap().refused(400, "VALIDATION_FAILED");
    assert_eq!(refused.get("fields"), None);
}

/// A page that comes one short says that there is no older job.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_deleted_while_the_list_is_read_does_not_end_the_list() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let mut made = Vec::new();
    for _ in 0..3 {
        made.push(app.draft(&client).await);
    }
    // Only the second statement reads `folders`.
    let mut held = app.pool.begin().await.unwrap();
    let lock = "lock table folders in access exclusive mode";
    sqlx::query(lock).execute(&mut *held).await.unwrap();
    let list = client.get(format!("{}/api/v1/migrations?limit=2", app.url));
    let list = tokio::spawn(send(list));
    app.waiting(1).await;
    let gone = sqlx::query("delete from jobs where id = $1").bind(made[1]);
    gone.execute(&mut *held).await.unwrap();
    held.commit().await.unwrap();
    let list = list.await.unwrap().is(200);
    assert_eq!(list["items"].as_array().unwrap().len(), 2);
    assert_eq!(list["nextAfter"], json!(made[1]));
}

#[tokio::test(flavor = "multi_thread")]
async fn folder_lists_have_a_limit() {
    const KIB: usize = 1024;
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    let text = "Use at most 1,000 folders, with 64 KiB of names together.";
    let some = |count: usize| vec![json!(["a"]); count];
    // One folder with so many bytes of names, in two parts.
    let long = |bytes: usize| vec![json!(["b", "\u{e4}".repeat((bytes - 1) / 2)])];
    let (include, exclude) = ("includeFolders", "excludeFolders");
    for (included, excluded, wrong) in [
        (some(1000), some(1000), &[][..]),
        (some(1001), some(1), &[include]),
        (some(1), some(1001), &[exclude]),
        (some(1001), some(1001), &[exclude, include]),
        (long(32 * KIB + 1), long(32 * KIB - 1), &[]),
        (long(32 * KIB + 1), long(32 * KIB + 1), &[exclude]),
        (long(64 * KIB + 1), some(0), &[include]),
        (some(0), long(64 * KIB + 1), &[exclude]),
        (long(64 * KIB + 1), some(1), &[include]),
    ] {
        let mut scope = batch(&[pair("a@old.com", "a@new.com")]);
        scope[include] = json!(included);
        scope[exclude] = json!(excluded);
        let answer = desk.put("/scope", &scope).await;
        if wrong.is_empty() {
            answer.is(200);
            continue;
        }
        let refused = answer.names(wrong);
        for name in wrong {
            assert_eq!(refused["fields"][name], json!([text]));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ten_thousand_pairs_fit_into_json() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    let address = |n: usize, host: &str| format!("{n:0>25}@{host}.example.com");
    let pairs = (0..10_000).map(|n| pair(&address(n, "ab"), &address(n, "cd")));
    let scope = batch(&pairs.collect::<Vec<_>>());
    assert_eq!(address(1, "ab").len(), 40);
    assert!(scope.to_string().len() > MIB);
    let saved = desk.put("/scope", &scope).await.is(200);
    assert_eq!(saved["mailboxCount"], 10_000);
}

/// Every field, so that none is forgotten on its way out of the database.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_and_its_mailbox_are_shown_with_every_field() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    let mut from = app.imap_side(SOURCE);
    desk.put("/connection/from", &from).await.is(200);
    desk.put("/connection/to", &TestApp::graph_side(DEST))
        .await
        .is(200);
    desk.put("/scope", &json!({ "isBatch": false, "pairs": [] }))
        .await
        .is(200);
    desk.sql(
        "update jobs set status = 'Failed', mode = 'reconcile', run_no = 1, wizard_step = 5, include_folders = '[[\"In\"]]',
             exclude_folders = '[[\"Out\", \"2020\"]]', since = '2026-01-01Z', before = '2026-01-02Z', store_subjects = true,
             keep_secrets_until = '2026-01-03Z', error_code = 'engine:unreachable', created_at = '2026-01-04Z',
             started_at = '2026-01-05Z', finished_at = '2026-01-06Z' where id = $job;
         update connections set tested_at = '2026-01-07Z', test_ok = false, test_code = 'imap:auth-failed' where job_id = $job and side = 'from';
         update mailboxes set status = 'Failed', total = 10, migrated = 1, skipped = 2, failed = 3, msgs_per_min = 4, current_folder = '[\"In\"]',
             throttled_until = '2026-01-08Z', error_code = 'imap:auth-failed', started_at = '2026-01-09Z', finished_at = '2026-01-10Z'
             where job_id = $job;
         insert into folders (mailbox_id, source_path, native, dest_path, enumerated_run, reconciled_run, backfilled)
             select id, '[\"In\"]', 'In', '[\"In\"]', 1, 1, 1 from mailboxes where job_id = $job",
    )
    .await;
    let day = |day: u8| json!(format!("2026-01-{day:0>2}T00:00:00Z"));
    let mut shown = desk.shown().await;
    // The texts have tests of their own.
    let mut code = |place: &str| {
        let error = shown.pointer_mut(place).unwrap().take();
        error["code"].as_str().unwrap().to_owned()
    };
    assert_eq!(code("/error"), "SERVER_UNREACHABLE");
    assert_eq!(code("/connections/from/testError"), "IMAP_AUTH_FAILED");
    from["settings"]["preset"] = json!("custom");
    from["settings"]["security"] = json!("implicit");
    let mut expected = json!({
        "id": desk.id, "status": "Failed", "mode": "reconcile", "wizardStep": 5, "from": "imap", "to": "graph",
        "isBatch": false, "mailboxCount": 1, "includeFolders": [["In"]], "excludeFolders": [["Out", "2020"]],
        "since": day(1), "before": day(2), "storeSubjects": true, "keepSecretsUntil": day(3),
        "connections": {
            "from": {
                "provider": "imap", "auth": "ImapBasic", "settings": from["settings"], "hasSecret": true,
                "testedAt": day(7), "testOk": false, "testError": null,
            },
            "to": {
                "provider": "graph", "auth": "GraphAppOAuth", "settings": TestApp::graph_side(DEST)["settings"],
                "hasSecret": true, "testedAt": null, "testOk": null, "testError": null,
            },
        },
        "progress": {
            "total": 10, "migrated": 1, "skipped": 2, "failed": 3, "percent": 60.0, "msgPerMin": 4, "throttled": false,
            "reconcile": { "foldersDone": 1, "folderTotal": 1, "copied": 1, "backfilled": 1, "skipped": 1 },
        },
        "error": null, "createdAt": day(4), "startedAt": day(5), "finishedAt": day(6), "dataDeletedAt": null,
        "cancelling": false,
    });
    assert_eq!(shown, expected);

    let mut all = send(desk.at(Method::GET, "/mailboxes")).await.is(200);
    let error = all[0]["error"].take();
    assert_eq!(error["code"], "IMAP_AUTH_FAILED");
    let row = json!([{
        "id": all[0]["id"], "source": SOURCE, "dest": DEST, "status": "Failed", "total": 10, "migrated": 1, "skipped": 2,
        "failed": 3, "currentFolder": ["In"], "msgPerMin": 4, "throttledUntil": day(8), "startedAt": day(9),
        "finishedAt": day(10), "error": null, "hasSecret": false,
    }]);
    assert_eq!(all, row);

    // Its folders are gone by then, so the numbers of the reconcile would be wrong.
    desk.sql("update jobs set data_deleted_at = '2026-01-11Z' where id = $job")
        .await;
    let mut shown = desk.shown().await;
    shown["error"].take();
    shown["connections"]["from"]["testError"].take();
    expected["dataDeletedAt"] = day(11);
    expected["progress"]["reconcile"] = json!(null);
    assert_eq!(shown, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mode_is_one_of_two_words_in_small_letters() {
    let app = TestApp::start().await;
    let desk = draft(&app).await;
    let set = async |mode: &str| {
        let body = json!({ "mode": mode });
        send(desk.at(Method::PATCH, "/mode").json(&body)).await
    };
    for saved in ["reconcile", "migrate"] {
        assert_eq!(set(saved).await.is(200)["mode"], saved);
        for wrong in ["Migrate", "Reconcile", "copy", ""] {
            set(wrong).await.is(400);
            assert_eq!(desk.shown().await["mode"], saved, "{wrong}");
        }
    }
}
