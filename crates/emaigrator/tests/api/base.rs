//! What every answer has in common, the health of the server, and how `serve` starts and ends.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::{
    process::Stdio,
    time::{Duration, Instant},
};

use emaigrator::{
    build::{build, connectors},
    commands::serve::serve,
};
use emaigrator_engine::{Engine, Timing};
use emaigrator_testkit::{Fault, database};
use reqwest::{Method, Response, header::HeaderMap};
use secrecy::ExposeSecret;
use serde_json::Value;
use sqlx::{AssertSqlSafe, ConnectOptions, Connection, PgConnection, PgPool, migrate::Migrate};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    sync::watch,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    common::{self, NEW, TEST_KEY, fakes, program, start},
    support::TestApp,
};

const POLICY: &str = "default-src 'self'; connect-src 'self'; img-src 'self' data:; \
                      style-src 'self' 'unsafe-inline'; font-src 'self'; script-src 'self'; \
                      object-src 'none'; base-uri 'self'; frame-ancestors 'none'";
const HSTS: &str = "strict-transport-security";

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn has_the_security_headers(headers: &HeaderMap) {
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("content-security-policy", POLICY),
    ] {
        let sent: Vec<_> = headers.get_all(name).iter().collect();
        assert_eq!(sent, [value], "{name}");
    }
}

/// Checks the one shape of an error. Returns its trace id.
async fn error(answer: Response, status: u16, code: &str) -> String {
    assert_eq!(answer.status(), status);
    has_the_security_headers(answer.headers());
    assert_eq!(answer.headers()["content-type"], "application/json");
    let trace = answer.headers()["x-trace-id"].to_str().unwrap().to_owned();
    assert_eq!(trace.len(), 16);
    assert!(trace.chars().all(|c| c.is_ascii_hexdigit()), "{trace}");
    let body: Value = answer.json().await.unwrap();
    assert_eq!(body["code"], code);
    assert_eq!(body["traceId"], *trace);
    assert!(body["message"].as_str().is_some_and(|text| text.len() > 10));
    assert_eq!(body.as_object().unwrap().len(), 3, "{body}");
    trace
}

#[tokio::test(flavor = "multi_thread")]
async fn g66_every_error_has_code_message_and_trace_id() {
    let app = TestApp::start().await;
    let send = async |method: Method, path: &str, header: (&'static str, &str)| {
        let request = app.client().request(method, format!("{}{path}", app.url));
        request.header(header.0, header.1).send().await.unwrap()
    };
    let plain = ("accept", "*/*");
    let nope = "/api/v1/nope";
    let first = error(send(Method::GET, nope, plain).await, 404, "NOT_FOUND").await;
    let second = error(send(Method::GET, nope, plain).await, 404, "NOT_FOUND").await;
    assert_ne!(first, second);
    // The caller has no say in the id.
    let mine = ("x-trace-id", "0123456789abcdef");
    let third = error(send(Method::GET, nope, mine).await, 404, "NOT_FOUND").await;
    assert_ne!(third, mine.1);

    for method in [Method::POST, Method::OPTIONS, Method::TRACE] {
        error(send(method, "/health", plain).await, 404, "NOT_FOUND").await;
    }
    let changes = [Method::POST, Method::PUT, Method::PATCH, Method::DELETE];
    for (method, path) in changes
        .iter()
        .flat_map(|method| [nope, "/health", "/api/v1/auth/login"].map(|path| (method, path)))
    {
        for header in [
            ("sec-fetch-site", "cross-site"),
            ("origin", "http://other.example.com"),
        ] {
            error(send(method.clone(), path, header).await, 403, "FORBIDDEN").await;
        }
        // The page of the server itself.
        let same = send(method.clone(), nope, ("origin", &app.url)).await;
        error(same, 404, "NOT_FOUND").await;
    }
    let refused = send(Method::POST, nope, ("sec-fetch-site", "cross-site")).await;
    let refused: Value = refused.json().await.unwrap();
    let text = refused["message"].as_str().unwrap();
    assert!(
        text.ends_with("Open it at the address in public_url."),
        "{text}"
    );

    let head = send(Method::HEAD, nope, plain).await;
    assert_eq!(head.status(), 404);
    has_the_security_headers(head.headers());
    assert!(head.headers().contains_key("x-trace-id"));
    assert_eq!(head.text().await.unwrap(), "");
}

/// As behind a proxy that sends a `Host` of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_at_the_public_url_is_trusted_whatever_the_host() {
    let own = "http://nas.example.com:3000";
    let app = TestApp::start_with(|s| own.clone_into(&mut s.public_url)).await;
    for (origin, status) in [
        (own, 404),
        ("http://nas.example.com", 403),
        ("https://nas.example.com:3000", 403),
        ("null", 403),
    ] {
        let request = app.client().post(format!("{}/api/v1/nope", app.url));
        let answer = request.header("origin", origin).send().await.unwrap();
        assert_eq!(answer.status(), status, "{origin}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g87_every_answer_carries_the_security_headers() {
    let app = TestApp::start().await;
    for path in [
        "/",
        "/health",
        "/health/live",
        "/openapi.json",
        "/api/v1/nope",
    ] {
        for method in [Method::GET, Method::HEAD, Method::OPTIONS] {
            let request = app.client().request(method, format!("{}{path}", app.url));
            let answer = request.send().await.unwrap();
            has_the_security_headers(answer.headers());
            assert!(answer.headers().contains_key("x-trace-id"), "{path}");
        }
    }
}

/// One origin, and no other page may read an answer (R-41).
#[tokio::test(flavor = "multi_thread")]
async fn no_answer_lets_a_page_of_another_origin_read_it() {
    let app = TestApp::start().await;
    let foreign = "http://other.example.com";
    for origin in [None, Some(app.url.as_str()), Some(foreign)] {
        for path in [
            "/",
            "/health",
            "/openapi.json",
            "/api/v1/providers",
            "/api/v1/auth/login",
        ] {
            for method in [Method::GET, Method::POST, Method::OPTIONS] {
                let mut request = app
                    .client()
                    .request(method.clone(), format!("{}{path}", app.url))
                    .header("access-control-request-method", "POST")
                    .header("access-control-request-headers", "content-type");
                if let Some(origin) = origin {
                    request = request.header("origin", origin);
                }
                let answer = request.send().await.unwrap();
                let mut names = answer.headers().keys();
                let allowed = names.find(|name| name.as_str().starts_with("access-control-"));
                assert_eq!(allowed, None, "{method} {path} from {origin:?}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn api_new_23_hsts_follows_the_public_url() {
    for (public_url, expected) in [
        (
            "https://mail.example.com",
            Some("max-age=31536000; includeSubDomains"),
        ),
        ("http://localhost:8080", None),
    ] {
        let app = TestApp::start_with(|s| public_url.clone_into(&mut s.public_url)).await;
        for path in ["/health", "/api/v1/nope"] {
            let answer = app.client().get(format!("{}{path}", app.url)).send().await;
            let answer = answer.unwrap();
            let sent = answer.headers().get(HSTS).map(|v| v.to_str().unwrap());
            assert_eq!(sent, expected, "{public_url}");
        }
    }
}

/// The web app is there when `npm run build` came before the Rust build.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_that_is_no_route_belongs_to_the_web_app() {
    let app = TestApp::start().await;
    let answer = get(&app, "/migrations/abc/run").await;
    has_the_security_headers(answer.headers());
    if answer.status() == 200 {
        assert_eq!(answer.headers()["content-type"], "text/html");
        assert_eq!(answer.headers()["cache-control"], "no-cache");
        assert!(answer.text().await.unwrap().contains(r#"<div id="root">"#));
    } else {
        assert_eq!(answer.status(), 404);
        let body: Value = answer.json().await.unwrap();
        assert_eq!(
            body["message"],
            "The web app is not part of this build. Run npm run build in web/."
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_document_is_the_file_in_the_repository() {
    let app = TestApp::start().await;
    let answer = app.client().get(format!("{}/openapi.json", app.url)).send();
    let answer = answer.await.unwrap();
    assert_eq!(answer.headers()["content-type"], "application/json");
    let file = include_str!("../../../../openapi.json");
    assert_eq!(answer.text().await.unwrap(), file.trim_end());
}

async fn get(app: &TestApp, path: &str) -> Response {
    let request = app.client().get(format!("{}{path}", app.url));
    request.send().await.unwrap()
}

/// The first answer that is not 200. The last good one is valid for a second.
async fn sick(app: &TestApp) -> Response {
    let since = Instant::now();
    loop {
        let answer = get(app, "/health").await;
        if answer.status() != 200 {
            return answer;
        }
        assert!(since.elapsed() < secs(20), "it stays well");
        sleep(Duration::from_millis(50)).await;
    }
}

/// The database takes no connection any more.
async fn lock_out(pool: &PgPool) {
    let name: String = sqlx::query_scalar("select current_database()::text")
        .fetch_one(pool)
        .await
        .unwrap();
    let server = std::env::var("TEST_DATABASE_URL").unwrap();
    let mut server = PgConnection::connect(&server).await.unwrap();
    for statement in [
        format!("alter database {name} with allow_connections false"),
        format!("select pg_terminate_backend(pid) from pg_stat_activity where datname = '{name}'"),
    ] {
        let done = sqlx::raw_sql(AssertSqlSafe(statement));
        done.execute(&mut server).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g106_health_on_the_web_port_tells_the_truth() {
    let app = TestApp::start().await;
    let port = app.url.rsplit(':').next().unwrap();
    // Asks as the health check of a container does. Port 9 has no proxy.
    let health = |listen: &str| {
        let env = [
            ("EMAIGRATOR_LISTEN", listen),
            ("EMAIGRATOR_DATABASE__URL", "postgres://localhost/none"),
            ("EMAIGRATOR_SECRETS__MASTER_KEY", TEST_KEY),
            ("http_proxy", "http://127.0.0.1:9"),
            ("ALL_PROXY", "http://127.0.0.1:9"),
        ];
        program(&std::env::temp_dir(), &["health"], &env)
    };
    let well = get(&app, "/health").await;
    assert_eq!(well.status(), 200);
    assert_eq!(well.headers()["content-type"], "application/json");
    assert_eq!(well.text().await.unwrap(), r#"{"status":"ok"}"#);
    health(&format!("127.0.0.1:{port}")).exits(0);
    health(&format!("0.0.0.0:{port}")).exits(0);

    lock_out(&app.pool).await;
    error(sick(&app).await, 503, "INTERNAL").await;
    assert_eq!(get(&app, "/health/live").await.status(), 200);
    for (listen, asked, why) in [
        ("0.0.0.0", "127.0.0.1", "503"),
        ("[::]", "[::1]", "No server answers"),
    ] {
        let sick = health(&format!("{listen}:{port}")).exits(1);
        assert!(sick.err.contains(&format!("{asked}:{port}")), "{sick:?}");
        assert!(sick.err.contains(why), "{sick:?}");
    }
}

/// What `emaigrator health` says about a program that answers with `answer`, and how long it takes.
async fn asked(answer: &'static str) -> (common::Output, Duration) {
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listen = other.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let (mut client, _) = other.accept().await.unwrap();
        assert_ne!(client.read(&mut [0; 1024]).await.unwrap(), 0);
        client.write_all(answer.as_bytes()).await.unwrap();
        // Until the other side has gone.
        while client.read(&mut [0; 1024]).await.is_ok_and(|n| n > 0) {}
    });
    let since = Instant::now();
    let env = [
        ("EMAIGRATOR_LISTEN", listen.as_str()),
        ("EMAIGRATOR_DATABASE__URL", "postgres://localhost/none"),
        ("EMAIGRATOR_SECRETS__MASTER_KEY", TEST_KEY),
    ];
    let ended = program(&std::env::temp_dir(), &["health"], &env);
    (ended, since.elapsed())
}

#[tokio::test(flavor = "multi_thread")]
async fn health_believes_only_our_own_answer() {
    let ours = "HTTP/1.1 200 OK\r\nContent-Length: 15\r\n\r\n{\"status\":\"ok\"}";
    asked(ours).await.0.exits(0);
    let page = "HTTP/1.1 200 OK\r\nContent-Length: 13\r\n\r\n<html></html>";
    let other = asked(page).await.0.exits(1);
    assert!(other.err.contains("Another program"), "{other:?}");
    // It takes the question, and never ends its answer.
    for silent in ["", "HTTP/1.1 200 OK\r\nContent-Length: 15\r\n\r\n{"] {
        let (ended, took) = asked(silent).await;
        ended.exits(1);
        assert!(took >= secs(3) && took < secs(15), "{took:?}");
    }
}

/// Passes connections on to the database. While `away` is true, nothing passes and nothing is closed.
async fn relay(listener: TcpListener, database: (String, u16), away: watch::Receiver<bool>) {
    while let Ok((mut client, _)) = listener.accept().await {
        let (database, mut away) = (database.clone(), away.clone());
        tokio::spawn(async move {
            let mut server = TcpStream::connect(database).await.unwrap();
            let gone = tokio::select! {
                biased;
                _ = away.wait_for(|away| *away) => true,
                _ = copy_bidirectional(&mut client, &mut server) => false,
            };
            if gone {
                std::future::pending::<()>().await;
            }
        });
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn health_does_not_wait_for_a_silent_database() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (away, seen) = watch::channel(false);
    let app = TestApp::start_with(|settings| {
        let mut url = Url::parse(settings.database.url.expose_secret()).unwrap();
        let real = (url.host_str().unwrap().to_owned(), url.port().unwrap());
        url.set_port(Some(port)).unwrap();
        settings.database.url = url.to_string().into();
        tokio::spawn(relay(listener, real, seen));
    })
    .await;
    assert_eq!(get(&app, "/health").await.status(), 200);

    away.send(true).unwrap();
    error(sick(&app).await, 503, "INTERNAL").await;
    // More than the pool has places.
    for _ in 0..2 {
        let since = Instant::now();
        let asked = (0..8).map(|_| get(&app, "/health"));
        for answer in futures_util::future::join_all(asked).await {
            error(answer, 503, "INTERNAL").await;
        }
        assert!(since.elapsed() < secs(3), "{:?}", since.elapsed());
    }
    assert_eq!(get(&app, "/health/live").await.status(), 200);

    away.send(false).unwrap();
    let since = Instant::now();
    while get(&app, "/health").await.status() != 200 {
        assert!(since.elapsed() < secs(30), "it stays sick");
        sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn health_asks_a_slow_database_once_at_a_time() {
    let app = TestApp::start().await;
    let mut other = app.pool.begin().await.unwrap();
    let lock = "lock table _sqlx_migrations in access exclusive mode";
    sqlx::raw_sql(lock).execute(&mut *other).await.unwrap();
    let waiting = async || {
        let text = "select count(*) from pg_stat_activity where datname = current_database() and wait_event_type = 'Lock'";
        let count = sqlx::query_scalar::<_, i64>(text).fetch_one(&app.pool);
        count.await.unwrap()
    };
    let asked = futures_util::future::join_all((0..8).map(|_| get(&app, "/health")));
    let seen = async {
        let since = Instant::now();
        while waiting().await == 0 {
            assert!(since.elapsed() < secs(20), "nobody asks");
        }
        // The question ends after 2 s, and the next one comes a second later.
        let (since, mut most) = (Instant::now(), 0);
        while since.elapsed() < secs(1) {
            most = most.max(waiting().await);
        }
        most
    };
    let (answers, most) = tokio::join!(asked, seen);
    assert_eq!(most, 1);
    assert!(answers.iter().all(|answer| answer.status() == 503));
}

#[test]
fn the_example_settings_file_loads() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/emaigrator.example.toml"
    );
    let env = [("EMAIGRATOR_SECRETS__MASTER_KEY", TEST_KEY)];
    let asked = program(&std::env::temp_dir(), &["health", "--config", file], &env).exits(1);
    assert!(asked.err.contains("127.0.0.1:8080"), "{asked:?}");
}

/// The bytes that come back, up to the end of the connection.
async fn raw(app: &TestApp, request: &str) -> String {
    let address = app.url.strip_prefix("http://").unwrap();
    let mut stream = TcpStream::connect(address).await.unwrap();
    // The server may answer and close before it has read all of it.
    let _ = stream.write_all(request.as_bytes()).await;
    let mut answer = Vec::new();
    let _ = timeout(secs(10), stream.read_to_end(&mut answer))
        .await
        .unwrap();
    String::from_utf8(answer).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn odd_requests_get_an_answer_and_leave_the_server_well() {
    let app = TestApp::start().await;
    let end = "Host: localhost\r\nConnection: close\r\n\r\n";
    let long = "a".repeat(60_000);
    for request in [
        format!("GET /api/{long} HTTP/1.1\r\n{end}"),
        format!("GET /api/%ff%00/../{{id}} HTTP/1.1\r\n{end}"),
        format!("GET /api/v1/nope HTTP/1.1\r\nCookie: {long}\r\n{end}"),
        format!("NOPE /health HTTP/1.1\r\n{end}"),
    ] {
        let answer = raw(&app, &request).await;
        assert!(answer.starts_with("HTTP/1.1 404 "), "{answer}");
        assert!(answer.contains(r#"{"code":"NOT_FOUND","#), "{answer}");
        assert!(!answer.contains("aaaa"), "{answer}");
    }
    for request in [
        "GET /health HTTP/1.1\r\nConnection: close\r\n\r\n",
        "GET /health HTTP/1.1\r\nHost: other.example.com\r\nConnection: close\r\n\r\n",
        "GET /health HTTP/1.0\r\n\r\n",
    ] {
        let answer = raw(&app, request).await;
        assert!(answer.contains(" 200 OK\r\n"), "{answer}");
    }
    // The library answers these before a request exists, so they have no body.
    let headers = "X-A: b\r\n".repeat(101);
    for (request, status) in [
        (format!("nonsense\r\n{end}"), 400),
        (format!("GET / HTTP/1.1\r\nno colon\r\n{end}"), 400),
        (format!("GET / HTTP/1.1\r\n{headers}{end}"), 431),
        (format!("GET /{long}{long} HTTP/1.1\r\n{end}"), 414),
    ] {
        let answer = raw(&app, &request).await;
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status} ")),
            "{answer}"
        );
    }
    assert_eq!(get(&app, "/health").await.status(), 200);
}

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn environment(pool: &PgPool, port: u16) -> [(&'static str, String); 3] {
    let database = pool.connect_options().to_url_lossy().to_string();
    [
        ("EMAIGRATOR_LISTEN", format!("127.0.0.1:{port}")),
        ("EMAIGRATOR_DATABASE__URL", database),
        ("EMAIGRATOR_SECRETS__MASTER_KEY", TEST_KEY.to_owned()),
    ]
}

/// The real program.
fn server(pool: &PgPool, port: u16, more: &[(&str, &str)]) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_emaigrator"));
    command.arg("serve").env_clear();
    command.envs(environment(pool, port));
    command.envs(more.iter().copied());
    command.stderr(Stdio::piped()).kill_on_drop(true);
    command.spawn().unwrap()
}

async fn well(port: u16) {
    let since = Instant::now();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://127.0.0.1:{port}/health");
    while !client
        .get(&url)
        .send()
        .await
        .is_ok_and(|a| a.status() == 200)
    {
        assert!(since.elapsed() < secs(20), "it never got well");
        sleep(Duration::from_millis(50)).await;
    }
}

/// Sends SIGTERM. Returns the exit code, the text for people, and how long it took.
async fn terminate(server: Child) -> (Option<i32>, String, Duration) {
    let since = Instant::now();
    let pid = server.id().unwrap().to_string();
    let sent = Command::new("kill").args(["-TERM", &pid]).status().await;
    assert!(sent.unwrap().success());
    let ended = timeout(secs(35), server.wait_with_output()).await;
    let ended = ended.unwrap().unwrap();
    let text = String::from_utf8(ended.stderr).unwrap();
    (ended.status.code(), text, since.elapsed())
}

#[tokio::test(flavor = "multi_thread")]
async fn sigterm_ends_serve_with_exit_code_0() {
    let (pool, port) = (database().await, free_port());
    let server = server(&pool, port, &[]);
    well(port).await;
    let (code, text, took) = terminate(server).await;
    assert_eq!(code, Some(0), "{text}");
    assert!(took < secs(3), "{took:?}");
    assert!(!text.contains("ERROR"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_has_the_trace_id_and_not_the_address() {
    let (pool, port, metrics) = (database().await, free_port(), free_port());
    let page = format!("127.0.0.1:{metrics}");
    let page = ("EMAIGRATOR_TELEMETRY__METRICS_LISTEN", page.as_str());
    let server = server(&pool, port, &[page]);
    well(port).await;
    lock_out(&pool).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let health = format!("http://127.0.0.1:{port}/health?token=hunter2");
    let since = Instant::now();
    let answer = loop {
        let answer = client.get(&health).send().await.unwrap();
        if answer.status() != 200 {
            break answer;
        }
        assert!(since.elapsed() < secs(20), "it stays well");
        sleep(Duration::from_millis(50)).await;
    };
    let sick = error(answer, 503, "INTERNAL").await;
    let change = client
        .post(&health)
        .header("origin", "http://hunter2.example.com");
    let refused = error(change.send().await.unwrap(), 403, "FORBIDDEN").await;
    let asked = client.get(format!("http://127.0.0.1:{metrics}/metrics"));
    assert_eq!(asked.send().await.unwrap().status(), 200);
    let (_, text, _) = terminate(server).await;
    let lines = |trace: &str| {
        let lines = text.lines().filter(|line| line.contains(trace));
        lines.collect::<Vec<_>>()
    };
    let [cause, answer] = lines(&sick)[..] else {
        panic!("{text}")
    };
    for part in [
        "ERROR",
        "\"GET\"",
        "route=\"/health\"",
        "the database is not well: ",
        "code=\"55000\"",
    ] {
        assert!(cause.contains(part), "{cause}");
    }
    assert!(answer.contains("status=503"), "{answer}");
    let [refused] = lines(&refused)[..] else {
        panic!("{text}")
    };
    assert!(refused.contains(" WARN "), "{refused}");
    assert!(!text.contains("hunter2"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_silent_database_is_in_the_log() {
    let (pool, port) = (database().await, free_port());
    let real = pool.connect_options();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut url = real.to_url_lossy();
    url.set_port(Some(listener.local_addr().unwrap().port()))
        .unwrap();
    let (away, seen) = watch::channel(false);
    let database = (real.get_host().to_owned(), real.get_port());
    tokio::spawn(relay(listener, database, seen));
    let mut server = server(&pool, port, &[("EMAIGRATOR_DATABASE__URL", url.as_str())]);
    well(port).await;
    away.send(true).unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let since = Instant::now();
    let trace = loop {
        let asked = client.get(format!("http://127.0.0.1:{port}/health")).send();
        let answer = asked.await.unwrap();
        if answer.status() != 200 {
            break error(answer, 503, "INTERNAL").await;
        }
        assert!(since.elapsed() < secs(20), "it stays well");
        sleep(Duration::from_millis(50)).await;
    };
    server.start_kill().unwrap();
    let text = server.wait_with_output().await.unwrap().stderr;
    let text = String::from_utf8(text).unwrap();
    let mut lines = text.lines().filter(|line| line.contains(&trace));
    assert!(lines.any(|line| line.contains("gave no answer")), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn sigterm_during_the_migration_is_exit_code_0_too() {
    let (pool, port) = (database().await, free_port());
    // Another start is at it, and holds the lock.
    let mut other = pool.acquire().await.unwrap();
    other.lock().await.unwrap();
    let server = server(&pool, port, &[]);
    let since = Instant::now();
    let waits = "select exists (select from pg_locks join pg_database d on d.oid = database \
                 where locktype = 'advisory' and not granted and datname = current_database())";
    while !sqlx::query_scalar::<_, bool>(waits)
        .fetch_one(&pool)
        .await
        .unwrap()
    {
        assert!(since.elapsed() < secs(20), "it does not wait");
        sleep(Duration::from_millis(20)).await;
    }
    let (code, text, _) = terminate(server).await;
    assert_eq!(code, Some(0), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn sigterm_during_the_start_is_exit_code_0_too() {
    // It takes connections and never answers.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let database = format!("postgres://postgres@{}/none", silent.local_addr().unwrap());
    let mut command = Command::new(env!("CARGO_BIN_EXE_emaigrator"));
    command.arg("serve").env_clear();
    command.env("EMAIGRATOR_LISTEN", "127.0.0.1:0");
    command.env("EMAIGRATOR_DATABASE__URL", database);
    command.env("EMAIGRATOR_SECRETS__MASTER_KEY", TEST_KEY);
    command.stderr(Stdio::piped()).kill_on_drop(true);
    let server = command.spawn().unwrap();
    let _asking = silent.accept().await.unwrap();
    let (code, text, took) = terminate(server).await;
    assert_eq!(code, Some(0), "{text}");
    assert!(took < secs(3), "{took:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_clients_do_not_hold_a_server_that_stops() {
    let (pool, port) = (database().await, free_port());
    let server = server(&pool, port, &[]);
    well(port).await;
    let mut clients = Vec::new();
    for sent in [
        "",
        "GET /health HTT",
        "GET /health HTTP/1.1\r\nHost: localhost\r\n",
        "GET /health/live HTTP/1.1\r\nHost: localhost\r\n\r\n",
    ] {
        let mut client = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        client.write_all(sent.as_bytes()).await.unwrap();
        clients.push(client);
    }
    sleep(Duration::from_millis(200)).await;
    let (code, text, took) = terminate(server).await;
    assert_eq!(code, Some(0), "{text}");
    assert!(took < secs(8), "{took:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_stops_gives_its_lease_back() {
    let fakes = fakes().await;
    fakes.mail(1..=30);
    let slow = Fault::Delay(Duration::from_millis(200));
    fakes.graph.fault("POST /messages", 999, slow);
    let copied = async |more_than: usize| {
        let since = Instant::now();
        while fakes.graph.folders(NEW).is_empty() || fakes.arrived(&["Inbox"]) <= more_than {
            assert!(since.elapsed() < secs(20), "nothing was copied");
            sleep(Duration::from_millis(20)).await;
        }
        fakes.arrived(&["Inbox"])
    };
    let item = "select state || ' ' || (lease_token is null) from work where kind = 'mailbox'";
    // The command line begins the job, the server goes on with it.
    let run = start(&fakes, &["run"], &[]);
    let first = copied(0).await;
    run.interrupt();
    run.end().exits(130);
    assert_eq!(fakes.sql(item).await, "ready true");

    let serve = start(&fakes, &["serve"], &[("EMAIGRATOR_LISTEN", "127.0.0.1:0")]);
    copied(first + 2).await;
    assert_eq!(fakes.sql(item).await, "leased false");
    serve.interrupt();
    let ended = serve.end().exits(0);
    assert_eq!(ended.out, "");
    assert_eq!(fakes.sql(item).await, "ready true");
    assert_eq!(fakes.sql("select status from jobs").await, "Running");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_that_cannot_work_says_why() {
    let pool = database().await;
    let refused = |env: &[(&'static str, String)], code: i32| {
        let env: Vec<_> = env.iter().map(|(n, v)| (*n, v.as_str())).collect();
        let ended = program(&std::env::temp_dir(), &["serve"], &env).exits(code);
        let lines = ended.err.lines().filter(|line| line.starts_with("ERROR: "));
        let lines: Vec<_> = lines.map(ToOwned::to_owned).collect();
        assert_eq!(lines.len(), 1, "{ended:?}");
        lines[0].clone()
    };

    let taken = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = taken.local_addr().unwrap();
    let text = refused(&environment(&pool, address.port()), 7);
    assert!(
        text.starts_with(&format!("ERROR: listen: {address} ")),
        "{text}"
    );
    // Nothing was changed.
    let tables = "select count(*) from pg_tables where schemaname = 'public'";
    let count = async || sqlx::query_scalar::<_, i64>(tables).fetch_one(&pool).await;
    assert_eq!(count().await.unwrap(), 0);

    let mut dead = environment(&pool, 0);
    dead[1].1 = format!("postgres://postgres@127.0.0.1:{}/none", free_port());
    assert_eq!(refused(&dead, 3), "ERROR: The database cannot be reached.");

    let mut wrong = environment(&pool, 0);
    wrong[1].1 = "mysql://localhost/none".to_owned();
    let text = refused(&wrong, 7);
    assert!(text.starts_with("ERROR: database.url: "), "{text}");

    let old = r#"create table "__EFMigrationsHistory" (id int)"#;
    sqlx::raw_sql(old).execute(&pool).await.unwrap();
    let text = refused(&environment(&pool, 0), 7);
    assert!(text.contains("needs an empty database"), "{text}");
    assert_eq!(count().await.unwrap(), 1);

    let newer = database().await;
    let changed =
        "create table _sqlx_migrations (version bigint primary key, description text not null,
                       installed_on timestamptz not null default now(), success boolean not null,
                       checksum bytea not null, execution_time bigint not null);
                   insert into _sqlx_migrations values (9999, 'later', now(), true, '', 0)";
    sqlx::raw_sql(changed).execute(&newer).await.unwrap();
    let text = refused(&environment(&newer, 0), 3);
    assert!(text.contains("newer version"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_servers_start_at_once_on_an_empty_database() {
    let pool = database().await;
    let ports = [free_port(), free_port()];
    let servers = ports.map(|port| server(&pool, port, &[]));
    for port in ports {
        well(port).await;
    }
    for server in servers {
        let (code, text, _) = terminate(server).await;
        assert_eq!(code, Some(0), "{text}");
        assert!(!text.contains("ERROR"), "{text}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_ends_when_its_engine_ends() {
    let app = TestApp::start().await;
    let settings = app.state.settings.clone();
    // Its own pool: the server of `app` keeps connections of the other one.
    let mut state = build((*settings).clone(), app.graph.urls()).await.unwrap();
    // Ten leases without a round end the engine. The shipped lease is a minute.
    let timing = Timing {
        lease: Duration::from_millis(100),
        ..Timing::default()
    };
    state.engine = Engine::with_timing(
        state.store.clone(),
        connectors(&settings, app.graph.urls()).unwrap(),
        None,
        settings.engine,
        settings.retention,
        settings.public_url.clone(),
        timing,
    );
    state.store.pool().close().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stop = CancellationToken::new();
    let ended = timeout(secs(60), serve(state, listener, stop.clone())).await;
    let error = ended.unwrap().unwrap_err();
    assert!(error.to_string().contains("database"), "{error}");
    assert!(!stop.is_cancelled());
    assert!(TcpStream::connect(address).await.is_err());
}
