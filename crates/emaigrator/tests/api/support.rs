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
use sqlx::{ConnectOptions, PgPool};
use tokio::net::TcpListener;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::common::TEST_KEY;

pub struct TestApp {
    /// Always this computer, whatever `public_url` says.
    pub url: String,
    pub state: AppState,
    pub pool: PgPool,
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
        prepare(&state).await.unwrap();
        let stop = CancellationToken::new();
        tokio::spawn(serve(state.clone(), listener, stop.clone()));
        Self {
            url,
            state,
            pool,
            graph,
            imap,
            _stop: stop.drop_guard(),
        }
    }

    #[expect(
        clippy::unused_self,
        reason = "05.2 gives it what a browser would have"
    )]
    pub fn client(&self) -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
    }
}
