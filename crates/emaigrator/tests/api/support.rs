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
use serde_json::json;
use sqlx::{ConnectOptions, PgPool};
use tokio::net::TcpListener;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::common::TEST_KEY;

pub const ADMIN: &str = "admin@example.com";
pub const PASSWORD: &str = "correct horse battery staple";

pub struct TestApp {
    /// Always this computer, whatever `public_url` says.
    pub url: String,
    pub state: AppState,
    pub pool: PgPool,
    /// What `prepare` returned.
    pub setup_link: Option<String>,
    pub graph: FakeGraph,
    #[expect(dead_code, reason = "05.3 is the first to copy mail")]
    pub imap: FakeImap,
    /// Stops the server when the test ends.
    _stop: DropGuard,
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
}
