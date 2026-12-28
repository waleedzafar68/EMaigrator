//! The whole server on a free port, with a database of its own and the fake mail servers.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use emaigrator::{
    build::build,
    commands::serve::{prepare, serve},
    settings::load_from,
};
use emaigrator_core::Settings;
use emaigrator_server::AppState;
use emaigrator_testkit::{FakeGraph, FakeImap, database};
use reqwest::{Client, header};
use serde_json::{Value, json};
use sqlx::{ConnectOptions, PgPool};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
};
use tokio_util::sync::{CancellationToken, DropGuard};
use uuid::Uuid;

use crate::common::TEST_KEY;

pub const ADMIN: &str = "admin@example.com";
pub const PASSWORD: &str = "correct horse battery staple";
/// The two mailboxes of `job_ready_to_scan`, and the password of the first.
pub const SOURCE: &str = "alice@source.com";
pub const DEST: &str = "alice@dest.com";
pub const SECRET: &str = "super-secret-app-password-XYZ";

pub struct TestApp {
    /// Always this computer, whatever `public_url` says.
    pub url: String,
    pub state: AppState,
    pub pool: PgPool,
    /// What `prepare` returned.
    pub setup_link: Option<String>,
    pub graph: FakeGraph,
    pub imap: FakeImap,
    /// Stops the server when the test ends.
    _stop: DropGuard,
}

fn with_session(token: &str) -> Client {
    let cookie = format!("emaigrator={token}").parse().unwrap();
    let headers = header::HeaderMap::from_iter([(header::COOKIE, cookie)]);
    let client = Client::builder().no_proxy().default_headers(headers);
    client.build().unwrap()
}

impl TestApp {
    pub async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    pub async fn start_with(change: impl FnOnce(&mut Settings)) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://localhost:{}", listener.local_addr().unwrap().port());
        let pool = database().await;
        let (graph, imap) = (FakeGraph::start().await, FakeImap::start('/').await);
        let env = [
            (
                "DATABASE__URL",
                pool.connect_options().to_url_lossy().to_string(),
            ),
            ("DATABASE__MAX_CONNECTIONS", "5".to_owned()),
            ("SECRETS__MASTER_KEY", TEST_KEY.to_owned()),
            ("IMAP__ALLOWED_PRIVATE_HOSTS", "localhost".to_owned()),
            ("IMAP__ALLOWED_PORTS", imap.port().to_string()),
            (
                "IMAP__EXTRA_CA_FILE",
                imap.ca_file().to_str().unwrap().to_owned(),
            ),
            ("PUBLIC_URL", url.clone()),
        ];
        let env = env.map(|(name, value)| (format!("EMAIGRATOR_{name}"), value));
        let mut settings = load_from(None, env).unwrap();
        change(&mut settings);
        let state = build(settings, graph.urls()).await.unwrap();
        let setup_link = prepare(&state).await.unwrap();
        let stop = CancellationToken::new();
        tokio::spawn(serve(state.clone(), listener, stop.clone()));
        Self {
            url,
            state,
            pool,
            setup_link,
            graph,
            imap,
            _stop: stop.drop_guard(),
        }
    }

    /// The server again on the same database, with another key for the passwords. Cookies stay good.
    pub async fn with_key(self, key: &str) -> Self {
        let mut settings = (*self.state.settings).clone();
        settings.secrets.master_key = Some(key.into());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://localhost:{}", listener.local_addr().unwrap().port());
        let state = build(settings, self.graph.urls()).await.unwrap();
        let stop = CancellationToken::new();
        tokio::spawn(serve(state.clone(), listener, stop.clone()));
        Self {
            url,
            state,
            _stop: stop.drop_guard(),
            ..self
        }
    }

    /// Keeps cookies.
    #[expect(clippy::unused_self, reason = "every test calls it like `admin`")]
    pub fn client(&self) -> reqwest::Client {
        let client = reqwest::Client::builder().no_proxy().cookie_store(true);
        client.build().unwrap()
    }

    /// The first admin, signed in.
    pub async fn admin(&self) -> reqwest::Client {
        let client = self.client();
        let (_, code) = self
            .setup_link
            .as_ref()
            .unwrap()
            .split_once("#setup=")
            .unwrap();
        let body = json!({ "code": code, "email": ADMIN, "password": PASSWORD });
        let request = client.post(format!("{}/api/v1/auth/register", self.url));
        let answer = request.json(&body).send().await.unwrap();
        assert_eq!(answer.status(), 201);
        client
    }

    /// Somebody of another tenant, signed in. Made by SQL: an install has only one tenant.
    pub async fn second_tenant(&self) -> Client {
        let token = Uuid::now_v7().to_string();
        let made = sqlx::query(
            "with t as (insert into tenants (id, name) values ($1, 'second') returning id),
                  u as (insert into users (id, tenant_id, email, password_hash, is_admin)
                        select $1, id, $1 || '@second.example.com', '-', true from t returning id)
             insert into sessions (token_hash, user_id, expires_at) select sha256($2), id, now() + interval '1 hour' from u",
        );
        let made = made.bind(Uuid::now_v7()).bind(token.as_bytes());
        made.execute(&self.pool).await.unwrap();
        with_session(&token)
    }

    /// Somebody of the tenant of `admin`, signed in. Made by SQL: an invite takes two password hashes.
    pub async fn person(&self, email: &str, is_admin: bool) -> (Client, Uuid) {
        let (id, token) = (Uuid::now_v7(), Uuid::now_v7().to_string());
        let made = sqlx::query(
            "with u as (insert into users (id, tenant_id, email, password_hash, is_admin)
                        select $1, id, $2, '-', $3 from tenants where name <> 'second' returning id)
             insert into sessions (token_hash, user_id, expires_at) select sha256($4), id, now() + interval '1 hour' from u",
        );
        let made = made.bind(id).bind(email).bind(is_admin);
        let made = made.bind(token.as_bytes()).execute(&self.pool).await;
        assert_eq!(made.unwrap().rows_affected(), 1);
        (with_session(&token), id)
    }

    /// A request of `user` whose body comes after `meanwhile`. `what`: the method and the path.
    pub async fn late(
        &self,
        user: Uuid,
        what: &str,
        kind: &str,
        body: &str,
        meanwhile: impl Future<Output = ()>,
    ) -> (u16, Value) {
        let token = Uuid::now_v7().to_string();
        let made = "insert into sessions (token_hash, user_id, expires_at) values (sha256($1), $2, now() + interval '1 hour')";
        let made = sqlx::query(made).bind(token.as_bytes()).bind(user);
        made.execute(&self.pool).await.unwrap();
        let host = self.url.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(host).await.unwrap();
        let head = format!(
            "{what} HTTP/1.1\r\nHost: {host}\r\nCookie: emaigrator={token}\r\nConnection: close\r\n\
             Content-Type: {kind}\r\nContent-Length: {}\r\nExpect: 100-continue\r\n\r\n",
            body.len()
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        // The server says this when it begins to read the body.
        let mut go = [0; 25];
        stream.read_exact(&mut go).await.unwrap();
        assert_eq!(&go, b"HTTP/1.1 100 Continue\r\n\r\n");
        meanwhile.await;
        stream.write_all(body.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, serde_json::from_str(body).unwrap_or_default())
    }

    /// The body of `PUT connection/from`: the fake IMAP server, with this account.
    pub fn imap_side(&self, account: &str) -> Value {
        let port = self.imap.port().to_string();
        let settings = json!({ "host": "localhost", "port": port, "accountEmail": account });
        json!({ "auth": "ImapBasic", "settings": settings, "secret": SECRET })
    }

    /// The body of `PUT connection/to`: the fake Microsoft 365.
    pub fn graph_side(account: &str) -> Value {
        let (tenant, id) = (FakeGraph::TENANT, FakeGraph::CLIENT);
        let settings = json!({ "tenantId": tenant, "clientId": id, "accountEmail": account });
        json!({ "auth": "GraphAppOAuth", "settings": settings, "secret": FakeGraph::SECRET })
    }

    /// A draft with the providers of the first release.
    pub async fn draft(&self, c: &Client) -> Uuid {
        let request = c.post(format!("{}/api/v1/migrations", self.url));
        let made: Value = request.send().await.unwrap().json().await.unwrap();
        let id: Uuid = made["id"].as_str().unwrap().parse().unwrap();
        let both = json!({ "from": "imap", "to": "graph" });
        self.set(c, reqwest::Method::PATCH, id, "endpoints", &both)
            .await;
        id
    }

    /// One pair of new and empty mailboxes, with both connections saved and tested.
    pub async fn job_ready_to_scan(&self, c: &Client) -> Uuid {
        self.imap.add_user(SOURCE, SECRET);
        self.graph.add_mailbox(DEST);
        self.another_job(c).await
    }

    /// For the same pair, whose mail stays as it is.
    pub async fn another_job(&self, c: &Client) -> Uuid {
        let id = self.draft(c).await;
        for (side, body) in [
            ("from", self.imap_side(SOURCE)),
            ("to", Self::graph_side(DEST)),
        ] {
            let path = format!("connection/{side}");
            self.set(c, reqwest::Method::PUT, id, &path, &body).await;
            let test = format!("{path}/test");
            let tested = self
                .set(c, reqwest::Method::POST, id, &test, &json!(null))
                .await;
            assert_eq!(tested["ok"], true, "{tested}");
        }
        let scope = json!({ "isBatch": false, "pairs": [] });
        self.set(c, reqwest::Method::PUT, id, "scope", &scope).await;
        id
    }

    /// A step that has to work.
    async fn set(
        &self,
        c: &Client,
        method: reqwest::Method,
        id: Uuid,
        path: &str,
        body: &Value,
    ) -> Value {
        let url = format!("{}/api/v1/migrations/{id}/{path}", self.url);
        let answer = c.request(method, url).json(body).send().await.unwrap();
        let (status, body) = (answer.status(), answer.json().await.unwrap());
        assert_eq!(status, 200, "{path}: {body}");
        body
    }
}
