//! The first admin, invites, sign-in, sessions and password resets.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::{
    collections::{BTreeMap, HashSet},
    fmt::Display,
    fs::{self, File},
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};

use emaigrator_core::{Account, RetentionSettings, Settings};
use emaigrator_engine::sweep;
use emaigrator_testkit::{Fault, database};
use futures_util::future::join_all;
use reqwest::{Client, Method, RequestBuilder, header::HeaderMap};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, ConnectOptions, PgPool};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{
    process::{Child, Command},
    task::JoinSet,
    time::{advance, pause, resume, sleep, timeout},
};
use uuid::Uuid;

use crate::{
    common::{TEST_KEY, program},
    control::{Desk, mail},
    support::{ADMIN, DEST, PASSWORD, TestApp},
};

const WRONG: &str = "not the right password";
const NEXT: &str = "another battery staple";
/// The test program is the proxy.
const PROXY: &str = "127.0.0.1/32";

fn minutes(n: i64) -> time::Duration {
    time::Duration::minutes(n)
}

struct Answer {
    status: u16,
    headers: HeaderMap,
    body: Value,
}

impl Answer {
    #[track_caller]
    fn is(self, status: u16) -> Self {
        assert_eq!(self.status, status, "{}", self.body);
        self
    }

    #[track_caller]
    fn refused(self, status: u16, code: &str) -> Self {
        let answer = self.is(status);
        assert_eq!(answer.body["code"], code, "{}", answer.body);
        assert!(!answer.headers.contains_key("set-cookie"));
        answer
    }

    /// The one `Set-Cookie`.
    #[track_caller]
    fn cookie(&self) -> &str {
        let all: Vec<_> = self.headers.get_all("set-cookie").iter().collect();
        assert_eq!(all.len(), 1, "{all:?}");
        all[0].to_str().unwrap()
    }

    /// The value of the cookie.
    #[track_caller]
    fn token(&self) -> String {
        let pair = self.cookie().split(';').next().unwrap();
        pair.split_once('=').unwrap().1.to_owned()
    }

    fn without_trace(mut self) -> Value {
        self.body.as_object_mut().unwrap().remove("traceId");
        self.body
    }
}

async fn send(request: RequestBuilder) -> Answer {
    let answer = request.send().await.unwrap();
    Answer {
        status: answer.status().as_u16(),
        headers: answer.headers().clone(),
        body: serde_json::from_slice(&answer.bytes().await.unwrap()).unwrap_or_default(),
    }
}

impl TestApp {
    async fn post(&self, client: &Client, path: &str, body: Value) -> Answer {
        let request = client.post(format!("{}/api/v1/auth/{path}", self.url));
        send(request.json(&body)).await
    }

    /// `from`: the header `X-Forwarded-For`.
    async fn sign_in(&self, from: &str, email: &str, password: &str) -> Answer {
        let request = self
            .client()
            .post(format!("{}/api/v1/auth/login", self.url))
            .header("x-forwarded-for", from)
            .json(&json!({ "email": email, "password": password }));
        send(request).await
    }

    async fn me(&self, client: &Client) -> Answer {
        send(client.get(format!("{}/api/v1/auth/me", self.url))).await
    }

    /// `/auth/me` with this header `Cookie` and nothing else.
    async fn me_with(&self, cookie: &str) -> Answer {
        let request = self.client().get(format!("{}/api/v1/auth/me", self.url));
        send(request.header("cookie", cookie)).await
    }

    async fn register(&self, code: &str, email: &str, password: &str) -> Answer {
        let body = json!({ "code": code, "email": email, "password": password });
        self.post(&self.client(), "register", body).await
    }

    fn setup_code(&self) -> &str {
        code_of(self.setup_link.as_ref().unwrap())
    }

    /// The code of a new invite.
    async fn invite(&self, admin: &Client, email: &str) -> String {
        let made = self.post(admin, "invites", json!({ "email": email })).await;
        code_of(made.is(201).body["link"].as_str().unwrap()).to_owned()
    }

    async fn people(&self, client: &Client) -> Answer {
        send(client.get(format!("{}/api/v1/people", self.url))).await
    }

    async fn set_admin(&self, client: &Client, id: impl Display, is_admin: bool) -> Answer {
        let request = client.patch(format!("{}/api/v1/people/{id}", self.url));
        send(request.json(&json!({ "isAdmin": is_admin }))).await
    }

    async fn remove(&self, client: &Client, id: impl Display) -> Answer {
        send(client.delete(format!("{}/api/v1/people/{id}", self.url))).await
    }

    /// Every account, as `email admin` or `email -`.
    async fn accounts(&self) -> Vec<String> {
        let all = "select email || case when is_admin then ' admin' else ' -' end from users order by email";
        sqlx::query_scalar(all).fetch_all(&self.pool).await.unwrap()
    }

    async fn reset(&self, code: &str, password: &str) -> Answer {
        let body = json!({ "code": code, "password": password });
        self.post(&self.client(), "reset", body).await
    }

    /// A reset code for the admin. The last one was made 2 minutes ago.
    async fn reset_code(&self) -> Option<SecretString> {
        self.sql("update one_time_codes set created_at = created_at - interval '2 minutes' where kind = 'reset'")
            .await;
        self.state
            .store
            .request_reset(&account(ADMIN))
            .await
            .unwrap()
            .map(|(_, code)| code)
    }

    async fn sql(&self, statement: &str) {
        let done = sqlx::raw_sql(AssertSqlSafe(statement.to_owned()));
        done.execute(&self.pool).await.unwrap();
    }

    async fn count(&self, table: &str) -> i64 {
        let statement = AssertSqlSafe(format!("select count(*) from {table}"));
        let count = sqlx::query_scalar(statement).fetch_one(&self.pool).await;
        count.unwrap()
    }

    /// Every counter by its key. An email address is shown as `<admin>` when it is that of the admin.
    async fn failures(&self) -> BTreeMap<String, i32> {
        let rows: Vec<(String, i32)> = sqlx::query_as(
            "select replace(key, encode(sha256($1), 'hex'), '<admin>'), failures from auth_attempts",
        )
        .bind(ADMIN.as_bytes())
        .fetch_all(&self.pool)
        .await
        .unwrap();
        rows.into_iter().collect()
    }

    /// Until so many connections wait for a lock of the database.
    pub async fn waiting(&self, connections: i64) {
        let waiting =
            "pg_stat_activity where datname = current_database() and wait_event_type = 'Lock'";
        let since = Instant::now();
        while self.count(waiting).await < connections {
            assert!(since.elapsed() < Duration::from_secs(20), "nobody waits");
            sleep(Duration::from_millis(10)).await;
        }
    }

    async fn unlock(&self, key: &str) {
        let moved = sqlx::query(
            "update auth_attempts set locked_until = now() - interval '1 second'
             where replace(key, encode(sha256($2), 'hex'), '<admin>') = $1 and locked_until > now()",
        );
        let moved = moved.bind(key).bind(ADMIN.as_bytes());
        let moved = moved.execute(&self.pool).await.unwrap();
        assert_eq!(moved.rows_affected(), 1, "{key} is not locked");
    }
}

fn account(email: &str) -> Account {
    Account::parse(email).unwrap()
}

fn code_of(link: &str) -> &str {
    link.split_once('=').unwrap().1
}

fn is_a_code(text: &str) -> bool {
    text.len() == 43
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
}

/// As long as a code, and never made.
fn made_up() -> String {
    let text = [Uuid::now_v7().simple(), Uuid::now_v7().simple()].map(|id| id.to_string());
    text.concat()[..43].to_owned()
}

fn trust_the_proxy(settings: &mut Settings) {
    settings.trusted_proxies = vec![PROXY.to_owned()];
}

async fn behind_a_proxy() -> TestApp {
    TestApp::start_with(trust_the_proxy).await
}

// Accounts

#[tokio::test(flavor = "multi_thread")]
async fn f10_two_requests_race_for_the_first_admin() {
    for _ in 0..5 {
        let app = TestApp::start().await;
        let (one, two) = tokio::join!(
            app.register(app.setup_code(), "one@example.com", PASSWORD),
            app.register(app.setup_code(), "two@example.com", PASSWORD),
        );
        let (first, second) = if one.status == 201 {
            (one, two)
        } else {
            (two, one)
        };
        assert_eq!(first.is(201).body["isAdmin"], true);
        second.refused(403, "REGISTRATION_CLOSED");
        assert_eq!(app.count("users").await, 1);
        assert_eq!(app.count("tenants").await, 1);
        assert_eq!(app.count("sessions").await, 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn f10_an_invited_person_joins_the_same_tenant() {
    let app = TestApp::start_with(|s| "http://localhost:8080".clone_into(&mut s.public_url)).await;
    let admin = app.admin().await;
    let tenant = app.me(&admin).await.is(200).body["tenantId"].clone();

    let invited = json!({ "email": " Second@Example.com " });
    let made = app.post(&admin, "invites", invited).await.is(201).body;
    let link = made["link"].as_str().unwrap();
    let code = link
        .strip_prefix("http://localhost:8080/register#invite=")
        .unwrap();
    assert!(is_a_code(code), "{link}");
    let until = OffsetDateTime::parse(made["expiresAt"].as_str().unwrap(), &Rfc3339).unwrap();
    let left = until - OffsetDateTime::now_utc();
    assert!(
        (left - time::Duration::days(7)).abs() < minutes(1),
        "{left}"
    );
    let stored: OffsetDateTime =
        sqlx::query_scalar("select expires_at from one_time_codes where kind = 'invite'")
            .fetch_one(&app.pool)
            .await
            .unwrap();
    assert!((until - stored).abs() < minutes(1), "{until} {stored}");

    let other = app.register(code, "third@example.com", PASSWORD).await;
    let other = other.refused(400, "VALIDATION_FAILED").body;
    assert_eq!(other["fields"].as_object().unwrap().len(), 1, "{other}");
    assert!(other["fields"]["email"][0].is_string(), "{other}");
    let weak = app.register(code, "second@example.com", "short").await;
    weak.refused(400, "VALIDATION_FAILED");

    let person = app.client();
    let body = json!({ "code": code, "email": "SECOND@example.com", "password": PASSWORD });
    let joined = app.post(&person, "register", body).await.is(201).body;
    assert_eq!(joined["isAdmin"], false);
    assert_eq!(joined["tenantId"], tenant);
    assert_eq!(joined["email"], "second@example.com");
    assert_eq!(app.me(&person).await.is(200).body, joined);
    let own = app.post(&person, "invites", json!({ "email": "x@example.com" }));
    own.await.refused(403, "FORBIDDEN");

    let again = app.register(code, "second@example.com", PASSWORD).await;
    again.refused(403, "REGISTRATION_CLOSED");
    for taken in ["second@example.com", ADMIN, "ADMIN@EXAMPLE.COM"] {
        let refused = app.post(&admin, "invites", json!({ "email": taken })).await;
        refused.refused(409, "EMAIL_TAKEN");
    }
    let nobody = app
        .post(&admin, "invites", json!({ "email": "nobody" }))
        .await;
    assert!(nobody.refused(400, "VALIDATION_FAILED").body["fields"]["email"][0].is_string());
    assert_eq!(app.count("one_time_codes where kind = 'invite'").await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_of_two_invites_for_the_same_address_wins() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let codes = [
        app.invite(&admin, "second@example.com").await,
        app.invite(&admin, "second@example.com").await,
    ];
    let joining = codes
        .iter()
        .map(|code| app.register(code, "second@example.com", PASSWORD));
    let mut joined = join_all(joining).await;
    joined.sort_by_key(|answer| answer.status);
    joined.pop().unwrap().refused(409, "EMAIL_TAKEN");
    joined.pop().unwrap().is(201);
    // A refusal leaves the code as it was.
    let open = "one_time_codes where kind = 'invite' and used_at is null";
    assert_eq!(app.count(open).await, 1);
    // From now on it is refused before anybody looks at the password, so nobody can have hashes made with it.
    let late = codes.map(async |code| app.register(&code, "second@example.com", "short").await);
    let mut late = join_all(late)
        .await
        .into_iter()
        .map(|answer| answer.status)
        .collect::<Vec<_>>();
    late.sort_unstable();
    assert_eq!(late, [403, 409]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_that_twenty_people_use_at_once_works_once() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let code = app.invite(&admin, "second@example.com").await;
    let joining = (0..20).map(|_| app.register(&code, "second@example.com", PASSWORD));
    let (good, bad): (Vec<_>, Vec<_>) = join_all(joining)
        .await
        .into_iter()
        .partition(|answer| answer.status == 201);
    assert_eq!(good.len(), 1);
    for answer in bad {
        answer.refused(403, "REGISTRATION_CLOSED");
    }
    assert_eq!(app.count("users").await, 2);

    let code = app.reset_code().await.unwrap();
    let new: Vec<_> = (0..20).map(|n| format!("{NEXT} {n}")).collect();
    let resetting = new.iter().map(|new| app.reset(code.expose_secret(), new));
    let answers = join_all(resetting).await;
    let good: Vec<_> = answers
        .iter()
        .zip(&new)
        .filter(|(a, _)| a.status == 204)
        .collect();
    assert_eq!(good.len(), 1);
    assert_eq!(
        answers.iter().filter(|answer| answer.status == 404).count(),
        19
    );
    app.sign_in("", ADMIN, good[0].1).await.is(200);
}

#[tokio::test(flavor = "multi_thread")]
async fn g82_registration_is_closed_after_the_first_admin() {
    let app = TestApp::start().await;
    let days = "one_time_codes where expires_at = created_at + interval '168 hours'";
    assert_eq!(app.count(days).await, 1);
    app.admin().await;
    for code in [app.setup_code(), &made_up(), "", "\0"] {
        // Without a good code nobody learns what is wrong with the rest.
        for password in [PASSWORD, "short"] {
            let refused = app.register(code, "second@example.com", password).await;
            refused.refused(403, "REGISTRATION_CLOSED");
        }
    }
    // Not even a setup code that is still good.
    app.sql("update one_time_codes set used_at = null").await;
    let late = app.register(app.setup_code(), "second@example.com", PASSWORD);
    late.await.refused(403, "REGISTRATION_CLOSED");
    assert_eq!(app.count("users").await, 1);
    assert!(app.state.store.setup_code().await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_of_another_kind_is_refused_and_stays_good() {
    let app = TestApp::start().await;
    app.reset(app.setup_code(), NEXT)
        .await
        .refused(404, "NOT_FOUND");
    let admin = app.admin().await;
    let invite = app.invite(&admin, "second@example.com").await;
    app.reset(&invite, NEXT).await.refused(404, "NOT_FOUND");
    let reset = app.reset_code().await.unwrap();
    let reset = reset.expose_secret();
    let refused = app.register(reset, ADMIN, NEXT).await;
    refused.refused(403, "REGISTRATION_CLOSED");
    // A weak password does not use the code up either.
    let weak = app.reset(reset, "password1234").await;
    let weak = weak.refused(400, "VALIDATION_FAILED").body;
    let common = "This password is on a list of common passwords. Choose another one.";
    assert_eq!(weak["fields"], json!({ "password": [common] }));

    app.register(&invite, "second@example.com", PASSWORD)
        .await
        .is(201);
    app.reset(reset, NEXT).await.is(204);
}

#[tokio::test(flavor = "multi_thread")]
async fn g75_length_and_a_common_password_list_are_the_only_rules() {
    let app = TestApp::start().await;
    let common = "This password is on a list of common passwords. Choose another one.";
    for (password, text) in [
        ("password1234", common),
        ("Password1234", common),
        ("short", "Use at least 12 characters."),
        ("ééééééééééé", "Use at least 12 characters."),
    ] {
        let refused = app.register(app.setup_code(), ADMIN, password).await;
        let refused = refused.refused(400, "VALIDATION_FAILED").body;
        assert_eq!(refused["fields"], json!({ "password": [text] }));
    }
    assert_eq!(app.count("users").await, 0);
    let admin = app.admin().await;
    for (n, password) in [
        "éééééééééééé",
        "\0\0\0\0\0\0\0\0\0\0\0\0",
        " with spaces around ",
    ]
    .iter()
    .enumerate()
    {
        let email = format!("{n}@example.com");
        let code = app.invite(&admin, &email).await;
        app.register(&code, &email, password).await.is(201);
        app.sign_in("", &email, password).await.is(200);
        let longer = format!("{password}\0");
        let refused = app.sign_in("", &email, &longer).await;
        refused.refused(401, "INVALID_CREDENTIALS");
    }
    let trimmed = app.sign_in("", "2@example.com", "with spaces around");
    trimmed.await.refused(401, "INVALID_CREDENTIALS");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_admin_joins_the_tenant_of_the_command_line() {
    let app = TestApp::start().await;
    let made = app.state.store.install_tenant().await.unwrap();
    let admin = app.admin().await;
    let me = app.me(&admin).await.is(200).body;
    assert_eq!(me["tenantId"], made.get().to_string());
    assert_eq!(app.count("tenants").await, 1);

    // Both at the same moment: the command line has the lock of `install_tenant`.
    let app = TestApp::start().await;
    let mut other = app.pool.begin().await.unwrap();
    let made = "select pg_advisory_xact_lock(4993763454845285477);
                insert into tenants (id, name) values (gen_random_uuid(), 'default')";
    sqlx::raw_sql(made).execute(&mut *other).await.unwrap();
    let done = async {
        app.waiting(1).await;
        other.commit().await.unwrap();
    };
    tokio::join!(app.admin(), done);
    assert_eq!(app.count("tenants").await, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_waits_for_the_first_admin_and_makes_no_new_code() {
    let app = TestApp::start().await;
    let mut other = app.pool.begin().await.unwrap();
    let made = "select pg_advisory_xact_lock(4993763454845285477);
                insert into tenants (id, name) values (gen_random_uuid(), 'default');
                insert into users (id, tenant_id, email, password_hash)
                select gen_random_uuid(), id, 'one@example.com', 'x' from tenants";
    sqlx::raw_sql(made).execute(&mut *other).await.unwrap();
    let done = async {
        app.waiting(1).await;
        other.commit().await.unwrap();
    };
    let (code, ()) = tokio::join!(app.state.store.setup_code(), done);
    assert!(code.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_account_and_its_first_session_are_made_together() {
    let app = TestApp::start().await;
    app.sql("alter table sessions rename to gone").await;
    let failed = app.register(app.setup_code(), ADMIN, PASSWORD).await;
    failed.refused(500, "INTERNAL");
    assert_eq!(app.count("users").await, 0);
    app.sql("alter table gone rename to sessions").await;
    app.admin().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_tenant_has_the_name_of_the_organization() {
    for (name, stored) in [
        (json!(" Example Ltd "), "Example Ltd"),
        (json!("  "), "EMaigrator"),
        (json!(null), "EMaigrator"),
    ] {
        let app = TestApp::start().await;
        let mut body = json!({ "code": app.setup_code(), "email": ADMIN, "password": PASSWORD });
        for bad in ["a\0b".to_owned(), "é".repeat(257)] {
            body["organizationName"] = json!(bad);
            let refused = app.post(&app.client(), "register", body.clone()).await;
            let refused = refused.refused(400, "VALIDATION_FAILED").body;
            assert!(
                refused["fields"]["organizationName"][0].is_string(),
                "{refused}"
            );
        }
        body["organizationName"] = name;
        app.post(&app.client(), "register", body).await.is(201);
        let found: String = sqlx::query_scalar("select name from tenants")
            .fetch_one(&app.pool)
            .await
            .unwrap();
        assert_eq!(found, stored);
    }
}

// Other people

#[tokio::test(flavor = "multi_thread")]
async fn an_admin_sees_everybody_of_the_tenant() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    app.second_tenant().await;
    let (_, second) = app.person("second@example.com", true).await;
    let (_, third) = app.person("a@example.com", false).await;
    let first = app.me(&admin).await.is(200).body["id"].clone();
    let shown = app.people(&admin).await.is(200).body;
    let mut people = shown["people"].as_array().unwrap().clone();
    assert_eq!(shown.as_object().unwrap().len(), 1);
    for person in &mut people {
        let since = person.as_object_mut().unwrap().remove("createdAt");
        let since = OffsetDateTime::parse(since.unwrap().as_str().unwrap(), &Rfc3339).unwrap();
        assert!((OffsetDateTime::now_utc() - since).abs() < minutes(5));
    }
    let expected = [
        json!({ "id": first, "email": ADMIN, "isAdmin": true }),
        json!({ "id": second, "email": "second@example.com", "isAdmin": true }),
        json!({ "id": third, "email": "a@example.com", "isAdmin": false }),
    ];
    assert_eq!(people, expected);

    app.sql(
        "insert into users (id, tenant_id, email, password_hash, created_at)
             select gen_random_uuid(), tenant_id, n || '@example.org', '-', now() + n * interval '1 second'
             from users, generate_series(1, 600) n where email = 'a@example.com'",
    )
    .await;
    let many = app.people(&admin).await.is(200).body;
    let many = many["people"].as_array().unwrap();
    assert_eq!(many.len(), 500);
    assert_eq!(
        (&many[0]["id"], &many[499]["email"]),
        (&first, &json!("497@example.org"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_admin_can_invite_until_the_right_is_taken() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let (person, id) = app.person("second@example.com", false).await;
    let invite = async || {
        let body = json!({ "email": "third@example.com" });
        app.post(&person, "invites", body).await
    };
    invite().await.refused(403, "FORBIDDEN");
    for is_admin in [true, false, false, true] {
        // The session stays, and says it at once.
        let changed = app.set_admin(&admin, id, is_admin).await.is(200).body;
        assert_eq!(app.me(&person).await.is(200).body["isAdmin"], is_admin);
        assert_eq!(changed["isAdmin"], is_admin);
        let shown = app.people(&admin).await.is(200).body;
        assert_eq!(changed, shown["people"][1]);
        if is_admin {
            invite().await.is(201);
            app.people(&person).await.is(200);
        } else {
            invite().await.refused(403, "FORBIDDEN");
            app.people(&person).await.refused(403, "FORBIDDEN");
        }
    }
    // The new admin is one like the first.
    let first = app.me(&admin).await.is(200).body["id"].clone();
    app.remove(&person, first.as_str().unwrap()).await.is(204);
    app.me(&admin).await.refused(401, "UNAUTHENTICATED");
    assert_eq!(app.accounts().await, ["second@example.com admin"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_is_no_admin_changes_nobody() {
    let app = TestApp::start().await;
    app.admin().await;
    let (person, own) = app.person("second@example.com", false).await;
    let (_, other) = app.person("third@example.com", false).await;
    let before = app.accounts().await;
    app.people(&person).await.refused(403, "FORBIDDEN");
    // Whoever it is, and also when nobody has this id: the answer does not tell.
    for id in [own.to_string(), other.to_string(), made_up()] {
        app.set_admin(&person, &id, true)
            .await
            .refused(403, "FORBIDDEN");
        app.remove(&person, &id).await.refused(403, "FORBIDDEN");
    }
    assert_eq!(app.accounts().await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_of_another_tenant_is_not_there() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let theirs = app.second_tenant().await;
    let stranger = app.me(&theirs).await.is(200).body["id"].clone();
    let before = app.accounts().await;
    let stranger = stranger.as_str().unwrap().to_owned();
    for id in [
        stranger,
        Uuid::now_v7().to_string(),
        "nope".into(),
        "%ff".into(),
    ] {
        for is_admin in [true, false] {
            let refused = app.set_admin(&admin, &id, is_admin).await;
            refused.refused(404, "NOT_FOUND");
        }
        app.remove(&admin, &id).await.refused(404, "NOT_FOUND");
    }
    assert_eq!(app.accounts().await, before);
    app.me(&theirs).await.is(200);
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_changes_their_own_account() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    // Also when somebody else is an admin.
    let (_, other) = app.person("second@example.com", true).await;
    let before = app.accounts().await;
    let own = app.me(&admin).await.is(200).body["id"].clone();
    let own = own.as_str().unwrap();
    for is_admin in [false, true] {
        let refused = app.set_admin(&admin, own, is_admin).await;
        refused.refused(409, "OWN_ACCOUNT");
    }
    app.remove(&admin, own).await.refused(409, "OWN_ACCOUNT");
    for body in [
        json!({}),
        json!({ "isAdmin": null }),
        json!({ "isAdmin": true, "x": 1 }),
    ] {
        let request = admin.patch(format!("{}/api/v1/people/{other}", app.url));
        let refused = send(request.json(&body)).await;
        refused.refused(400, "INVALID_JSON");
    }
    assert_eq!(app.accounts().await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_person_has_no_way_back_but_a_new_invite() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let email = "second@example.com";
    let codes = [
        app.invite(&admin, email).await,
        app.invite(&admin, email).await,
    ];
    let other = app.invite(&admin, "third@example.com").await;
    let (first, second) = (app.client(), app.client());
    let body = json!({ "code": codes[0], "email": email, "password": PASSWORD });
    let joined = app.post(&first, "register", body).await.is(201).body;
    let body = json!({ "email": email, "password": PASSWORD });
    app.post(&second, "login", body).await.is(200);
    let reset = app.state.store.request_reset(&account(email)).await;
    let (_, reset) = reset.unwrap().unwrap();

    app.second_tenant().await;
    app.sql(
        "insert into one_time_codes (code_hash, kind, tenant_id, email, expires_at)
             select sha256('theirs'), 'invite', id, 'second@example.com', now() + interval '1 day'
             from tenants where name = 'second'",
    )
    .await;

    let id = joined["id"].as_str().unwrap();
    let removed = app.remove(&admin, id).await.is(204);
    assert_eq!(removed.body, Value::Null);
    for session in [&first, &second] {
        app.me(session).await.refused(401, "UNAUTHENTICATED");
        let list = session.get(format!("{}/api/v1/migrations", app.url));
        send(list).await.refused(401, "UNAUTHENTICATED");
    }
    app.sign_in("", email, PASSWORD)
        .await
        .refused(401, "INVALID_CREDENTIALS");
    app.reset(reset.expose_secret(), NEXT)
        .await
        .refused(404, "NOT_FOUND");
    // The second one was never used.
    for code in &codes {
        let late = app.register(code, email, PASSWORD).await;
        late.refused(403, "REGISTRATION_CLOSED");
    }
    app.remove(&admin, id).await.refused(404, "NOT_FOUND");
    let theirs = "one_time_codes where code_hash = sha256('theirs')";
    assert_eq!(app.count(theirs).await, 1);
    app.sql("delete from tenants where name = 'second'").await;
    assert_eq!(app.accounts().await, [format!("{ADMIN} admin")]);
    assert_eq!(app.count("sessions").await, 1);

    app.me(&admin).await.is(200);
    app.register(&other, "third@example.com", PASSWORD)
        .await
        .is(201);
    let code = app.invite(&admin, email).await;
    let back = app.register(&code, email, NEXT).await.is(201).body;
    assert_eq!(back["isAdmin"], false);
    assert_ne!(back["id"], id);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_ends_the_invites_that_the_person_made() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let (maker, id) = app.person("second@example.com", true).await;
    let [early, late] = [
        app.invite(&maker, "third@example.com").await,
        app.invite(&maker, "fourth@example.com").await,
    ];
    let other = app.invite(&admin, "fifth@example.com").await;
    // Without the right to make new ones, the old ones stay.
    app.set_admin(&admin, id, false).await.is(200);
    let joined = app.register(&early, "third@example.com", PASSWORD).await;
    joined.is(201);
    app.remove(&admin, id).await.is(204);
    let refused = app.register(&late, "fourth@example.com", PASSWORD).await;
    refused.refused(403, "REGISTRATION_CLOSED");
    let joined = app.register(&other, "fifth@example.com", PASSWORD).await;
    joined.is(201);
    let accounts = [
        &format!("{ADMIN} admin"),
        "fifth@example.com -",
        "third@example.com -",
    ];
    assert_eq!(app.accounts().await, accounts);
}

/// The first person is removed meanwhile. The second one is still signed in, but no admin.
#[tokio::test(flavor = "multi_thread")]
async fn an_invite_whose_body_ends_after_the_right_is_gone_is_not_made() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let ask = "POST /api/v1/auth/invites";
    let body = r#"{"email":"x@example.com"}"#;
    let mut answers = Vec::new();
    for removes in [true, false] {
        let (_, id) = app.person(&format!("{removes}@example.com"), true).await;
        let meanwhile = async {
            if removes {
                app.remove(&admin, id).await.is(204);
            } else {
                app.set_admin(&admin, id, false).await.is(200);
            }
        };
        let (status, body) = app.late(id, ask, "application/json", body, meanwhile).await;
        answers.push((status, body["code"].clone()));
    }
    let expected = [(401, json!("UNAUTHENTICATED")), (403, json!("FORBIDDEN"))];
    assert_eq!(answers, expected);
    assert_eq!(app.count("one_time_codes where kind = 'invite'").await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_whose_body_ends_after_a_removal_does_nothing() {
    const JSON: &str = "application/json";
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let job = app.job_ready_to_scan(&admin).await;
    let desk = Desk {
        app: &app,
        client: admin.clone(),
        id: job,
    };
    mail(&app, 1..=1);
    desk.scan().await;
    let before = desk.rows().await;
    let approve = format!("POST /api/v1/migrations/{job}/approve");
    let plan = r#"{"scanNo":1,"resolutions":[]}"#;
    let scope = format!("PUT /api/v1/migrations/{job}/scope");
    let pairs = r#"{"isBatch":false,"pairs":[]}"#;
    let file = "--cut\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.csv\"\r\n\r\nno header\r\n--cut--\r\n";
    let mut answers = Vec::new();
    for (what, kind, body) in [
        (&approve, JSON, plan),
        (&scope, "multipart/form-data; boundary=cut", file),
        (&scope, JSON, pairs),
    ] {
        let (_, id) = app.person("second@example.com", false).await;
        let removal = async {
            app.remove(&admin, id).await.is(204);
        };
        let (status, body) = app.late(id, what, kind, body, removal).await;
        answers.push((status, body["code"].clone()));
    }
    let expected = (401, json!("UNAUTHENTICATED"));
    assert_eq!(answers, vec![expected; 3]);
    assert_eq!(desk.rows().await, before);
    // Without a removal it works.
    let (_, id) = app.person("second@example.com", false).await;
    let (status, _) = app.late(id, &approve, JSON, plan, async {}).await;
    assert_eq!(status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_whose_session_cannot_be_read_again_does_nothing() {
    let app = TestApp::start().await;
    app.admin().await;
    let (_, id) = app.person("second@example.com", true).await;
    let ask = "POST /api/v1/auth/invites";
    let body = r#"{"email":"third@example.com"}"#;
    let fault = app.sql("alter table sessions rename to elsewhere");
    let (status, answer) = app.late(id, ask, "application/json", body, fault).await;
    assert_eq!((status, &answer["code"]), (500, &json!("INTERNAL")));
    assert_eq!(app.count("one_time_codes where kind = 'invite'").await, 0);
}

/// Both are past the look at the session.
#[tokio::test(flavor = "multi_thread")]
async fn an_invite_that_waits_for_a_removal_is_not_made() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let (person, id) = app.person("second@example.com", true).await;
    let mut held = app.pool.begin().await.unwrap();
    let lock = "select pg_advisory_xact_lock(4993763454845285477)";
    sqlx::query(lock).execute(&mut *held).await.unwrap();
    let late = async {
        app.waiting(1).await;
        let body = json!({ "email": "third@example.com" });
        app.post(&person, "invites", body).await
    };
    let done = async {
        app.waiting(2).await;
        held.commit().await.unwrap();
    };
    let (removed, late, ()) = tokio::join!(app.remove(&admin, id), late, done);
    removed.is(204);
    late.refused(403, "FORBIDDEN");
    assert_eq!(app.count("one_time_codes where kind = 'invite'").await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_migration_that_waits_for_a_removal_is_not_made() {
    let app = TestApp::start().await;
    app.admin().await;
    let (person, id) = app.person("second@example.com", false).await;
    // What a removal does, held open.
    let mut removal = app.pool.begin().await.unwrap();
    let gone = sqlx::query("delete from users where id = $1").bind(id);
    gone.execute(&mut *removal).await.unwrap();
    let late = send(person.post(format!("{}/api/v1/migrations", app.url)));
    let done = async {
        app.waiting(1).await;
        removal.commit().await.unwrap();
    };
    let (late, ()) = tokio::join!(late, done);
    late.refused(401, "UNAUTHENTICATED");
    assert_eq!(app.count("jobs").await, 0);
}

/// The code was good when the person sent it.
#[tokio::test(flavor = "multi_thread")]
async fn a_registration_that_waits_for_a_removal_opens_no_account() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let email = "second@example.com";
    let code = app.invite(&admin, email).await;
    let id = Uuid::now_v7();
    let mut held = app.pool.begin().await.unwrap();
    let lock = "select pg_advisory_xact_lock(4993763454845285477)";
    sqlx::query(lock).execute(&mut *held).await.unwrap();
    let late = async {
        app.waiting(1).await;
        app.register(&code, email, PASSWORD).await
    };
    let done = async {
        app.waiting(2).await;
        let joined = "insert into users (id, tenant_id, email, password_hash) select $1, id, $2, '-' from tenants";
        let joined = sqlx::query(joined).bind(id).bind(email);
        joined.execute(&mut *held).await.unwrap();
        held.commit().await.unwrap();
    };
    let (removed, late, ()) = tokio::join!(app.remove(&admin, id), late, done);
    removed.is(204);
    late.refused(403, "REGISTRATION_CLOSED");
    assert_eq!(app.accounts().await, [format!("{ADMIN} admin")]);
}

/// Each round has two admins and nobody else who could be one.
#[tokio::test(flavor = "multi_thread")]
async fn two_admins_who_act_on_each_other_leave_one() {
    let app = TestApp::start().await;
    app.admin().await;
    for round in 0..40 {
        app.sql("delete from users").await;
        let (a, a_id) = app.person("a@example.com", true).await;
        let (b, b_id) = app.person("b@example.com", true).await;
        let act = async |by: &Client, on: Uuid, removes: bool| {
            if removes {
                app.remove(by, on).await
            } else {
                app.set_admin(by, on, false).await
            }
        };
        // Half of the rounds: both are past the look at the session, and wait for the same lock.
        let together = round % 2 == 0;
        let mut held = app.pool.begin().await.unwrap();
        if together {
            let lock = "select pg_advisory_xact_lock(4993763454845285477)";
            sqlx::query(lock).execute(&mut *held).await.unwrap();
        }
        let release = async {
            if together {
                app.waiting(2).await;
            }
            held.commit().await.unwrap();
        };
        let (one, two, ()) = tokio::join!(
            act(&a, b_id, round % 4 < 2),
            act(&b, a_id, round % 8 < 4),
            release
        );
        let (good, bad) = if one.status < 300 {
            (one, two)
        } else {
            (two, one)
        };
        assert!([200, 204].contains(&good.status), "{}", good.body);
        // Without the wait the session can be gone before the request comes.
        if together || bad.status != 401 {
            bad.refused(403, "FORBIDDEN");
        }
        assert_eq!(app.count("users where is_admin").await, 1, "{round}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_migrations_of_a_removed_person_go_on() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let (client, id) = app.person("second@example.com", true).await;
    let app = &app;
    let draft = app.draft(&client).await;
    let job = app.job_ready_to_scan(&client).await;
    let theirs = Desk {
        app,
        client,
        id: job,
    };
    mail(app, 1..=8);
    theirs.scan().await;
    let slow = Fault::Delay(Duration::from_millis(500));
    app.graph.fault("POST /messages", 8, slow);
    theirs.approve(&json!([])).await.is(200);
    app.remove(&admin, id).await.is(204);
    theirs.get("").await.refused(401, "UNAUTHENTICATED");
    let ours = Desk {
        client: admin,
        ..theirs
    };
    assert_eq!(ours.get("").await.is(200)["status"], "Running");
    assert!(app.graph.folder(DEST, &["Inbox"]).len() < 8);

    ours.until("Completed").await;
    assert_eq!(app.graph.folder(DEST, &["Inbox"]).len(), 8);
    let makers = "select count(*) from jobs where created_by is null";
    assert_eq!(ours.value(makers).await, "2");
    let results = ours.get("/results").await.is(200);
    assert_eq!(results["counts"]["migrated"], 8);
    for path in ["/audit", "/mailboxes", "/report?format=csv"] {
        ours.get(path).await.is(200);
    }
    let list = ours.client.get(format!("{}/api/v1/migrations", app.url));
    let list = send(list).await.is(200).body;
    assert_eq!(list["items"].as_array().unwrap().len(), 2);
    // The other one goes on from where it was.
    let draft = Desk { id: draft, ..ours };
    draft.renew("from").await.is(200);
}

// Sessions

#[tokio::test(flavor = "multi_thread")]
async fn g80_a_forged_token_never_opens_a_session() {
    let app = TestApp::start().await;
    let token = app
        .register(app.setup_code(), ADMIN, PASSWORD)
        .await
        .is(201)
        .token();
    app.me_with(&format!("emaigrator={token}")).await.is(200);

    // Three parts of base64url, as in a token that carries claims.
    let parts = [made_up(), made_up(), made_up()].join(".");
    for cookie in [
        format!("emaigrator={parts}"),
        format!("emaigrator={}", made_up()),
        "emaigrator=".to_owned(),
        format!("emaigrator.auth={parts}"),
        format!("emaigrator.auth={token}"),
    ] {
        app.me_with(&cookie).await.refused(401, "UNAUTHENTICATED");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn odd_cookies_open_nothing() {
    let app = TestApp::start().await;
    let token = app
        .register(app.setup_code(), ADMIN, PASSWORD)
        .await
        .is(201)
        .token();
    let hash: String = sqlx::query_scalar("select encode(token_hash, 'hex') from sessions")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    for cookie in [
        format!("emaigrator=\"{token}\""),
        format!("emaigrator={token}{}", "a".repeat(60_000)),
        format!("emaigrator={}", &token[..42]),
        format!("emaigrator={token}="),
        format!("Emaigrator={token}"),
        format!("__Host-emaigrator={token}"),
        format!("emaigrator={hash}"),
        "emaigrator".to_owned(),
        "emaigrator=%00%ff".to_owned(),
        // The first one counts.
        format!("emaigrator={}; emaigrator={token}", made_up()),
    ] {
        app.me_with(&cookie).await.refused(401, "UNAUTHENTICATED");
    }
    let twice = format!("a=b; emaigrator={token}; emaigrator={}", made_up());
    app.me_with(&twice).await.is(200);
}

#[tokio::test(flavor = "multi_thread")]
async fn g83_the_cookie_follows_the_public_url() {
    for (public_url, insecure, name, secure) in [
        ("https://mail.example.com", false, "__Host-emaigrator", true),
        ("http://localhost:8080", false, "emaigrator", false),
        ("http://mail.example.com", true, "emaigrator", false),
    ] {
        let app = TestApp::start_with(|settings| {
            public_url.clone_into(&mut settings.public_url);
            settings.allow_insecure_http = insecure;
        })
        .await;
        let link = format!("{public_url}/register#setup=");
        assert!(app.setup_link.as_ref().unwrap().starts_with(&link));
        let joined = app
            .register(app.setup_code(), ADMIN, PASSWORD)
            .await
            .is(201);
        let signed_in = app.sign_in("", ADMIN, PASSWORD).await.is(200);
        let cookie = format!("{name}={}", signed_in.token());
        app.me_with(&cookie).await.is(200);
        let request = app.client().post(format!("{}/api/v1/auth/logout", app.url));
        let signed_out = send(request.header("cookie", &cookie)).await.is(204);
        app.me_with(&cookie).await.refused(401, "UNAUTHENTICATED");
        for (answer, age) in [(joined, 43_200), (signed_in, 43_200), (signed_out, 0)] {
            let mut parts = answer.cookie().split("; ");
            let (sent, value) = parts.next().unwrap().split_once('=').unwrap();
            assert_eq!(sent, name);
            assert!(
                if age == 0 {
                    value.is_empty()
                } else {
                    is_a_code(value)
                },
                "{value}"
            );
            let parts: HashSet<_> = parts.map(ToOwned::to_owned).collect();
            let mut expected =
                HashSet::from(["HttpOnly", "SameSite=Strict", "Path=/"].map(String::from));
            expected.insert(format!("Max-Age={age}"));
            if secure {
                expected.insert("Secure".to_owned());
            }
            assert_eq!(parts, expected, "{public_url}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_22_a_bearer_header_is_never_a_sign_in() {
    let app = TestApp::start().await;
    let a = app.admin().await;
    let code = app.invite(&a, "b@example.com").await;
    let b = app
        .register(&code, "b@example.com", PASSWORD)
        .await
        .is(201)
        .token();
    let me = format!("{}/api/v1/auth/me", app.url);
    let alone = send(app.client().get(&me).bearer_auth(&b)).await;
    alone.refused(401, "UNAUTHENTICATED");
    let both = send(a.get(&me).bearer_auth(&b)).await.is(200);
    assert_eq!(both.body["email"], ADMIN);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_ends_after_60_idle_minutes_and_after_12_hours() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let hours: f64 = sqlx::query_scalar(
        "select (extract(epoch from expires_at - created_at) / 3600)::float8 from sessions",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert!((hours - 12.0).abs() < f64::EPSILON, "{hours}");
    let seen = async || -> f64 {
        let ago = "select extract(epoch from now() - last_seen_at)::float8 from sessions";
        sqlx::query_scalar(ago).fetch_one(&app.pool).await.unwrap()
    };

    // Written at most once a minute.
    for (ago, moves) in [(50, false), (59 * 60, true)] {
        app.sql(&format!(
            "update sessions set last_seen_at = now() - interval '{ago} seconds'"
        ))
        .await;
        app.me(&admin).await.is(200);
        assert_eq!(seen().await < 30.0, moves, "{ago}");
    }
    app.sql("update sessions set last_seen_at = now() - interval '61 minutes'")
        .await;
    app.me(&admin).await.refused(401, "UNAUTHENTICATED");
    // The refused request did not wake it up.
    app.me(&admin).await.refused(401, "UNAUTHENTICATED");
    app.sql("update sessions set last_seen_at = now(), expires_at = now() - interval '1 second'")
        .await;
    app.me(&admin).await.refused(401, "UNAUTHENTICATED");

    let body = json!({ "email": ADMIN, "password": PASSWORD });
    let client = app.client();
    app.post(&client, "login", body).await.is(200);
    app.me(&client).await.is(200);
    let out = app.post(&client, "logout", json!(null)).await.is(204);
    assert!(out.cookie().contains("Max-Age=0"), "{}", out.cookie());
    // The one that had ended is still there, until the next sweep.
    assert_eq!(app.count("sessions").await, 1);
    app.me(&client).await.refused(401, "UNAUTHENTICATED");
    app.post(&app.client(), "logout", json!(null)).await.is(204);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sweep_takes_ended_sessions_old_tries_and_old_codes() {
    let app = TestApp::start().await;
    app.admin().await;
    let rows = "
        delete from sessions; delete from one_time_codes; delete from auth_attempts;
        insert into sessions (token_hash, user_id, last_seen_at, expires_at)
        select sha256(name::bytea), users.id, now() - idle, now() + rest from users, (values
            ('hard end', interval '0', interval '-1 minute'), ('idle', '61 minutes', '1 hour'),
            ('open', '59 minutes', '1 hour'), ('held', '61 minutes', '1 hour')) t (name, idle, rest);
        insert into auth_attempts (key, window_start) values
            ('old', now() - interval '25 hours'), ('new', now() - interval '23 hours');
        insert into one_time_codes (code_hash, kind, user_id, email, used_at, expires_at)
        select sha256(name::bytea), 'reset', users.id, name, now() - used, now() + rest from users, (values
            ('used long ago', interval '25 hours', interval '1 hour'), ('ended long ago', null, '-25 hours'),
            ('used', '23 hours', '1 hour'), ('ended', null, '-23 hours'), ('open', null, '1 hour')) t (name, used, rest)";
    app.sql(rows).await;
    let left = async || -> String {
        let left = "select concat_ws(', ', (select count(*) from sessions),
            (select string_agg(key, ' ' order by key) from auth_attempts),
            (select string_agg(email, ' ' order by email) from one_time_codes))";
        sqlx::query_scalar(left).fetch_one(&app.pool).await.unwrap()
    };
    let round = async || {
        let round = sweep(&app.state.store, RetentionSettings::default());
        timeout(Duration::from_secs(30), round).await.unwrap()
    };
    // Waits for no row that somebody holds.
    let mut held = app.pool.begin().await.unwrap();
    let row = "select from sessions where token_hash = sha256('held') for update";
    sqlx::query(row).execute(&mut *held).await.unwrap();
    round().await.unwrap();
    assert_eq!(left().await, "2, new, ended open used");
    held.rollback().await.unwrap();
    round().await.unwrap();
    assert_eq!(left().await, "1, new, ended open used");

    // One part that fails does not keep the others.
    app.sql(rows).await;
    app.sql("alter table sessions rename to gone; create view sessions as select 1 as one")
        .await;
    round().await.unwrap_err();
    assert_eq!(left().await, "1, new, ended open used");
}

#[tokio::test(flavor = "multi_thread")]
async fn every_route_needs_a_session() {
    const OPEN: [(&str, &str); 8] = [
        ("post", "/api/v1/auth/register"),
        ("post", "/api/v1/auth/login"),
        ("post", "/api/v1/auth/logout"),
        ("post", "/api/v1/auth/reset-request"),
        ("post", "/api/v1/auth/reset"),
        ("get", "/health"),
        ("get", "/health/live"),
        ("get", "/openapi.json"),
    ];
    let app = TestApp::start().await;
    let document = send(app.client().get(format!("{}/openapi.json", app.url))).await;
    let mut closed = 0;
    for (path, methods) in document.is(200).body["paths"].as_object().unwrap() {
        for method in methods.as_object().unwrap().keys() {
            if OPEN.contains(&(method, path)) {
                continue;
            }
            closed += 1;
            let path = path.replace("{id}", &Uuid::now_v7().to_string());
            let method = Method::from_bytes(method.to_uppercase().as_bytes()).unwrap();
            // Without a body, and before anybody looks at it.
            let request = app.client().request(method, format!("{}{path}", app.url));
            let refused = send(request).await.refused(401, "UNAUTHENTICATED");
            assert_eq!(refused.headers["cache-control"], "no-store");
        }
    }
    assert!(closed >= 2, "{closed}");
}

// Limits

/// One thread, so that the clock can be moved.
#[tokio::test]
async fn an_answer_and_its_database_connection_are_free_after_60_seconds() {
    let app = TestApp::start_with(|settings| settings.database.max_connections = 8).await;
    let pass = async |seconds: u64| {
        pause();
        advance(Duration::from_secs(seconds)).await;
        resume();
        // Whatever was due is done before this answer.
        let live = format!("{}/health/live", app.url);
        send(app.client().get(live)).await.is(200);
    };
    let mut locked = app.pool.begin().await.unwrap();
    let lock = "lock table users in access exclusive mode";
    sqlx::query(lock).execute(&mut *locked).await.unwrap();
    let body = json!({ "email": ADMIN });
    app.post(&app.client(), "reset-request", body).await.is(202);
    let mut asking = JoinSet::new();
    for (path, body) in [
        ("me", json!(null)),
        ("invites", json!(null)),
        ("login", json!({ "email": ADMIN, "password": PASSWORD })),
        (
            "register",
            json!({ "code": "x", "email": ADMIN, "password": PASSWORD }),
        ),
        ("reset", json!({ "code": "x", "password": PASSWORD })),
    ] {
        let method = if path == "me" {
            Method::GET
        } else {
            Method::POST
        };
        let request = app
            .client()
            .request(method, format!("{}/api/v1/auth/{path}", app.url));
        asking.spawn(send(request.header("cookie", "emaigrator=x").json(&body)));
    }
    // With the task of the reset request.
    app.waiting(6).await;
    pass(59).await;
    let early = asking.try_join_next().map(|answer| answer.unwrap().body);
    assert_eq!(early, None);
    pass(1).await;
    let late = timeout(Duration::from_secs(5), asking.join_all());
    for answer in late.await.unwrap() {
        answer.refused(500, "INTERNAL");
    }

    // Each connection is asked for 5 s whether it still answers. The table is still locked, and the engine
    // listens on one of the eight.
    for _ in 0..8 {
        pass(1).await;
    }
    let places = join_all((0..7).map(|_| app.state.store.pool().acquire()));
    let places = timeout(Duration::from_secs(5), places).await.unwrap();
    assert!(places.iter().all(Result::is_ok));
}

/// For the statements of the program `now()` stands still until `later` moves it, so a slow computer does not
/// change what falls into one minute.
async fn with_a_still_clock(change: impl FnOnce(&mut Settings)) -> TestApp {
    let app = TestApp::start_with(|settings| {
        // PostgreSQL looks into `pg_catalog` first, unless it is named.
        let url = settings.database.url.expose_secret();
        let url = format!("{url}&options[search_path]=clock,public,pg_catalog");
        settings.database.url = url.into();
        change(settings);
    })
    .await;
    app.sql(
        "create schema clock; create table clock.time as select now() as at;
         create function clock.now() returns timestamptz language sql stable as 'select at from clock.time';
         alter table auth_attempts alter window_start set default clock.now()",
    )
    .await;
    app
}

async fn later(app: &TestApp, seconds: u32) {
    let later = format!("update clock.time set at = at + interval '{seconds} seconds'");
    app.sql(&later).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn g86_each_client_behind_the_proxy_has_its_own_limit() {
    let app = with_a_still_clock(trust_the_proxy).await;
    let from = async |n: usize, header: &str| {
        app.sign_in(header, &format!("{n}@example.com"), WRONG)
            .await
    };
    let limited = async |n, header, wait: &str| {
        let refused = from(n, header).await.refused(429, "RATE_LIMITED");
        assert_eq!(refused.headers["retry-after"], wait);
    };
    for n in 0..10 {
        from(n, "203.0.113.7")
            .await
            .refused(401, "INVALID_CREDENTIALS");
    }
    limited(10, "203.0.113.7", "60").await;
    limited(11, "198.51.100.9, 203.0.113.7", "60").await;
    from(12, "198.51.100.9")
        .await
        .refused(401, "INVALID_CREDENTIALS");
    // Later in the same minute, and then in the next one.
    later(&app, 59).await;
    limited(13, "203.0.113.7", "1").await;
    later(&app, 1).await;
    from(13, "203.0.113.7")
        .await
        .refused(401, "INVALID_CREDENTIALS");

    let app = with_a_still_clock(|_| {}).await;
    for n in 0..11 {
        let (from, email) = (format!("203.0.113.{n}"), format!("{n}@example.com"));
        let (status, code) = if n < 10 {
            (401, "INVALID_CREDENTIALS")
        } else {
            (429, "RATE_LIMITED")
        };
        let answer = app.sign_in(&from, &email, WRONG).await;
        answer.refused(status, code);
    }
    assert_eq!(app.failures().await["ip:127.0.0.1"], 11);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ipv6_network_counts_as_one_address() {
    let app = with_a_still_clock(trust_the_proxy).await;
    let from = async |n: usize, address: &str| {
        app.sign_in(address, &format!("{n}@example.com"), WRONG)
            .await
    };
    for n in 1..=10 {
        let answer = from(n, &format!("2001:db8:1:{n:x}::1")).await;
        answer.refused(401, "INVALID_CREDENTIALS");
    }
    from(11, "2001:db8:1:b::1")
        .await
        .refused(429, "RATE_LIMITED");
    from(12, "2001:db8:2::1")
        .await
        .refused(401, "INVALID_CREDENTIALS");
    assert_eq!(app.failures().await["ip:2001:db8:1::"], 11);
}

#[tokio::test(flavor = "multi_thread")]
async fn five_failures_lock_the_account_for_one_address() {
    let app = behind_a_proxy().await;
    app.admin().await;
    let (one, two) = ("198.51.100.1", "198.51.100.2");
    for _ in 0..5 {
        app.sign_in(one, ADMIN, WRONG)
            .await
            .refused(401, "INVALID_CREDENTIALS");
    }
    let locked = app.sign_in(one, ADMIN, PASSWORD).await;
    locked.refused(401, "INVALID_CREDENTIALS");
    let failures = app.failures().await;
    assert_eq!(failures["account:<admin>"], 5);
    assert_eq!(failures["account:<admin>:198.51.100.1"], 6);

    app.sign_in(two, ADMIN, PASSWORD).await.is(200);
    let failures = app.failures().await;
    // The success took back its own try and the failures of the account.
    let left = [
        ("account:<admin>:198.51.100.1", 6),
        ("ip:198.51.100.1", 6),
        ("ip:198.51.100.2", 0),
    ];
    assert_eq!(failures, left.map(|(key, n)| (key.to_owned(), n)).into());
    let locked = app.sign_in(one, ADMIN, PASSWORD).await;
    locked.refused(401, "INVALID_CREDENTIALS");
    let lock: f64 = sqlx::query_scalar(
        "select extract(epoch from locked_until - now())::float8 from auth_attempts where locked_until is not null",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert!((840.0..=900.0).contains(&lock), "{lock}");
    app.unlock("account:<admin>:198.51.100.1").await;
    app.sign_in(one, ADMIN, PASSWORD).await.is(200);

    // Failures count together for 15 minutes.
    for (minutes, failures) in [(14, 2), (15, 1)] {
        app.sql("delete from auth_attempts").await;
        app.sign_in(one, ADMIN, WRONG).await;
        app.sql(&format!(
            "update auth_attempts set window_start = window_start - interval '{minutes} minutes'"
        ))
        .await;
        app.sign_in(one, ADMIN, WRONG).await;
        let counted = app.failures().await;
        assert_eq!(counted["account:<admin>:198.51.100.1"], failures);
        assert_eq!(counted["account:<admin>"], failures);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn fifty_failures_lock_the_account_for_every_address() {
    let app = behind_a_proxy().await;
    app.admin().await;
    let addresses: Vec<_> = (1..=10).map(|n| format!("198.51.100.{n}")).collect();
    let mut answers = Vec::new();
    for _ in 0..5 {
        answers = join_all(addresses.iter().map(|from| app.sign_in(from, ADMIN, WRONG))).await;
        for answer in &answers {
            assert_eq!(answer.status, 401);
        }
    }
    assert_eq!(app.failures().await["account:<admin>"], 50);
    let same = [
        answers.pop().unwrap(),
        app.sign_in("203.0.113.7", "nobody@example.com", WRONG)
            .await,
        app.sign_in("198.51.100.1", ADMIN, PASSWORD).await,
        app.sign_in("203.0.113.7", ADMIN, PASSWORD).await,
    ];
    let mut bodies = Vec::new();
    for answer in same {
        let answer = answer.refused(401, "INVALID_CREDENTIALS");
        let names: Vec<_> = answer.headers.keys().map(ToString::to_string).collect();
        bodies.push((names, answer.without_trace()));
    }
    for body in &bodies {
        assert_eq!(body, &bodies[0]);
    }
    app.unlock("account:<admin>").await;
    app.sign_in("203.0.113.7", ADMIN, PASSWORD).await.is(200);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_refusal_takes_as_long_as_a_wrong_password() {
    let app = TestApp::start().await;
    app.admin().await;
    let lock = |key: &str| {
        format!(
            "insert into auth_attempts select 'account:' || encode(sha256('{ADMIN}'), 'hex') || '{key}',
             now(), 50, now() + interval '15 minutes'"
        )
    };
    let (pair, whole) = (lock(":127.0.0.1"), lock(""));
    let mut fastest = [Duration::MAX; 4];
    for _ in 0..4 {
        for (fastest, (before, email, password)) in fastest.iter_mut().zip([
            ("", ADMIN, WRONG),
            ("", "nobody@example.com", WRONG),
            (&pair, ADMIN, PASSWORD),
            (&whole, ADMIN, PASSWORD),
        ]) {
            app.sql(&format!("delete from auth_attempts; {before}"))
                .await;
            let since = Instant::now();
            let refused = app.sign_in("", email, password).await;
            *fastest = since.elapsed().min(*fastest);
            refused.refused(401, "INVALID_CREDENTIALS");
        }
    }
    // Far apart without a hash, and close enough on a busy computer. The real numbers are nearly the same.
    let slow = fastest.iter().all(|time| *time * 4 > fastest[0]);
    assert!(slow, "{fastest:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn tries_that_arrive_together_are_all_counted() {
    let app = behind_a_proxy().await;
    app.admin().await;
    let from = "198.51.100.1";
    let tries = (0..20).map(|_| app.sign_in(from, ADMIN, WRONG));
    let limited = join_all(tries)
        .await
        .iter()
        .filter(|answer| answer.status == 429)
        .count();
    assert_eq!(limited, 10);
    let expected = [
        ("ip:198.51.100.1", 20),
        ("account:<admin>:198.51.100.1", 10),
        ("account:<admin>", 5),
    ];
    let expected: BTreeMap<_, _> = expected.map(|(key, n)| (key.to_owned(), n)).into();
    assert_eq!(app.failures().await, expected);

    let addresses: Vec<_> = (1..=20).map(|n| format!("203.0.113.{n}")).collect();
    let tries = addresses.iter().map(|from| app.sign_in(from, ADMIN, WRONG));
    for answer in join_all(tries).await {
        answer.refused(401, "INVALID_CREDENTIALS");
    }
    assert_eq!(app.failures().await["account:<admin>"], 25);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_address_that_can_exist_is_looked_up() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    for email in ["  Admin@Example.COM ", "ADMIN@EXAMPLE.COM"] {
        app.sign_in("", email, PASSWORD).await.is(200);
    }
    // These are other letters, and never those of the admin.
    for email in [
        "ädmin@example.com",
        "admın@example.com",
        "admin@example.com.",
        "admin@example.\u{212a}om",
    ] {
        let refused = app.sign_in("", email, PASSWORD).await;
        refused.refused(401, "INVALID_CREDENTIALS");
    }
    let long = format!("{}@example.com", "a".repeat(16_000));
    for email in [
        "",
        "admin",
        "a@b@c",
        "ad min@example.com",
        "admin\0@example.com",
        &long,
    ] {
        let refused = app.sign_in("", email, PASSWORD).await;
        let refused = refused.refused(400, "VALIDATION_FAILED").body;
        assert!(refused["fields"]["email"][0].is_string(), "{refused}");
    }
    let long = "a".repeat(16_000);
    let code = app.invite(&admin, "É@example.com").await;
    app.register(&code, "É@EXAMPLE.com", &long).await.is(201);
    app.sql("delete from auth_attempts").await;
    app.sign_in("", "É@example.com", &long).await.is(200);
    let other = app.sign_in("", "é@example.com", &long).await;
    other.refused(401, "INVALID_CREDENTIALS");
    let shorter = app.sign_in("", "É@example.com", &long[1..]).await;
    shorter.refused(401, "INVALID_CREDENTIALS");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_session_a_body_has_16_kib_at_most() {
    let app = TestApp::start().await;
    let (nobody, admin) = (app.client(), app.admin().await);
    let post = async |client: &Client, path: &str, length: usize| {
        let request = client.post(format!("{}/api/v1/auth/{path}", app.url));
        let request = request.header("content-type", "application/json");
        send(request.body(format!("{:length$}", "{}"))).await
    };
    for path in ["register", "login", "reset-request", "reset"] {
        post(&nobody, path, 16_384).await.is(400);
        let over = post(&nobody, path, 16_385).await;
        over.refused(413, "TOO_LARGE");
    }
    let over = app.sign_in("", ADMIN, &"a".repeat(20_000)).await;
    over.refused(413, "TOO_LARGE");
    // Refused before anybody reads the body.
    let refused = post(&nobody, "invites", 16_385).await;
    refused.refused(401, "UNAUTHENTICATED");
    post(&admin, "invites", 16_385).await.is(400);
}

// Reset

#[tokio::test(flavor = "multi_thread")]
async fn o22_a_reset_link_works_once_and_ends_every_session() {
    let app = TestApp::start().await;
    let sessions = [app.admin().await, app.client()];
    let body = json!({ "email": ADMIN, "password": PASSWORD });
    app.post(&sessions[1], "login", body).await.is(200);
    for _ in 0..5 {
        app.sign_in("", ADMIN, WRONG)
            .await
            .refused(401, "INVALID_CREDENTIALS");
    }
    app.sign_in("", ADMIN, PASSWORD)
        .await
        .refused(401, "INVALID_CREDENTIALS");

    for email in [ADMIN, "nobody@example.com"] {
        let asked = app
            .post(&app.client(), "reset-request", json!({ "email": email }))
            .await;
        assert_eq!(asked.is(202).body, Value::Null);
    }
    let since = Instant::now();
    while app.count("one_time_codes where kind = 'reset'").await == 0 {
        assert!(since.elapsed() < Duration::from_secs(5), "no code was made");
        sleep(Duration::from_millis(20)).await;
    }
    let code = app.reset_code().await.unwrap();
    let minutes: f64 = sqlx::query_scalar(
        "select (extract(epoch from max(expires_at) - now()) / 60)::float8 from one_time_codes where kind = 'reset'",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert!((59.0..=60.0).contains(&minutes), "{minutes}");
    let old = app.reset_code().await.unwrap();
    let is_old = "update one_time_codes set created_at = now() - interval '61 minutes',
                  expires_at = now() - interval '1 minute' where code_hash = sha256($1)";
    let moved = sqlx::query(is_old).bind(old.expose_secret().as_bytes());
    assert_eq!(moved.execute(&app.pool).await.unwrap().rows_affected(), 1);
    app.reset(old.expose_secret(), NEXT)
        .await
        .refused(404, "NOT_FOUND");

    // Somebody else, with a session, a lock and two open codes.
    let (second, third) = ("second@example.com", "third@example.com");
    let [join, invite] = [second, third].map(async |email| app.invite(&sessions[0], email).await);
    let (join, invite) = (join.await, invite.await);
    let other = app.client();
    let body = json!({ "code": join, "email": second, "password": PASSWORD });
    app.post(&other, "register", body).await.is(201);
    let own = app.state.store.request_reset(&account(second)).await;
    let (_, own) = own.unwrap().unwrap();
    app.sql("insert into auth_attempts values ('account:other', now(), 5, now() + interval '15 minutes')")
        .await;

    app.reset(code.expose_secret(), NEXT).await.is(204);
    let left = app.failures().await;
    assert_eq!(
        left.keys().collect::<Vec<_>>(),
        ["account:other", "ip:127.0.0.1"]
    );
    for session in sessions {
        app.me(&session).await.refused(401, "UNAUTHENTICATED");
    }
    app.me(&other).await.is(200);
    app.reset(own.expose_secret(), NEXT).await.is(204);
    app.register(&invite, third, PASSWORD).await.is(201);
    app.sql("delete from auth_attempts").await;
    app.sign_in("", ADMIN, PASSWORD)
        .await
        .refused(401, "INVALID_CREDENTIALS");
    app.sign_in("", ADMIN, NEXT).await.is(200);
    for code in [code.expose_secret(), &made_up(), ""] {
        app.reset(code, NEXT).await.refused(404, "NOT_FOUND");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_that_a_reset_overtakes_opens_no_session() {
    let app = TestApp::start().await;
    app.admin().await;
    let hash = async || -> String {
        let hash = "select password_hash from users";
        sqlx::query_scalar(hash).fetch_one(&app.pool).await.unwrap()
    };
    let old = hash().await;
    let code = app.reset_code().await.unwrap();
    let new = NEXT.to_owned().into();
    app.state.store.reset_password(&code, &new).await.unwrap();
    let user: Uuid = sqlx::query_scalar("select id from users")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    for (hash, rows) in [(old, 0), (hash().await, 1)] {
        let opened = sqlx::query(include_str!("../../../engine/src/sql/new_session.sql"))
            .bind(vec![7_u8; 32])
            .bind(user)
            .bind(hash);
        let opened = opened.fetch_all(&app.pool).await.unwrap();
        assert_eq!(opened.len(), rows);
        assert_eq!(app.count("sessions").await, i64::try_from(rows).unwrap());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_waits_for_a_reset_that_is_still_open() {
    let app = TestApp::start().await;
    app.admin().await;
    // What a reset does, held open.
    let mut reset = app.pool.begin().await.unwrap();
    let done =
        "select from users for update; update users set password_hash = 'x'; delete from sessions";
    sqlx::raw_sql(done).execute(&mut *reset).await.unwrap();
    let done = async {
        app.waiting(1).await;
        reset.commit().await.unwrap();
    };
    let (answer, ()) = tokio::join!(app.sign_in("", ADMIN, PASSWORD), done);
    assert_eq!(app.count("sessions").await, 0);
    answer.refused(401, "INVALID_CREDENTIALS");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_locked_user_holds_up_a_reset_but_neither_its_code_nor_an_answer() {
    let app = TestApp::start().await;
    app.admin().await;
    let code = app.reset_code().await.unwrap();
    let mut held = app.pool.begin().await.unwrap();
    let row = "select from users for update";
    sqlx::query(row).execute(&mut *held).await.unwrap();
    // The answer does not wait for the work, so its time says nothing about the account.
    let body = json!({ "email": ADMIN });
    let asked = app.client();
    let asked = timeout(
        Duration::from_secs(5),
        app.post(&asked, "reset-request", body),
    );
    asked.await.unwrap().is(202);
    let done = async {
        app.waiting(2).await;
        // The user comes first, or else two codes of one user could wait for each other.
        app.sql("select from one_time_codes for update nowait")
            .await;
        held.commit().await.unwrap();
    };
    let (reset, ()) = tokio::join!(app.reset(code.expose_secret(), NEXT), done);
    reset.is(204);
}

#[tokio::test(flavor = "multi_thread")]
async fn no_session_of_the_old_password_outlives_a_reset() {
    let app = behind_a_proxy().await;
    app.admin().await;
    let code = app.reset_code().await.unwrap();
    let addresses: Vec<_> = (1..=20).map(|n| format!("198.51.100.{n}")).collect();
    let signing_in = addresses
        .iter()
        .map(|from| app.sign_in(from, ADMIN, PASSWORD));
    let resetting = app.reset(code.expose_secret(), NEXT);
    let (answers, reset) = tokio::join!(join_all(signing_in), resetting);
    reset.is(204);
    assert_eq!(app.count("sessions").await, 0);
    for answer in answers {
        if answer.status == 200 {
            let cookie = format!("emaigrator={}", answer.token());
            app.me_with(&cookie).await.refused(401, "UNAUTHENTICATED");
        } else {
            answer.refused(401, "INVALID_CREDENTIALS");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reset_codes_are_few_and_end_together() {
    let app = TestApp::start().await;
    app.admin().await;
    let email = account("ADMIN@example.com");
    // Held until several of them wait, so that they really meet.
    let mut held = app.pool.begin().await.unwrap();
    let user = sqlx::query("select id from users for update");
    user.execute(&mut *held).await.unwrap();
    let asking = join_all((0..20).map(|_| app.state.store.request_reset(&email)));
    let done = async {
        app.waiting(3).await;
        held.commit().await.unwrap();
    };
    let (made, ()) = tokio::join!(asking, done);
    let made = made.into_iter().filter_map(Result::unwrap);
    let mut codes: Vec<_> = made.map(|(_, code)| code).collect();
    assert_eq!(codes.len(), 1);
    for _ in 0..2 {
        codes.push(app.reset_code().await.unwrap());
    }
    assert!(app.reset_code().await.is_none());
    app.reset(codes[0].expose_secret(), NEXT).await.is(204);
    for code in &codes[1..] {
        app.reset(code.expose_secret(), NEXT)
            .await
            .refused(404, "NOT_FOUND");
    }
    let nobody = account("nobody@example.com");
    assert!(
        app.state
            .store
            .request_reset(&nobody)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forgotten_reset_code_makes_room_for_the_next_one() {
    let app = TestApp::start().await;
    app.admin().await;
    let (good, lost) = (app.reset_code().await.unwrap(), app.reset_code().await);
    let (store, lost) = (&app.state.store, lost.unwrap());
    let ask = async || store.request_reset(&account(ADMIN)).await.unwrap();
    assert!(ask().await.is_none());
    store.forget_reset(&lost).await.unwrap();
    app.reset(lost.expose_secret(), NEXT)
        .await
        .refused(404, "NOT_FOUND");
    // The minute counts from the one before, which was made 2 minutes ago.
    assert!(ask().await.is_some());
    app.reset(good.expose_secret(), NEXT).await.is(204);
}

#[tokio::test(flavor = "multi_thread")]
async fn reset_requests_count_for_the_address() {
    let app = TestApp::start().await;
    let ask = async |n: usize| {
        let body = json!({ "email": format!("{n}@example.com") });
        app.post(&app.client(), "reset-request", body).await
    };
    // A text that is no address counts too.
    let bad = json!({ "email": "nobody" });
    let bad = app.post(&app.client(), "reset-request", bad).await;
    bad.refused(400, "VALIDATION_FAILED");
    for n in 1..10 {
        ask(n).await.is(202);
    }
    let limited = ask(10).await.refused(429, "RATE_LIMITED");
    let wait: u64 = limited.headers["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=60).contains(&wait), "{wait}");
    let sign_in = app.sign_in("", "a@example.com", WRONG).await;
    sign_in.refused(429, "RATE_LIMITED");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_code_or_token_is_in_the_database() {
    let app = TestApp::start().await;
    let mut secrets = vec![app.setup_code().to_owned()];
    let first = app
        .register(app.setup_code(), ADMIN, PASSWORD)
        .await
        .is(201);
    let admin = app.client();
    let body = json!({ "email": ADMIN, "password": PASSWORD });
    secrets.push(app.post(&admin, "login", body).await.is(200).token());
    secrets.extend([first.token(), PASSWORD.to_owned()]);
    secrets.push(app.invite(&admin, "second@example.com").await);
    secrets.push(app.reset_code().await.unwrap().expose_secret().to_owned());
    for table in ["users", "sessions", "one_time_codes", "auth_attempts"] {
        assert!(app.count(table).await > 0, "{table}");
        let rows = AssertSqlSafe(format!("select t::text from {table} t"));
        let rows: Vec<String> = sqlx::query_scalar(rows).fetch_all(&app.pool).await.unwrap();
        for secret in &secrets {
            let hex = secret
                .bytes()
                .fold(String::new(), |hex, byte| format!("{hex}{byte:02x}"));
            for row in &rows {
                assert!(
                    !row.contains(secret) && !row.contains(&hex),
                    "{table}: {row}"
                );
            }
        }
    }
}

// The program

/// The real program. It stops when the test ends.
pub struct Server {
    child: Child,
    log: PathBuf,
    pub url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.log);
    }
}

impl Server {
    pub async fn start(pool: &PgPool, env: &[(&str, &str)]) -> Self {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = free.local_addr().unwrap().to_string();
        drop(free);
        let log = std::env::temp_dir().join(format!("emaigrator-people-{}", Uuid::now_v7()));
        let child = Command::new(env!("CARGO_BIN_EXE_emaigrator"))
            .args(["serve", "--verbose"])
            .env_clear()
            .env("EMAIGRATOR_LISTEN", &address)
            .env(
                "EMAIGRATOR_DATABASE__URL",
                pool.connect_options().to_url_lossy().as_str(),
            )
            .env("EMAIGRATOR_SECRETS__MASTER_KEY", TEST_KEY)
            .envs(env.iter().copied())
            .stderr(File::create(&log).unwrap())
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let server = Self {
            child,
            log,
            url: format!("http://{address}"),
        };
        let since = Instant::now();
        let client = Client::builder().no_proxy().build().unwrap();
        let well = format!("{}/health", server.url);
        while !client
            .get(&well)
            .send()
            .await
            .is_ok_and(|answer| answer.status() == 200)
        {
            assert!(
                since.elapsed() < Duration::from_secs(20),
                "{}",
                server.text()
            );
            sleep(Duration::from_millis(50)).await;
        }
        server
    }

    /// Everything on standard error so far.
    pub fn text(&self) -> String {
        fs::read_to_string(&self.log).unwrap()
    }

    fn lines(&self, start: &str) -> Vec<String> {
        let text = self.text();
        text.lines()
            .filter(|line| line.starts_with(start))
            .map(ToOwned::to_owned)
            .collect()
    }

    async fn post(&self, path: &str, body: Value) -> Answer {
        let client = Client::builder().no_proxy().build().unwrap();
        send(
            client
                .post(format!("{}/api/v1/auth/{path}", self.url))
                .json(&body),
        )
        .await
    }

    async fn stop(mut self) {
        self.child.kill().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_setup_link_is_one_line_on_standard_error() {
    let pool = database().await;
    let env = [("EMAIGRATOR_PUBLIC_URL", "http://localhost:8080")];
    let mut codes = Vec::new();
    let mut register = json!({ "email": ADMIN, "password": PASSWORD });
    let server = Server::start(&pool, &env).await;
    let second = Server::start(&pool, &env).await;
    for server in [&server, &second] {
        let lines = server.lines("Setup link: ");
        assert_eq!(lines.len(), 1, "{lines:?}");
        let code = lines[0].strip_prefix("Setup link: http://localhost:8080/register#setup=");
        assert!(code.is_some_and(is_a_code), "{lines:?}");
        let text = server.text();
        assert_eq!(text.matches("setup=").count(), 1);
        // A long migration must not look like a server that does nothing.
        let (before, _) = text.split_once("The server listens on").unwrap();
        assert!(before.contains("brought up to date"), "{text}");
        assert!(
            text.contains(". Open it at http://localhost:8080"),
            "{text}"
        );
        codes.push(code.unwrap().to_owned());
    }
    assert_ne!(codes[0], codes[1]);
    server.stop().await;
    register["code"] = json!(codes[0]);
    let refused = second.post("register", register.clone()).await;
    refused.refused(403, "REGISTRATION_CLOSED");
    register["code"] = json!(codes[1]);
    second.post("register", register).await.is(201);
    second.stop().await;

    let third = Server::start(&pool, &env).await;
    assert!(!third.text().contains("Setup link"), "{}", third.text());
}

#[tokio::test(flavor = "multi_thread")]
async fn each_change_of_a_person_is_one_line_with_ids_only() {
    let mut app = TestApp::start().await;
    let admin = app.admin().await;
    let own = app.me(&admin).await.is(200).body["id"].clone();
    let (_, id) = app.person("second@example.com", false).await;
    let server = Server::start(&app.pool, &[]).await;
    app.url.clone_from(&server.url);
    let sign_in = json!({ "email": ADMIN, "password": PASSWORD });
    app.post(&admin, "login", sign_in).await.is(200);
    app.set_admin(&admin, id, true).await.is(200);
    app.set_admin(&admin, id, false).await.is(200);
    app.remove(&admin, id).await.is(204);
    // These change nothing.
    app.remove(&admin, id).await.refused(404, "NOT_FOUND");
    let own = own.as_str().unwrap();
    app.remove(&admin, own).await.refused(409, "OWN_ACCOUNT");
    let log = server.text();
    let lines: Vec<_> = log
        .lines()
        .filter(|line| line.contains(&id.to_string()))
        .collect();
    let expected = [
        "a person is an admin now",
        "a person is no longer an admin",
        "a person was removed",
    ];
    assert_eq!(lines.len(), 3, "{log}");
    for (line, text) in lines.iter().zip(expected) {
        assert!(line.contains(" INFO ") && line.contains(text), "{line}");
        assert!(line.contains(&format!("by={own}")), "{line}");
    }
    assert!(!log.contains("example.com"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_insecure_address_gives_a_warning() {
    let pool = database().await;
    let public_url = ("EMAIGRATOR_PUBLIC_URL", "http://mail.example.com");
    let env = [public_url, ("EMAIGRATOR_ALLOW_INSECURE_HTTP", "true")];
    let server = Server::start(&pool, &env).await;
    let text = server.text();
    let lines: Vec<_> = text
        .lines()
        .filter(|line| line.contains("allow_insecure_http"))
        .collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert!(lines[0].contains("WARN"), "{text}");
    server.stop().await;

    let server = Server::start(&pool, &[]).await;
    assert!(
        !server.text().contains("allow_insecure_http"),
        "{}",
        server.text()
    );
}

#[test]
fn a_bad_proxy_list_stops_the_start() {
    for (list, at) in [("10.0.0.0/8,proxy", 1), ("10.0.0.1", 0), ("10.0.0.0/33", 0)] {
        let env = [
            ("EMAIGRATOR_LISTEN", "127.0.0.1:0"),
            ("EMAIGRATOR_DATABASE__URL", "postgres://localhost/none"),
            ("EMAIGRATOR_SECRETS__MASTER_KEY", TEST_KEY),
            ("EMAIGRATOR_TRUSTED_PROXIES", list),
        ];
        let ended = program(&std::env::temp_dir(), &["serve"], &env).exits(7);
        let expected = format!(
            "ERROR: trusted_proxies[{at}]: must be a network such as 10.0.0.0/8 or 10.0.0.1/32\n"
        );
        assert_eq!(ended.err, expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_private_is_in_the_log() {
    let pool = database().await;
    let server = Server::start(&pool, &[]).await;
    let setup = code_of(&server.lines("Setup link: ")[0]).to_owned();
    let body = json!({ "code": setup, "email": ADMIN, "password": PASSWORD, "organizationName": "Hunter Ltd" });
    let token = server.post("register", body.clone()).await.is(201).token();
    server
        .post("register", body)
        .await
        .refused(403, "REGISTRATION_CLOSED");
    for (email, password) in [
        (ADMIN, WRONG),
        ("nobody@example.com", WRONG),
        (ADMIN, PASSWORD),
    ] {
        server
            .post("login", json!({ "email": email, "password": password }))
            .await;
    }
    server
        .post("reset-request", json!({ "email": ADMIN }))
        .await
        .is(202);
    let since = Instant::now();
    while server.lines("Reset link: ").is_empty() {
        assert!(since.elapsed() < Duration::from_secs(10), "no reset link");
        sleep(Duration::from_millis(20)).await;
    }
    let link = server.lines("Reset link: ").remove(0);
    let reset = link
        .strip_prefix("Reset link: http://localhost:8080/reset#code=")
        .unwrap();
    assert!(is_a_code(reset), "{link}");
    // Errors of the database, too: the text of one can hold a whole row.
    let broken = "alter table users add constraint c check (password_hash = 'x') not valid;
                  alter table sessions rename to gone";
    sqlx::raw_sql(broken).execute(&pool).await.unwrap();
    let failed = server
        .post("reset", json!({ "code": reset, "password": NEXT }))
        .await;
    failed.refused(500, "INTERNAL");
    let me = Client::builder().no_proxy().build().unwrap();
    let me = me.get(format!("{}/api/v1/auth/me", server.url));
    let me = send(me.header("cookie", format!("emaigrator={token}"))).await;
    me.refused(500, "INTERNAL");

    let text = server.text();
    assert!(text.matches("a request failed").count() >= 2, "{text}");
    let log: Vec<_> = text
        .lines()
        .filter(|line| !line.starts_with("Setup link: ") && !line.starts_with("Reset link: "))
        .collect();
    let log = log.join("\n");
    for private in [
        &setup, &token, reset, ADMIN, "nobody", PASSWORD, WRONG, NEXT, "Hunter", "argon2id",
    ] {
        assert!(!log.contains(private), "{private}: {log}");
    }
}
