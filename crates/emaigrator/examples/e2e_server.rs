//! The server of the browser tests in `web/e2e`: the shipped parts with a database of their own, between fake mail
//! servers. No setting can do that, on purpose. Only `playwright.config.ts` starts it.

use std::{error::Error, fs, io::ErrorKind, path::Path, time::Duration};

use emaigrator::{
    build::build,
    commands::serve::{prepare, serve},
    settings::load_from,
    telemetry,
};
use emaigrator_testkit::{FakeGraph, FakeImap, Fault, database, message};
use serde_json::json;
use sqlx::ConnectOptions;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const STATE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../web/e2e/.state");
/// Bytes `00` to `1F`. A published test key.
const TEST_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
/// As in `web/e2e/support.ts`. In a batch each mailbox has a password of its own.
const USERS: [(&str, &str); 4] = [
    ("alice@example.com", "imap-hunter2"),
    ("bob@example.com", "imap-hunter2"),
    ("batch-a@example.com", "first, of a"),
    ("batch-b@example.com", "second of b "),
];
/// Account, folder, how many messages it holds.
const MAIL: [(&str, &str, u32); 6] = [
    ("alice@example.com", "INBOX", 10),
    ("alice@example.com", "Projects", 2),
    ("alice@example.com", "Archive", 5),
    ("bob@example.com", "INBOX", 60),
    ("batch-a@example.com", "INBOX", 2),
    ("batch-b@example.com", "INBOX", 2),
];
/// Each test has a destination of its own in each round of `--repeat-each`: a second copy finds its mail there.
const TESTS: [&str; 9] = [
    "wizard", "reload", "phone", "lost", "pause", "keyboard", "batch-a", "batch-b", "delete",
];
const ROUNDS: u32 = 10;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    // First of all: the setup link of an older one was used.
    let file = Path::new(STATE).join("server.json");
    match fs::remove_file(&file) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
        _ => fs::create_dir_all(STATE)?,
    }
    let listener = TcpListener::bind("127.0.0.1:4180").await?;

    let imap = FakeImap::start('/').await;
    for (account, password) in USERS {
        imap.add_user(account, password);
    }
    for (account, folder, count) in MAIL {
        imap.add_folder(account, folder, "");
        for n in 1..=count {
            let id = format!("<{folder}-{n}-{account}>");
            let mime = message(Some(&id), &format!("{folder} {n}"), "body", &[]);
            imap.append(account, folder, "", "05-Jan-2026 10:00:00 +0000", &mime);
        }
    }
    let graph = FakeGraph::start().await;
    for test in TESTS {
        for round in 0..ROUNDS {
            graph.add_mailbox(&format!("{test}-{round}@new.example.com"));
        }
    }
    // So that a test can act while a copy runs.
    let slow = Fault::Delay(Duration::from_millis(200));
    graph.fault("POST /messages", usize::MAX, slow);

    let mut empty = Vec::new();
    for _ in 0..ROUNDS {
        empty.push(empty_database().await);
    }
    let env = [
        ("DATABASE__URL", empty_database().await),
        ("SECRETS__MASTER_KEY", TEST_KEY.to_owned()),
        ("PUBLIC_URL", "http://localhost:4180".to_owned()),
        ("IMAP__ALLOWED_PRIVATE_HOSTS", "localhost".to_owned()),
        ("IMAP__ALLOWED_PORTS", imap.port().to_string()),
        ("IMAP__EXTRA_CA_FILE", imap.ca_file().display().to_string()),
    ];
    let env = env.map(|(name, value)| (format!("EMAIGRATOR_{name}"), value));
    let settings = load_from(None, env).map_err(|errors| format!("{errors:?}"))?;
    let _telemetry = telemetry::init(&settings.telemetry, false)?;
    let state = build(settings, graph.urls()).await?;
    let link = prepare(&state).await?.ok_or("the database has a user")?;

    // Before the first answer: the tests start as soon as `/health` gives one.
    let told = json!({
        "setupLink": link, "imapPort": imap.port(), "graphUrl": graph.urls().graph, "emptyDatabaseUrls": empty,
    });
    fs::write(&file, told.to_string())?;
    serve(state, listener, CancellationToken::new()).await?;
    Ok(())
}

/// Its address. A later test run drops it when it is older than 1 hour.
async fn empty_database() -> String {
    let pool = database().await;
    let url = pool.connect_options().to_url_lossy().to_string();
    pool.close().await;
    url
}
