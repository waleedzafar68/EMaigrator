//! The live stream, read as a browser reads it.
//!
//! Most changes are made by SQL, and nobody rings. Then only the look at the rows every 5 s finds them.
#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test helpers, not reached by the allow-…-in-tests settings"
)]

use std::time::{Duration, Instant};

use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use emaigrator::commands::serve::serve;
use emaigrator_core::{Access, Account};
use emaigrator_server::router;
use futures_util::{FutureExt, StreamExt, future::join_all};
use hyper::service::Service;
use hyper_util::service::TowerToHyperService;
use reqwest::{Client, Method, Response, header};
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool, postgres::PgConnectOptions};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::support::{ADMIN, SOURCE, TestApp};

/// Longer than any computer needs. The limits of the contract are in `in_time`.
const LONG: Duration = Duration::from_secs(60);
const RING: &str = "select pg_notify('em_events', '')";

/// The body of a stream, piece by piece.
struct Stream {
    answer: Response,
    bytes: Vec<u8>,
}

impl Stream {
    /// What stands before the next empty line. `None`: the body has ended, well or not.
    async fn piece(&mut self) -> Option<String> {
        loop {
            if let Some(end) = self.bytes.windows(2).position(|pair| pair == b"\n\n") {
                let piece = self.bytes.drain(..end + 2).take(end).collect();
                return Some(String::from_utf8(piece).unwrap());
            }
            let more = timeout(LONG, self.answer.chunk()).await;
            self.bytes.extend(more.expect("a silent stream").ok()??);
        }
    }

    /// The next event with its data. Comments are left out.
    async fn next(&mut self) -> Option<(String, Value)> {
        let next = timeout(LONG, self.event()).await;
        next.expect("nothing but comments")
    }

    async fn event(&mut self) -> Option<(String, Value)> {
        loop {
            let piece = self.piece().await?;
            if piece.starts_with(':') {
                continue;
            }
            let (name, data) = piece.split_once('\n').unwrap();
            let name = name.strip_prefix("event: ").unwrap().to_owned();
            let data = serde_json::from_str(data.strip_prefix("data: ").unwrap());
            return Some((name, data.unwrap()));
        }
    }

    /// The data of the next event, which has to have this name.
    async fn data(&mut self, name: &str) -> Value {
        let (found, data) = self.next().await.expect("the stream has ended");
        assert_eq!(found, name, "{data}");
        data
    }

    /// The next `status`, whatever comes before it.
    async fn status(&mut self) -> Value {
        loop {
            let (name, data) = self.next().await.expect("the stream has ended");
            if name == "status" {
                return data["status"].clone();
            }
        }
    }

    /// Nothing but comments for so long.
    async fn is_quiet(&mut self, seconds: u64) {
        let next = timeout(Duration::from_secs(seconds), self.next()).await;
        assert!(next.is_err(), "{next:?}");
    }
}

/// Does it again when it took too long: a busy computer misses a limit now and then, a broken rule each time.
async fn in_time(seconds: u64, mut attempt: impl AsyncFnMut(i32)) {
    let mut took = Vec::new();
    for n in 1..=4 {
        let since = Instant::now();
        attempt(n).await;
        took.push(since.elapsed());
        if since.elapsed() <= Duration::from_secs(seconds) {
            return;
        }
    }
    panic!("never within {seconds} s: {took:?}");
}

impl TestApp {
    async fn stream_answer(&self, client: &Client, query: &str) -> Response {
        let request = client.get(format!("{}/api/v1/events{query}", self.url));
        timeout(LONG, request.send()).await.unwrap().unwrap()
    }

    async fn stream(&self, client: &Client, query: &str) -> Stream {
        let answer = self.stream_answer(client, query).await;
        assert_eq!(answer.status(), 200, "{query}");
        let bytes = Vec::new();
        Stream { answer, bytes }
    }

    /// 404 as JSON, and no stream.
    async fn no_stream(&self, client: &Client, query: &str) {
        let answer = self.stream_answer(client, query).await;
        assert_eq!(answer.status(), 404, "{query}");
        let body: Value = answer.json().await.unwrap();
        assert_eq!(body["code"], "NOT_FOUND", "{query}");
    }

    /// One transaction.
    async fn change(&self, statements: &str) {
        run(&self.pool, statements).await;
    }

    async fn read(&self, client: &Client, path: &str) -> Value {
        let request = client.get(format!("{}/api/v1/migrations{path}", self.url));
        let answer = timeout(LONG, request.send()).await.unwrap().unwrap();
        assert_eq!(answer.status(), 200, "{path}");
        answer.json().await.unwrap()
    }

    /// An action of 05.4.
    async fn press(&self, client: &Client, job: Uuid, action: &str) {
        let request = client.post(format!("{}/api/v1/migrations/{job}/{action}", self.url));
        let answer = request.send().await.unwrap();
        assert!(answer.status().is_success(), "{action}");
    }

    /// A second session of the admin, as a browser of its own. Gives the token too.
    async fn colleague(&self) -> (Client, String) {
        let token = Uuid::now_v7().to_string();
        self.change(&format!(
            "insert into sessions (token_hash, user_id, expires_at)
                 select sha256('{token}'), id, now() + interval '1 hour' from users where email = 'admin@example.com'"
        ))
        .await;
        let cookie = format!("emaigrator={token}").parse().unwrap();
        let headers = header::HeaderMap::from_iter([(header::COOKIE, cookie)]);
        let client = Client::builder().no_proxy().default_headers(headers);
        (client.build().unwrap(), token)
    }

    /// A run with so many mailboxes, each with 0 of 10. No worker knows of it.
    async fn run_of(&self, client: &Client, mailboxes: usize) -> (Uuid, Vec<Uuid>) {
        let job = self.draft(client).await;
        let ids: Vec<_> = (0..mailboxes).map(|_| Uuid::now_v7()).collect();
        let list: Vec<_> = ids.iter().map(|id| format!("'{id}'::uuid")).collect();
        self.change(&format!(
            "insert into mailboxes (id, job_id, position, source_account, dest_account, status, total)
                 select id, '{job}', n, n || '@source.com', n || '@dest.com', 'Running', 10
                 from unnest(array[{}]::uuid[]) with ordinality t(id, n);
             update jobs set status = 'Running', run_no = 1, is_batch = true, started_at = now() where id = '{job}'",
            list.join(",")
        ))
        .await;
        (job, ids)
    }

    /// A run with 5 of 10 in its first mailbox and 0 of 10 in its second one.
    async fn two(&self, client: &Client) -> (Uuid, Uuid, Uuid) {
        let (job, ids) = self.run_of(client, 2).await;
        self.change(&copied(ids[0], 5)).await;
        (job, ids[0], ids[1])
    }
}

async fn run(pool: &PgPool, statements: &str) {
    let done = sqlx::raw_sql(AssertSqlSafe(statements.to_owned()));
    done.execute(pool).await.unwrap();
}

fn copied(mailbox: Uuid, migrated: i32) -> String {
    format!("update mailboxes set migrated = {migrated} where id = '{mailbox}';")
}

fn only(job: Uuid) -> String {
    format!("?migrationId={job}")
}

/// `migrated` and `total` of the job in this event.
fn of_job(event: &Value) -> [i64; 2] {
    ["migrated", "total"].map(|key| event["progress"][key].as_i64().unwrap())
}

/// The id, `migrated` and `total` of the mailbox in this event.
fn of_mailbox(event: &Value) -> (Uuid, [i64; 2]) {
    let mailbox = &event["mailbox"];
    let counts = ["migrated", "total"].map(|key| mailbox[key].as_i64().unwrap());
    (mailbox["id"].as_str().unwrap().parse().unwrap(), counts)
}

#[tokio::test(flavor = "multi_thread")]
async fn g58_progress_sums_all_mailboxes_of_the_job() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, b) = app.two(&client).await;
    let mut stream = app.stream(&client, &only(job)).await;
    let shown = stream.data("snapshot").await;
    let all = shown["migrations"].as_array().unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0]["id"], json!(job));
    assert_eq!(all[0]["status"], "Running");
    assert_eq!(all[0]["mode"], "migrate");
    assert_eq!(of_job(&all[0]), [5, 20]);
    assert_eq!(all[0]["progress"]["percent"], 25.0);
    let rows = app.read(&client, &format!("/{job}/mailboxes")).await;
    let rows = rows.as_array().unwrap().iter();
    let rows: Vec<_> = rows
        .map(|row| of_mailbox(&json!({ "mailbox": row })))
        .collect();
    assert_eq!(rows, [(a, [5, 10]), (b, [0, 10])]);
}

#[tokio::test(flavor = "multi_thread")]
async fn wrk_new_17_each_event_names_its_mailbox_and_sums_the_job() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, b) = app.two(&client).await;
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    app.change(&(copied(a, 6) + &copied(b, 1))).await;
    for expected in [(a, [6, 10]), (b, [1, 10])] {
        let event = stream.data("progress").await;
        assert_eq!(event["migrationId"], json!(job));
        assert_eq!(event["mode"], "migrate");
        assert_eq!(of_job(&event), [7, 20]);
        assert_eq!(of_mailbox(&event), expected);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g65_a_lost_connection_gets_a_fresh_snapshot() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, b) = app.two(&client).await;
    let mut stream = app.stream(&client, &only(job)).await;
    let shown = stream.data("snapshot").await;
    assert_eq!(of_job(&shown["migrations"][0]), [5, 20]);
    drop(stream);
    app.change(&(copied(a, 10) + &copied(b, 2))).await;
    let mut stream = app.stream(&client, &only(job)).await;
    let shown = stream.data("snapshot").await;
    assert_eq!(of_job(&shown["migrations"][0]), [12, 20]);
    // Nobody rings.
    in_time(6, async |n| {
        app.change(&copied(b, 2 + n)).await;
        let event = stream.data("progress").await;
        assert_eq!(of_job(&event), [12 + i64::from(n), 20]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_24_an_id_in_capitals_gets_its_events() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, _) = app.two(&client).await;
    let capitals = only(job).replace(&job.to_string(), &job.to_string().to_uppercase());
    let mut stream = app.stream(&client, &capitals).await;
    let shown = stream.data("snapshot").await;
    assert_eq!(shown["migrations"][0]["id"], job.to_string());
    app.change(&(copied(a, 6) + RING)).await;
    let event = stream.data("progress").await;
    assert_eq!(event["migrationId"], job.to_string());
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_26_progress_comes_before_the_status_it_leads_to() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, b) = app.two(&client).await;
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    app.change(&format!(
        "update mailboxes set migrated = 10, status = 'Completed', finished_at = now() where job_id = '{job}';
         update jobs set status = 'Completed', finished_at = now(), version = version + 1 where id = '{job}'"
    ))
    .await;
    for mailbox in [a, b] {
        let event = stream.data("progress").await;
        assert_eq!(of_job(&event), [20, 20]);
        assert_eq!(event["progress"]["percent"], 100.0);
        assert_eq!(of_mailbox(&event), (mailbox, [10, 10]));
        assert_eq!(event["mailbox"]["status"], "Completed");
    }
    let event = stream.data("status").await;
    assert_eq!(event, json!({ "migrationId": job, "status": "Completed" }));
    stream.is_quiet(6).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn every_action_reaches_a_second_stream() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (second, _) = app.colleague().await;
    let (job, _) = app.run_of(&client, 1).await;
    let (other, _) = app.run_of(&client, 1).await;
    // Another run holds the destination, so no worker takes the mailbox.
    app.change(&format!(
        "insert into work (id, kind, lane, job_id, mailbox_id, run_no, max_attempts, state, lease_token, lease_until)
             select gen_random_uuid(), 'mailbox', 'dest:x', job_id, id, 1, 300, case job_id when '{job}' then 'ready' else 'leased' end,
                 case job_id when '{job}' then null else gen_random_uuid() end, now() + interval '1 hour'
             from mailboxes where job_id in ('{job}', '{other}')"
    ))
    .await;
    let mut stream = app.stream(&second, &only(job)).await;
    stream.data("snapshot").await;
    // In 2 s, so the bell rang.
    for (action, back, status) in [
        ("pause", "resume", "Paused"),
        ("resume", "pause", "Running"),
    ] {
        in_time(2, async |n| {
            if n > 1 {
                app.press(&client, job, back).await;
                stream.status().await;
            }
            app.press(&client, job, action).await;
            assert_eq!(stream.status().await, status);
        })
        .await;
    }
    app.press(&client, job, "cancel").await;
    assert_eq!(stream.status().await, "Cancelled");

    // A worker holds the mailbox of this one, so the cancel waits for it.
    let mut stream = app.stream(&second, &only(other)).await;
    let shown = stream.data("snapshot").await;
    assert_eq!(shown["migrations"][0]["cancelling"], false);
    app.press(&client, other, "cancel").await;
    let event = stream.data("progress").await;
    assert_eq!(event["cancelling"], true);
    assert_eq!(event["mailbox"], json!(null));
    let mut stream = app.stream(&second, &only(other)).await;
    let shown = stream.data("snapshot").await;
    assert_eq!(shown["migrations"][0]["cancelling"], true);

    let job = app.job_ready_to_scan(&client).await;
    let mut stream = app.stream(&second, &only(job)).await;
    stream.data("snapshot").await;
    app.press(&client, job, "preflight").await;
    let (ended, status) = scanned(&mut stream).await;
    assert_eq!(
        ended,
        json!({ "migrationId": job, "state": "done", "error": null })
    );
    assert_eq!(status, "AwaitingApproval");

    app.imap.add_user(SOURCE, "another password");
    app.press(&client, job, "preflight").await;
    let (ended, status) = scanned(&mut stream).await;
    assert_eq!(ended["state"], "failed");
    assert_eq!(ended["error"]["code"], "IMAP_AUTH_FAILED", "{ended}");
    assert_eq!(status, "Draft");
}

/// The `preflight` event, and the status right after it. The beginning of a short scan may never be seen.
async fn scanned(stream: &mut Stream) -> (Value, Value) {
    let mut event = stream.next().await.unwrap();
    if event.0 == "status" {
        assert_eq!(event.1["status"], "PreFlight");
        event = stream.next().await.unwrap();
    }
    assert_eq!(event.0, "preflight", "{}", event.1);
    (event.1, stream.data("status").await["status"].clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_foreign_or_unknown_id_is_404_before_the_stream_opens() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let other = app.second_tenant().await;
    let (mine, theirs) = (app.draft(&client).await, app.draft(&other).await);
    for query in [
        only(theirs),
        only(Uuid::now_v7()),
        format!("?migrationId={mine}&migrationId={theirs}"),
        format!("?migrationId={theirs}&migrationId={mine}"),
        "?migrationId=nope".to_owned(),
        "?migrationId=".to_owned(),
        format!("?migrationId={mine}&migrationId=nope"),
        // Else a misspelled name would follow every job.
        format!("?migrationid={mine}"),
    ] {
        app.no_stream(&client, &query).await;
    }
    let nobody = app.stream_answer(&app.client(), "").await;
    assert_eq!(nobody.status(), 401);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stream_ends_with_session_expired() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, _) = app.two(&client).await;
    // What ends the session with this token.
    let ends = [
        "delete from sessions where token_hash = sha256('$token')",
        "update sessions set expires_at = now() where token_hash = sha256('$token')",
        "delete from users where id = (select user_id from sessions where token_hash = sha256('$token'))",
    ];
    for end in ends {
        in_time(6, async |_| {
            let (client, token) = app.colleague().await;
            // One of them loses the whole user.
            if end.contains("users") {
                app.change(&format!(
                    "insert into users (id, tenant_id, email, password_hash) select gen_random_uuid(), tenant_id, 'gone@example.com', '-'
                         from users limit 1 on conflict do nothing;
                     update sessions set user_id = (select id from users where email = 'gone@example.com') where token_hash = sha256('{token}')"
                ))
                .await;
            }
            let mut stream = app.stream(&client, &only(job)).await;
            stream.data("snapshot").await;
            app.change(&end.replace("$token", &token)).await;
            assert_eq!(stream.data("session-expired").await, json!({}));
            assert_eq!(stream.next().await, None);
        })
        .await;
    }
    // The other sessions go on.
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    app.change(&(copied(a, 6) + RING)).await;
    stream.data("progress").await;
}

/// By the routes, not by SQL.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_password_and_signing_out_end_the_streams() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let (other, _) = app.colleague().await;
    let mut streams = [app.stream(&admin, "").await, app.stream(&other, "").await];
    for stream in &mut streams {
        stream.data("snapshot").await;
    }
    let post = async |action: &str, body: Value| {
        let request = admin.post(format!("{}/api/v1/auth/{action}", app.url));
        let answer = request.json(&body).send().await.unwrap();
        assert_eq!(answer.status(), 204, "{action}");
    };
    post("logout", json!({})).await;
    streams[0].data("session-expired").await;
    let account = Account::parse(ADMIN).unwrap();
    let code = app.state.store.request_reset(&account).await.unwrap();
    let (_, code) = code.unwrap();
    let password = Uuid::now_v7();
    post(
        "reset",
        json!({ "code": code.expose_secret(), "password": password }),
    )
    .await;
    streams[1].data("session-expired").await;
    assert_eq!(streams[1].next().await, None);
}

/// By the route, not by SQL.
#[tokio::test(flavor = "multi_thread")]
async fn removing_a_person_ends_their_streams() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    in_time(6, async |n| {
        let (person, id) = app.person(&format!("{n}@example.com"), false).await;
        let mut stream = app.stream(&person, "").await;
        stream.data("snapshot").await;
        let request = admin.delete(format!("{}/api/v1/people/{id}", app.url));
        assert_eq!(request.send().await.unwrap().status(), 204);
        assert_eq!(stream.data("session-expired").await, json!({}));
        assert_eq!(stream.next().await, None);
        let again = app.stream_answer(&person, "").await;
        assert_eq!(again.status(), 401);
    })
    .await;
}

/// Nobody can tell whether the session is still open. The page opens a new stream, and says so until then.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_without_an_answer_ends_the_stream() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let mut stream = app.stream(&client, "").await;
    stream.data("snapshot").await;
    app.change("alter table sessions rename to elsewhere").await;
    assert_eq!(stream.next().await, None);
}

/// Without a limit the stream would go on in silence, and hold a connection to the database.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_takes_too_long_ends_the_stream() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let mut stream = app.stream(&client, "").await;
    stream.data("snapshot").await;
    let mut lock = app.pool.begin().await.unwrap();
    let locked = sqlx::raw_sql("lock table sessions in access exclusive mode");
    locked.execute(&mut *lock).await.unwrap();
    // The server of the database may end the transaction that waits, but not before the limit of 10 s.
    let since = Instant::now();
    assert_eq!(stream.next().await, None);
    let took = since.elapsed();
    assert!(took < Duration::from_secs(25), "{took:?}");
    lock.rollback().await.unwrap();
}

/// Without sockets: 256 of them would need more file handles than some systems give to a process.
#[tokio::test(flavor = "multi_thread")]
async fn at_most_256_streams_are_open() {
    let app = TestApp::start().await;
    let admin = app.admin().await;
    let (_, token) = app.colleague().await;
    let (_, ended) = app.colleague().await;
    let (job, _) = app.run_of(&admin, 1).await;
    let routes = TowerToHyperService::new(router(app.state.clone()));
    let open = async |token: &str, query: &str| {
        let request = Request::get(format!("/api/v1/events{query}"))
            .header(header::COOKIE, format!("emaigrator={token}"))
            .body(Body::empty());
        routes.call(request.unwrap()).await.unwrap()
    };
    let is_full = async || {
        let answer = open(&token, "").await;
        assert_eq!(answer.status(), 429);
        assert_eq!(answer.headers()[header::RETRY_AFTER], "10");
        let body = to_bytes(answer.into_body(), 1 << 16).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], "RATE_LIMITED");
    };
    let mut others = join_all((0..255).map(|_| open(&token, ""))).await;
    assert!(others.iter().all(|answer| answer.status() == 200));

    // The last place is free again after a refusal, after a client that leaves, and after the end of a session.
    assert_eq!(open(&token, &only(Uuid::now_v7())).await.status(), 404);
    let last = open(&token, "").await;
    assert_eq!(last.status(), 200);
    is_full().await;
    drop(last);
    let mut last = open(&ended, "").await.into_body().into_data_stream();
    is_full().await;
    app.change(&format!(
        "delete from sessions where token_hash = sha256('{ended}')"
    ))
    .await;
    let end = async { while last.next().await.is_some() {} };
    timeout(LONG, end).await.unwrap();
    let mut last = open(&token, &only(job))
        .await
        .into_body()
        .into_data_stream();
    is_full().await;
    // And after an error.
    app.change(&format!(
        "update jobs set include_folders = '[5]', version = version + 1 where id = '{job}'"
    ))
    .await;
    let end = async { while last.next().await.is_some() {} };
    timeout(LONG, end).await.unwrap();
    app.change("update jobs set include_folders = '[]', version = version + 1")
        .await;
    others.push(open(&token, "").await);
    assert_eq!(others[255].status(), 200);
    is_full().await;
    // Everything else goes on.
    app.read(&admin, "").await;
}

/// The server stops asking a stream for more while the browser does not read, also in the middle of a question.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_nobody_waits_for_gives_its_connection_back() {
    let app = TestApp::start().await;
    app.admin().await;
    let (_, token) = app.colleague().await;
    let request = Request::get("/api/v1/events")
        .header(header::COOKIE, format!("emaigrator={token}"))
        .body(Body::empty());
    let routes = TowerToHyperService::new(router(app.state.clone()));
    let answer = routes.call(request.unwrap()).await.unwrap();
    assert_eq!(answer.status(), 200);
    let mut body = answer.into_body().into_data_stream();
    body.next().await.unwrap().unwrap();
    // Then the question is due.
    sleep(Duration::from_secs(5)).await;
    assert!(body.next().now_or_never().is_none());
    let pool = app.state.store.pool();
    let wait = async {
        // The listeners of the queue and of the events keep one each.
        while pool.size() as usize - pool.num_idle() > 2 {
            sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(LONG, wait).await.unwrap();
    drop(body);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_stream_keeps_the_session_awake() {
    let app = TestApp::start().await;
    app.admin().await;
    let (client, token) = app.colleague().await;
    let mut stream = app.stream(&client, "").await;
    stream.data("snapshot").await;
    app.change(&format!(
        "update sessions set last_seen_at = now() - interval '50 minutes' where token_hash = sha256('{token}')"
    ))
    .await;
    let seen = "select last_seen_at > now() - interval '5 minutes' from sessions where token_hash = sha256($1)";
    let since = Instant::now();
    loop {
        let read = sqlx::query_scalar(seen).bind(token.as_bytes());
        if read.fetch_one(&app.pool).await.unwrap() {
            break;
        }
        assert!(since.elapsed() < LONG, "the session falls asleep");
        sleep(Duration::from_millis(100)).await;
    }
    drop(stream);
}

#[tokio::test(flavor = "multi_thread")]
async fn thirty_streams_leave_room_for_requests() {
    let app = TestApp::start_with(|settings| settings.database.max_connections = 10).await;
    let client = app.admin().await;
    let (job, a, _) = app.two(&client).await;
    let queries = ["", &only(job)];
    let streams = (0..30).map(|n| app.stream(&client, queries[n % 2]));
    let mut streams = join_all(streams).await;
    for stream in &mut streams {
        stream.data("snapshot").await;
    }
    in_time(1, async |n| {
        app.change(&(copied(a, 5 + n) + RING)).await;
        app.read(&client, "").await;
    })
    .await;
    for stream in &mut streams {
        assert_eq!(of_job(&stream.data("progress").await), [6, 20]);
    }
    let bells: i64 = sqlx::query_scalar(
        "select count(*) from pg_stat_activity
             where datname = current_database() and query like 'LISTEN%' and query like '%em_events%'",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!(bells, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stream_headers_are_right() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let mut stream = app.stream(&client, "").await;
    let headers = stream.answer.headers().clone();
    let is = |name: &str| headers[name].to_str().unwrap().to_owned();
    assert!(is("content-type").starts_with("text/event-stream"));
    assert_eq!(is("cache-control"), "no-cache");
    assert_eq!(is("x-accel-buffering"), "no");
    stream.data("snapshot").await;
    in_time(16, async |_| {
        let piece = stream.piece().await.unwrap();
        assert!(piece.starts_with(':'), "{piece}");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_open_stream_does_not_hold_up_the_stop() {
    let mut app = TestApp::start().await;
    let client = app.admin().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    app.url = format!("http://localhost:{port}");
    let stop = CancellationToken::new();
    let server = tokio::spawn(serve(app.state.clone(), listener, stop.clone()));
    let mut stream = app.stream(&client, "").await;
    stream.data("snapshot").await;
    let since = Instant::now();
    stop.cancel();
    timeout(LONG, server).await.unwrap().unwrap().unwrap();
    // 5 s for the last requests. It must not wait for the 15 s of the next comment.
    assert!(since.elapsed() < Duration::from_secs(10));
    assert_eq!(stream.next().await, None);
}

// What the brief does not name

/// The numbers of the job and of its mailboxes are those that the other routes show.
#[tokio::test(flavor = "multi_thread")]
async fn the_stream_shows_the_numbers_of_the_other_routes() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, ids) = app.run_of(&client, 3).await;
    app.change(&format!(
        "update jobs set mode = 'reconcile' where id = '{job}';
         insert into folders (mailbox_id, source_path, native, dest_path, enumerated_run, reconciled_run, backfilled)
             select id, jsonb_build_array(name), name, jsonb_build_array(name), 1, run, 2
             from mailboxes, (values ('A', 1), ('B', null)) f(name, run) where job_id = '{job}'"
    ))
    .await;
    let mut stream = app.stream(&client, &only(job)).await;
    let shown = stream.data("snapshot").await;
    let same = async |progress: &Value| {
        let read = app.read(&client, &format!("/{job}")).await;
        assert_eq!(progress, &read["progress"]);
    };
    same(&shown["migrations"][0]["progress"]).await;
    app.change(&format!(
        "update mailboxes set migrated = 1, skipped = 5, failed = 1, msgs_per_min = 7, current_folder = '[\"A\", \"\u{fc}/b\"]',
             throttled_until = now() + interval '1 hour', error_code = 'graph:403:ErrorAccessDenied', started_at = now()
             where id = '{}';
         {RING}",
        ids[1]
    ))
    .await;
    let event = stream.data("progress").await;
    same(&event["progress"]).await;
    assert_eq!(event["mode"], "reconcile");
    assert_eq!(event["progress"]["reconcile"]["backfilled"], 12);
    let mut rows = app.read(&client, &format!("/{job}/mailboxes")).await;
    // Only the list says this.
    let has_secret = rows[1].as_object_mut().unwrap().remove("hasSecret");
    assert_eq!(has_secret, Some(json!(false)));
    assert_eq!(event["mailbox"], rows[1]);
    assert_eq!(rows[1]["currentFolder"], json!(["A", "\u{fc}/b"]));
}

/// Without a change of a row: a wait for the mail server ends by itself, and a folder is only in the sums.
#[tokio::test(flavor = "multi_thread")]
async fn a_sum_that_changes_by_itself_is_told() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, _) = app.two(&client).await;
    app.change(&format!(
        "update jobs set mode = 'reconcile' where id = '{job}';
         insert into folders (mailbox_id, source_path, native, dest_path) values ('{a}', '[\"A\"]', 'A', '[\"A\"]')"
    ))
    .await;
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    app.change(&format!(
        "update mailboxes set throttled_until = clock_timestamp() + interval '3 seconds' where id = '{a}'; {RING}"
    ))
    .await;
    let event = stream.data("progress").await;
    assert_eq!(event["progress"]["throttled"], true);
    let event = stream.data("progress").await;
    assert_eq!(event["progress"]["throttled"], false);
    assert_eq!(event["mailbox"], json!(null));
    app.change(&format!("update folders set reconciled_run = 1; {RING}"))
        .await;
    let event = stream.data("progress").await;
    assert_eq!(event["progress"]["reconcile"]["foldersDone"], 1);
    assert_eq!(event["mailbox"], json!(null));
    app.change(&format!(
        "update folders set enumerated_run = 1, backfilled = 3; {RING}"
    ))
    .await;
    let event = stream.data("progress").await;
    assert_eq!(event["progress"]["reconcile"]["backfilled"], 3);

    let job = app.draft(&client).await;
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    app.change(&format!(
        "update jobs set mode = 'reconcile', version = version + 1 where id = '{job}'; {RING}"
    ))
    .await;
    assert_eq!(stream.data("progress").await["mode"], "reconcile");
}

#[tokio::test(flavor = "multi_thread")]
async fn many_changed_mailboxes_are_one_event() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, ids) = app.run_of(&client, 21).await;
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    let first = |n: i32| {
        format!(
            "update mailboxes set migrated = {n} where job_id = '{job}' and position <= 20; {RING}"
        )
    };
    app.change(&first(1)).await;
    for id in &ids[..20] {
        let event = stream.data("progress").await;
        assert_eq!(of_job(&event), [20, 210]);
        assert_eq!(of_mailbox(&event), (*id, [1, 10]));
    }
    app.change(&(copied(ids[20], 1) + &first(2))).await;
    let event = stream.data("progress").await;
    assert_eq!(of_job(&event), [41, 210]);
    assert_eq!(event["mailbox"], json!(null));
    app.change(&(copied(ids[20], 2) + RING)).await;
    let event = stream.data("progress").await;
    assert_eq!(of_mailbox(&event), (ids[20], [2, 10]));
}

/// A page that took the answer to the first press would else stay on it.
#[tokio::test(flavor = "multi_thread")]
async fn two_opposite_presses_between_two_looks_are_told() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, _) = app.two(&client).await;
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    let turn = |status: &str| {
        format!("update jobs set status = '{status}', version = version + 1 where id = '{job}';")
    };
    app.change(&(turn("Paused") + &turn("Running") + RING))
        .await;
    let event = stream.data("status").await;
    assert_eq!(event, json!({ "migrationId": job, "status": "Running" }));
    // A copy that only goes on sends no more events than its counts.
    for migrated in [6, 7, 8] {
        app.change(&(copied(a, migrated) + RING)).await;
        let event = stream.data("progress").await;
        assert_eq!(of_mailbox(&event), (a, [migrated.into(), 10]));
    }
    app.change(&(turn("Paused") + RING)).await;
    assert_eq!(stream.data("status").await["status"], "Paused");
    app.change(&(turn("Running") + &turn("Paused") + RING))
        .await;
    assert_eq!(stream.data("status").await["status"], "Paused");
}

/// A read that is under way can still bring the rows of the run before, so the page has to read all of them again.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_run_between_two_looks_names_no_single_mailbox() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, _) = app.two(&client).await;
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    app.change(&format!(
        "update jobs set status = 'Cancelled', version = version + 1 where id = '{job}';
         update jobs set status = 'Running', run_no = 2, version = version + 1 where id = '{job}';
         {}{RING}",
        copied(a, 0)
    ))
    .await;
    let event = stream.data("progress").await;
    assert_eq!(of_job(&event), [0, 20]);
    assert_eq!(event["mailbox"], json!(null));
    assert_eq!(stream.data("status").await["status"], "Running");
    // The next count names its mailbox again.
    app.change(&(copied(a, 1) + RING)).await;
    assert_eq!(of_mailbox(&stream.data("progress").await), (a, [1, 10]));
}

/// Mail that was under way at the pause still arrives.
#[tokio::test(flavor = "multi_thread")]
async fn the_counts_of_a_paused_job_go_on() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, _) = app.two(&client).await;
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    app.change(&format!(
        "update jobs set status = 'Paused', version = version + 1 where id = '{job}'; {RING}"
    ))
    .await;
    assert_eq!(stream.status().await, "Paused");
    app.change(&(copied(a, 7) + RING)).await;
    assert_eq!(of_mailbox(&stream.data("progress").await), (a, [7, 10]));
}

/// However often the workers ring.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_has_two_rounds_of_events_a_second_at_most() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, ids) = app.run_of(&client, 1).await;
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    let since = Instant::now();
    let work = async {
        for n in 1..=200 {
            app.change(&(copied(ids[0], n % 10) + RING)).await;
        }
        let end = "update jobs set status = 'Completed', version = version + 1;";
        app.change(&(end.to_owned() + RING)).await;
    };
    let read = async {
        let mut rounds = 0;
        while stream.next().await.unwrap().0 == "progress" {
            rounds += 1;
        }
        rounds
    };
    let ((), rounds) = tokio::join!(work, read);
    let most = since.elapsed().as_millis() / 500 + 1;
    assert!(rounds <= most, "{rounds} of {most}");
}

/// Whichever comes first, the page learns of the end and of the last numbers.
#[tokio::test(flavor = "multi_thread")]
async fn a_stream_opened_while_the_job_ends_tells_the_end() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    // The first look is up to 500 ms after the request.
    for wait in 0..12 {
        let (job, ids) = app.run_of(&client, 1).await;
        let end = async {
            sleep(Duration::from_millis(wait * 60)).await;
            app.change(&format!(
                "{} update jobs set status = 'Completed', version = version + 1 where id = '{job}'; {RING}",
                copied(ids[0], 10)
            ))
            .await;
        };
        let open = async {
            let mut stream = app.stream(&client, &only(job)).await;
            let shown = stream.data("snapshot").await["migrations"][0].clone();
            let (mut status, mut counts) = (shown["status"].clone(), of_job(&shown));
            while status == "Running" {
                assert_eq!(counts, [0, 10]);
                counts = of_job(&stream.data("progress").await);
                status = stream.data("status").await["status"].clone();
            }
            assert_eq!((status, counts), (json!("Completed"), [10, 10]));
        };
        tokio::join!(end, open);
    }
}

/// "Delete my data" and new secrets change nothing here. A new run does, also one that ends between two looks.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_but_a_new_run_follows_the_end() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let mut jobs = Vec::new();
    for status in ["Completed", "Failed", "Cancelled", "Partial"] {
        let (job, _, _) = app.two(&client).await;
        app.change(&format!(
            "update jobs set status = '{status}', mode = 'reconcile', finished_at = now() where id = '{job}';
             insert into folders (mailbox_id, source_path, native, dest_path, reconciled_run)
                 select id, '[\"A\"]', 'A', '[\"A\"]', 1 from mailboxes where job_id = '{job}'"
        ))
        .await;
        jobs.push(job);
    }
    let mut all = app.stream(&client, "").await;
    all.data("snapshot").await;
    let job = jobs[3];
    let mut stream = app.stream(&client, &only(job)).await;
    let shown = stream.data("snapshot").await;
    assert_eq!(shown["migrations"][0]["status"], "Partial");
    assert_eq!(of_job(&shown["migrations"][0]), [5, 20]);
    app.change(&format!(
        "delete from folders; update jobs set version = version + 1; {RING}"
    ))
    .await;
    all.is_quiet(2).await;
    stream.is_quiet(1).await;

    let run = |run_no: i32, status: &str, migrated: i32| {
        format!(
            "update jobs set status = '{status}', run_no = {run_no}, mode = 'migrate', version = version + 1 where id = '{job}';
             update mailboxes set migrated = {migrated}, status = '{status}' where job_id = '{job}'; {RING}"
        )
    };
    app.change(&run(2, "Running", 0)).await;
    let event = stream.data("progress").await;
    assert_eq!(of_job(&event), [0, 20]);
    assert_eq!(event["mode"], "migrate");
    // It has not told of these mailboxes yet, so the page asks for all.
    assert_eq!(event["mailbox"], json!(null));
    assert_eq!(stream.data("status").await["status"], "Running");
    app.change(&run(2, "Completed", 10)).await;
    for _ in 0..2 {
        assert_eq!(of_job(&stream.data("progress").await), [20, 20]);
    }
    assert_eq!(stream.data("status").await["status"], "Completed");
    // The same numbers and the same status, but it is another run.
    app.change(&run(3, "Completed", 10)).await;
    let event = stream.data("progress").await;
    assert_eq!(event["mailbox"], json!(null));
    assert_eq!(stream.data("status").await["status"], "Completed");
    let erased = app.state.store.delete_data(Access::System, job);
    erased.await.unwrap();
    stream.is_quiet(2).await;
}

/// A page that waits for the end of a scan hears of it, whatever came right after.
#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_a_scan_is_told_as_it_was() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let job = app.draft(&client).await;
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    let mut version = 100;
    let mut set = async |values: &str| {
        version += 1;
        app.change(&format!(
            "update jobs set {values}, version = {version} where id = '{job}'; {RING}"
        ))
        .await;
    };
    // The whole scan between two looks.
    set("preflight_no = 1, error_code = 'imap:auth'").await;
    let event = stream.data("preflight").await;
    assert_eq!(event["state"], "failed");
    assert_eq!(event["error"]["detail"], "imap:auth");
    assert_eq!(stream.data("status").await["status"], "Draft");
    // An edit after a failed scan, and one that takes the plan away at once.
    set("wizard_step = 3").await;
    stream.is_quiet(1).await;
    set("preflight_no = 2, error_code = null").await;
    assert_eq!(stream.data("status").await["status"], "Draft");
    // Cancelled: there is no plan.
    set("status = 'PreFlight', preflight_no = 3").await;
    assert_eq!(stream.data("status").await["status"], "PreFlight");
    set("status = 'Cancelled'").await;
    assert_eq!(stream.data("status").await["status"], "Cancelled");
    // Approved at once.
    set("status = 'PreFlight', preflight_no = 4").await;
    assert_eq!(stream.data("status").await["status"], "PreFlight");
    set("status = 'Running', run_no = 1").await;
    let event = loop {
        let (name, event) = stream.next().await.unwrap();
        if name != "progress" {
            break event;
        }
    };
    assert_eq!(event["state"], "done");
    assert_eq!(stream.data("status").await["status"], "Running");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_made_later_is_announced_and_one_of_another_tenant_never() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let other = app.second_tenant().await;
    let mut stream = app.stream(&client, "").await;
    assert_eq!(stream.data("snapshot").await, json!({ "migrations": [] }));
    let mut theirs = app.stream(&other, "").await;
    theirs.data("snapshot").await;
    let (job, a, _) = app.two(&other).await;
    assert_eq!(theirs.data("status").await["migrationId"], json!(job));
    app.change(&(copied(a, 6) + RING)).await;
    let mine = app.draft(&client).await;
    let event = stream.data("status").await;
    assert_eq!(event, json!({ "migrationId": mine, "status": "Draft" }));
    stream.is_quiet(2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_job_is_forgotten() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let gone = app.draft(&client).await;
    let (job, a, _) = app.two(&client).await;
    let both = format!("{}&migrationId={gone}", only(job));
    let mut streams = [
        app.stream(&client, "").await,
        app.stream(&client, &both).await,
    ];
    for stream in &mut streams {
        let shown = stream.data("snapshot").await;
        assert_eq!(shown["migrations"][0]["id"], json!(job));
        assert_eq!(shown["migrations"][1]["id"], json!(gone));
    }
    let address = format!("{}/api/v1/migrations/{gone}", app.url);
    let deleted = client.request(Method::DELETE, address).send().await;
    assert_eq!(deleted.unwrap().status(), 204);
    for stream in &mut streams {
        stream.is_quiet(1).await;
    }
    app.change(&(copied(a, 6) + RING)).await;
    for stream in &mut streams {
        assert_eq!(of_job(&stream.data("progress").await), [6, 20]);
    }
    app.no_stream(&client, &both).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_list_of_ids_and_a_long_list_of_jobs() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    // Ids that grow, as those of the program do.
    app.change(
        "insert into jobs (id, tenant_id, status, mode)
             select ('00000000-0000-7000-8000-' || lpad(n::text, 12, '0'))::uuid, tenant_id, 'Completed', 'migrate'
             from users, generate_series(1, 5000) n",
    )
    .await;
    let id = |n: usize| format!("00000000-0000-7000-8000-{n:012}");
    let ids = |shown: &Value| -> Vec<String> {
        let all = shown["migrations"].as_array().unwrap().iter();
        all.map(|job| job["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let mut all = app.stream(&client, "").await;
    let newest: Vec<_> = (4501..=5000).rev().map(id).collect();
    assert_eq!(ids(&all.data("snapshot").await), newest);

    let query: Vec<_> = (1..=1000)
        .map(|n| format!("migrationId={}", id(n)))
        .collect();
    let query = format!("?{}&{}", query.join("&"), query[0]);
    let mut named = app.stream(&client, &query).await;
    let expected: Vec<_> = (1..=1000).rev().map(id).collect();
    assert_eq!(ids(&named.data("snapshot").await), expected);

    // A new job does not push the oldest one out.
    app.change(&format!(
        "insert into jobs (id, tenant_id, status, mode) select '{}', tenant_id, 'Draft', 'migrate' from users; {RING}",
        id(5001)
    ))
    .await;
    let event = all.data("status").await;
    assert_eq!(event, json!({ "migrationId": id(5001), "status": "Draft" }));

    // The job 4500 is too old for the stream without a filter, and the first one is named twice.
    app.change(&format!(
        "update jobs set status = 'Running', run_no = 1, version = 2 where id in ('{}', '{}', '{}', '{}'); {RING}",
        id(1),
        id(4500),
        id(4501),
        id(5000)
    ))
    .await;
    for (stream, expected) in [(&mut all, vec![5000, 4501]), (&mut named, vec![1])] {
        for n in expected {
            let event = stream.data("progress").await;
            assert_eq!(event["migrationId"], id(n));
            let event = stream.data("status").await;
            assert_eq!(event, json!({ "migrationId": id(n), "status": "Running" }));
        }
        stream.is_quiet(1).await;
    }
}

/// Reads nothing for a while. The server keeps no events for it, and holds no connection of the database.
#[tokio::test(flavor = "multi_thread")]
async fn a_browser_that_does_not_read_costs_nothing() {
    let app = TestApp::start().await;
    app.admin().await;
    let (client, token) = app.colleague().await;
    let (job, ids) = app.run_of(&client, 20).await;
    let mut watcher = app.stream(&client, &only(job)).await;
    watcher.data("snapshot").await;
    let address = app.url.strip_prefix("http://").unwrap();
    let (_, ended) = app.colleague().await;
    let mut slow = Vec::new();
    // As many as there are connections to the database. The session of the first one ends meanwhile.
    for token in [&ended, &token, &token, &token, &token] {
        let mut browser = TcpStream::connect(address).await.unwrap();
        let head = format!(
            "GET /api/v1/events{} HTTP/1.1\r\nHost: {address}\r\nCookie: emaigrator={token}\r\nConnection: close\r\n\r\n",
            only(job)
        );
        browser.write_all(head.as_bytes()).await.unwrap();
        slow.push(browser);
    }
    // 20 events of 200 KB in each round.
    let rounds = 12;
    for n in 1..=rounds {
        app.change(&format!(
            "update mailboxes set migrated = least({n}, 10), current_folder = jsonb_build_array(repeat('{n:03}', 70000)) where job_id = '{job}'; {RING}"
        ))
        .await;
        for _ in &ids {
            watcher.data("progress").await;
        }
    }
    let waiting = "select count(*) from pg_stat_activity where datname = current_database() and state like 'idle in transaction%'";
    let waiting: i64 = sqlx::query_scalar(waiting)
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(waiting, 0);
    app.read(&client, "").await;
    app.change(&format!(
        "delete from sessions where token_hash = sha256('{ended}');
         update jobs set status = 'Completed', version = version + 1 where id = '{job}'; {RING}"
    ))
    .await;
    // Then it reads on. It gets the last numbers, not all of them.
    let mut browser = slow.pop().unwrap();
    let (mut seen, mut bytes) = (0, vec![0; 1 << 20]);
    let mut tail = Vec::new();
    while !tail.windows(9).any(|part| part == b"Completed") {
        let length = timeout(LONG, browser.read(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_ne!(length, 0);
        seen += length;
        tail.extend_from_slice(&bytes[..length]);
        tail.drain(..tail.len().saturating_sub(1 << 20));
    }
    let one = ids.len() * 210_000;
    assert!(seen < rounds * one * 2 / 3, "{seen} of {}", rounds * one);

    // The other one reads on when its session was due for a question. Not one new event comes before the answer.
    sleep(Duration::from_secs(6)).await;
    let (mut browser, mut rest) = (slow.remove(0), Vec::new());
    let end = timeout(LONG, browser.read_to_end(&mut rest));
    end.await.unwrap().unwrap();
    let has = |text: &[u8]| rest.windows(text.len()).any(|part| part == text);
    assert!(has(b"event: session-expired") && !has(b"Completed"));
}

/// The database is away for a while. The streams end, so that every page says so, and come back with the right numbers.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_was_away_is_found_again() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, _) = app.two(&client).await;
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;

    let name: String = sqlx::query_scalar("select current_database()::text")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    let server = std::env::var("TEST_DATABASE_URL").unwrap();
    let server = PgPool::connect_with(server.parse::<PgConnectOptions>().unwrap());
    let server = server.await.unwrap();
    let away =
        format!("select pg_terminate_backend(pid) from pg_stat_activity where datname = '{name}'");
    run(
        &server,
        &format!("alter database {name} allow_connections false"),
    )
    .await;
    run(&server, &away).await;
    assert_eq!(stream.next().await, None);
    let answer = app.stream_answer(&client, &only(job)).await;
    assert_eq!(answer.status(), 500);

    run(
        &server,
        &format!("alter database {name} allow_connections true"),
    )
    .await;
    app.change(&copied(a, 7)).await;
    let since = Instant::now();
    let mut stream = loop {
        let answer = app.stream_answer(&client, &only(job)).await;
        if answer.status() == 200 {
            let bytes = Vec::new();
            break Stream { answer, bytes };
        }
        assert!(since.elapsed() < LONG);
        sleep(Duration::from_millis(100)).await;
    };
    let shown = stream.data("snapshot").await;
    assert_eq!(of_job(&shown["migrations"][0]), [7, 20]);
    // The bell is back too. Without it an event takes up to 5 s.
    in_time(2, async |n| {
        app.change(&(copied(a, 7 + n) + RING)).await;
        stream.data("progress").await;
    })
    .await;
}

/// Nobody looks: the rows are left alone.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_stream_nothing_is_read() {
    let app = TestApp::start().await;
    let client = app.admin().await;
    let (job, a, _) = app.two(&client).await;
    let reads = async || -> i64 {
        // The numbers of a session arrive within a second or so of its last statement.
        let read = sqlx::query_scalar(
            "select seq_scan + coalesce(idx_scan, 0) from pg_stat_user_tables where relname = 'folders'",
        );
        read.fetch_one(&app.pool).await.unwrap()
    };
    let mut stream = app.stream(&client, &only(job)).await;
    stream.data("snapshot").await;
    let before = reads().await;
    let since = Instant::now();
    let mut n = 0;
    while reads().await <= before {
        assert!(since.elapsed() < LONG, "the reads of a stream do not show");
        n = 1 - n;
        app.change(&(copied(a, 5 + n) + RING)).await;
        sleep(Duration::from_millis(100)).await;
    }
    drop(stream);
    // The server learns that the browser has left when it writes, and the next event is such a time.
    for n in 0..4 {
        app.change(&(copied(a, n) + RING)).await;
        sleep(Duration::from_secs(1)).await;
    }
    let before = reads().await;
    app.change(&(copied(a, 9) + RING)).await;
    sleep(Duration::from_secs(7)).await;
    assert_eq!(reads().await, before);
}
