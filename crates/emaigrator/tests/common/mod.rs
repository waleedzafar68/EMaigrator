#![allow(dead_code, clippy::unwrap_used)]
//! The whole program between a fake IMAP server and a fake Microsoft 365, with a database of its own.

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

use emaigrator::cli;
use emaigrator_connectors::BaseUrls;
use emaigrator_testkit::{FakeGraph, FakeImap, database, message};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, ConnectOptions, PgPool};
use uuid::Uuid;

pub const OLD: &str = "a@old.example.com";
pub const NEW: &str = "x@new.example.com";
pub const PASSWORD: &str = "imap-hunter2";
/// Bytes `00` to `1F`. A published test key.
pub const TEST_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
/// Any day: tests of the date range give their own.
pub const DATE: &str = "05-Jan-2026 10:00:00 +0000";

pub struct Fakes {
    pub imap: FakeImap,
    pub graph: FakeGraph,
    pub pool: PgPool,
    /// The current folder of the program, with `settings.toml` and `profile.json`.
    pub folder: PathBuf,
}

impl Drop for Fakes {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// Two mailboxes, the old one with an empty Inbox. The tests need a runtime with more than one thread: `cli` blocks its own.
pub async fn fakes() -> Fakes {
    let (imap, graph) = (FakeImap::start('/').await, FakeGraph::start().await);
    imap.add_user(OLD, PASSWORD);
    graph.add_mailbox(NEW);
    let folder = std::env::temp_dir().join(format!("emaigrator-cli-{}", Uuid::now_v7()));
    fs::create_dir(&folder).unwrap();
    let pool = database().await;
    let fakes = Fakes {
        imap,
        graph,
        pool,
        folder,
    };
    fakes.settings("");
    fakes.profile(&json!({}));
    fakes
}

impl Fakes {
    pub fn path(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    pub fn database_url(&self) -> String {
        let options = self.pool.connect_options();
        options.to_url_lossy().to_string()
    }

    /// Writes the settings file. `more`: whole sections that are not in it yet.
    pub fn settings(&self, more: &str) {
        let (url, port) = (self.database_url(), self.imap.port());
        let ca = self.imap.ca_file();
        let text = format!(
            "[database]\nurl = \"{url}\"\nmax_connections = 5\n\
             [secrets]\nmaster_key = \"{TEST_KEY}\"\n\
             [imap]\nallowed_private_hosts = [\"localhost\"]\nallowed_ports = [{port}]\nextra_ca_file = '{}'\n{more}",
            ca.display()
        );
        fs::write(self.path("settings.toml"), text).unwrap();
    }

    /// Writes the profile of the lead path, with these fields in its scope.
    pub fn profile(&self, scope: &Value) {
        let mut profile = json!({
            "from": { "provider": "imap", "auth": "ImapBasic", "settings": {
                "preset": "custom", "host": "localhost", "port": self.imap.port().to_string(), "accountEmail": OLD } },
            "to": { "provider": "graph", "auth": "GraphAppOAuth", "settings": {
                "tenantId": FakeGraph::TENANT, "clientId": FakeGraph::CLIENT, "accountEmail": NEW } },
            "scope": { "pairs": [ { "sourceMailbox": OLD, "destMailbox": NEW } ] }
        });
        for (key, value) in scope.as_object().unwrap() {
            profile["scope"][key] = value.clone();
        }
        fs::write(self.path("profile.json"), profile.to_string()).unwrap();
    }

    /// Mail in the Inbox at the source, one for each number.
    pub fn mail(&self, numbers: std::ops::RangeInclusive<u32>) {
        for n in numbers {
            self.append("INBOX", n, DATE);
        }
    }

    pub fn append(&self, folder: &str, n: u32, date: &str) {
        let id = format!("<{n}@old.example.com>");
        let mime = message(Some(&id), &format!("Subject {n}"), "body", &[]);
        self.imap.append(OLD, folder, "\\Seen", date, &mime);
    }

    /// Message ids in a folder at the destination.
    pub fn arrived(&self, folder: &[&str]) -> usize {
        self.graph.folder(NEW, folder).len()
    }

    /// The first column of the first row, as text.
    pub async fn sql(&self, statement: &str) -> String {
        let text = format!("select v::text from ({statement}) as t(v)");
        let found: Option<String> = sqlx::query_scalar(AssertSqlSafe(text))
            .fetch_one(&self.pool)
            .await
            .unwrap();
        found.unwrap_or_default()
    }

    pub async fn change(&self, statement: &str) {
        let done = sqlx::raw_sql(AssertSqlSafe(statement.to_owned()));
        done.execute(&self.pool).await.unwrap();
    }

    /// A job of somebody else in the same tenant, with one item that waits. Returns the job.
    /// `dest`: its destination mailbox.
    pub async fn other_job(&self, dest: &str) -> Uuid {
        let job = Uuid::now_v7();
        self.change(&format!(
            "insert into tenants (id, name) select gen_random_uuid(), 'default' where not exists (select from tenants);
             insert into jobs (id, tenant_id, status, run_no, from_provider, to_provider)
                 select '{job}', id, 'Running', 1, 'imap', 'graph' from tenants;
             insert into mailboxes (id, job_id, position, source_account, dest_account)
                 values (gen_random_uuid(), '{job}', 1, 'b@old.example.com', '{dest}');"
        ))
        .await;
        let enqueue = include_str!("../../../engine/src/sql/enqueue_run.sql");
        sqlx::query(enqueue)
            .bind(job)
            .bind(1)
            .execute(&self.pool)
            .await
            .unwrap();
        job
    }
}

#[derive(Debug)]
pub struct Output {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Output {
    /// Fails unless standard output is exactly one JSON value with one line end after it.
    pub fn json(&self) -> Value {
        assert!(
            self.out.ends_with('\n') && !self.out.ends_with("\n\n"),
            "{self:?}"
        );
        let value = serde_json::from_str(&self.out);
        assert!(value.is_ok(), "{self:?}");
        value.unwrap()
    }

    #[track_caller]
    pub fn exits(self, code: i32) -> Self {
        assert_eq!(self.code, code, "{self:?}");
        self
    }

    /// The id that `run` prints on standard error.
    pub fn id(&self) -> String {
        let mut lines = self.err.lines();
        let line = lines.find_map(|line| line.strip_prefix("Migration "));
        assert!(line.is_some(), "{self:?}");
        line.unwrap().to_owned()
    }
}

/// A program that runs. Its result comes with `end`.
pub struct Running {
    child: Child,
    result: Option<PathBuf>,
}

impl Running {
    pub fn interrupt(&self) {
        let pid = self.child.id().to_string();
        let sent = Command::new("kill").args(["-INT", &pid]).status();
        assert!(sent.unwrap().success());
    }

    pub fn end(self) -> Output {
        let done = self.child.wait_with_output().unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        let out = match self.result {
            // No file when the test took the output away.
            Some(file) => fs::read(file).unwrap_or_default(),
            None => done.stdout,
        };
        let output = Output {
            code: done.status.code().unwrap_or(-1),
            out: text(out),
            err: text(done.stderr),
        };
        // No secret is ever shown. The text here must not show it either.
        for secret in [PASSWORD, FakeGraph::SECRET, TEST_KEY] {
            let hidden = !output.out.contains(secret) && !output.err.contains(secret);
            assert!(hidden, "a secret is in the output");
        }
        output
    }
}

/// Without the settings of this computer, in `folder`, with nobody at the keyboard.
fn command(program: impl AsRef<Path>, folder: &Path, env: &[(&str, &str)]) -> Command {
    let mut command = Command::new(program.as_ref());
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("EMAIGRATOR_") {
            command.env_remove(name);
        }
    }
    command
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(env.iter().copied());
    command
}

/// Runs the command line against the fakes, with the settings file, the profile and both secrets. `env` wins over these:
/// an empty value takes one away.
pub fn cli(fakes: &Fakes, args: &[&str], env: &[(&str, &str)]) -> Output {
    start(fakes, args, env).end()
}

/// The addresses of the fakes cannot come from outside, on purpose. So this starts the test program again, and
/// `child_entry` calls the command line.
pub fn start(fakes: &Fakes, args: &[&str], env: &[(&str, &str)]) -> Running {
    let result = fakes.path(&format!("out-{}", Uuid::now_v7()));
    let program = std::env::current_exe().unwrap();
    let profile = fakes.path("profile.json");
    let mut all = vec!["emaigrator"];
    // A command with an id needs no profile.
    if !args.contains(&"--id") {
        all.extend(["--profile", profile.to_str().unwrap()]);
    }
    all.extend(args);
    let child = command(program, &fakes.folder, &[])
        .args(["common::child_entry", "--exact", "--nocapture"])
        .env("CLI_CHILD_ARGS", json!(all).to_string())
        .env("CLI_CHILD_OUT", &result)
        .env("CLI_CHILD_URL", fakes.graph.urls().graph)
        .env("EMAIGRATOR_CONFIG", fakes.path("settings.toml"))
        .env("EMAIGRATOR_SECRET_FROM", PASSWORD)
        .env("EMAIGRATOR_SECRET_TO", FakeGraph::SECRET)
        .envs(env.iter().copied())
        .spawn();
    Running {
        child: child.unwrap(),
        result: Some(result),
    }
}

/// The real program, for what needs no fake Microsoft 365.
pub fn program(folder: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let child = command(env!("CARGO_BIN_EXE_emaigrator"), folder, env)
        .args(args)
        .spawn();
    let running = Running {
        child: child.unwrap(),
        result: None,
    };
    running.end()
}

/// Not a test: the child that `start` starts.
#[test]
fn child_entry() {
    let Ok(args) = std::env::var("CLI_CHILD_ARGS") else {
        return;
    };
    let args: Vec<String> = serde_json::from_str(&args).unwrap();
    let args = args.into_iter().map(Into::into).collect();
    let url = std::env::var("CLI_CHILD_URL").unwrap();
    let urls = BaseUrls {
        graph: url.clone(),
        graph_login: url.clone(),
        google: url.clone(),
        google_token: url,
    };
    // The test runner writes to standard output too.
    let mut out = File::create(std::env::var_os("CLI_CHILD_OUT").unwrap()).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let code = runtime.block_on(async {
        let stop = cli::stop_on_signal();
        cli::run(args, urls, &mut out, &mut std::io::stderr(), stop).await
    });
    std::process::exit(code.into());
}

// ---------- the mailbox of the lead path ----------

/// In the body and in the attachment of every message.
pub const BODY: &str = "body-canary-7319";
/// `INTERNALDATE` is on the next day in UTC, and the header `Date` of `message` is years away.
const RECEIVED: [&str; 2] = ["-Jan-2026 23:30:", " -0800"];

/// Source folder, its attributes, how many messages it holds, and where they land.
type LeadFolder = (&'static str, &'static str, u32, &'static [&'static str]);

/// The last one may have another name at the source.
const LEAD: [LeadFolder; 7] = [
    ("INBOX", "", 10, &["Inbox"]),
    ("INBOX/Projects", "", 3, &["Inbox", "Projects"]),
    ("Projects", "\\Noselect", 0, &["Projects"]),
    ("Projects/2024", "", 0, &["Projects", "2024"]),
    ("Projects/2024/Q1", "", 4, &["Projects", "2024", "Q1"]),
    ("Sent", "\\Sent", 2, &["Sent Items"]),
    ("Grüße", "", 1, &["Grüße"]),
];

/// Of message 1 to 20, in the order of `LEAD`. 2 has none, 3 and 4 share one (R-8), and so do 5 and 18, in two folders.
fn lead_id(n: u32) -> Option<String> {
    let number = match n {
        2 => return None,
        4 => 3,
        18 => 5,
        n => n,
    };
    Some(format!("<lead-{number}@old.example.com>"))
}

/// Message `n` as the source has it. The attachment of message 1 has 6,000,000 bytes, too many for one request.
pub fn lead_message(n: u32) -> Vec<u8> {
    let size = if n == 1 { 6_000_000 } else { 200 };
    let file = format!("file-{n}.bin");
    let text = lead_text(n, &[(&file, size)]);
    // Each line of the file is another one, so that no two pieces of it look the same.
    let full = "x".repeat(74);
    let lines = text.split("\r\n").enumerate().map(|(at, line)| {
        if line == full {
            format!("{BODY}{at:058}")
        } else {
            line.to_owned()
        }
    });
    lines.collect::<Vec<_>>().join("\r\n").into_bytes()
}

fn lead_text(n: u32, files: &[(&str, usize)]) -> String {
    let (id, subject) = (lead_id(n), format!("subject-canary-{n}"));
    let mime = message(id.as_deref(), &subject, &format!("{BODY} Grüße {n}"), files);
    String::from_utf8(mime).unwrap()
}

/// Puts the 20 messages into the old mailbox. Those with an even number are read.
pub fn lead_mailbox(fakes: &Fakes) {
    lead_mailbox_with(fakes, "Grüße");
}

/// `last`: the name of the last folder at the source.
pub fn lead_mailbox_with(fakes: &Fakes, last: &str) {
    let mut n = 0;
    for (folder, attributes, count, _) in LEAD {
        let folder = if folder == "Grüße" { last } else { folder };
        fakes.imap.add_folder(OLD, folder, attributes);
        for _ in 0..count {
            n += 1;
            let flags = if n % 2 == 0 { "\\Seen" } else { "" };
            let date = format!("{n:02}{}{n:02}{}", RECEIVED[0], RECEIVED[1]);
            fakes
                .imap
                .append(OLD, folder, flags, &date, &lead_message(n));
        }
    }
}

/// Every message is at the destination once, in its folder, with its own date, read state, bytes and attachment, and
/// the mailbox holds nothing else. The source is as it was.
#[track_caller]
pub fn assert_complete(fakes: &Fakes) {
    // Before the messages: a folder that is missing has none.
    let empty =
        ["Drafts", "Deleted Items", "Junk Email", "Outbox"].map(|name| vec![name.to_owned()]);
    let lead = LEAD.map(|(.., path)| path.iter().map(|&name| name.to_owned()).collect());
    let mut folders = [&empty[..], &lead[..]].concat();
    folders.sort();
    assert_eq!(fakes.graph.folders(NEW), folders);
    for [folder] in empty.map(|path| <[String; 1]>::try_from(path).unwrap()) {
        assert_eq!(fakes.arrived(&[&folder]), 0, "{folder}");
    }

    let mut n = 0;
    for (.., count, path) in LEAD {
        let mut arrived = fakes.graph.folder(NEW, path);
        // The dates grow with the number.
        arrived.sort_by(|a, b| a.received.cmp(&b.received));
        let seen: Vec<_> = arrived
            .iter()
            .map(|mail| {
                let (received, id) = (mail.received.clone(), mail.internet_message_id.clone());
                (received.unwrap(), id, mail.read, mail.attachments.clone())
            })
            .collect();
        let expected: Vec<_> = (n + 1..=n + count)
            .map(|n| {
                let received = format!("2026-01-{:02}T07:30:{n:02}Z", n + 1);
                (
                    received,
                    lead_id(n),
                    n % 2 == 0,
                    vec![format!("file-{n}.bin")],
                )
            })
            .collect();
        assert_eq!(seen, expected, "{path:?}");
        for mail in &arrived {
            n += 1;
            let source = lead_message(n);
            let text = std::str::from_utf8(&source).unwrap();
            let (_, file) = text.split_once(".bin\"\r\n\r\n").unwrap();
            let (file, _) = file.split_once("\r\n--").unwrap();
            // The large file goes by itself, and the rest is the message without it.
            let mime = if n == 1 {
                lead_text(n, &[]).into_bytes()
            } else {
                source.clone()
            };
            // Not `assert_eq`: it would print millions of bytes.
            assert!(mail.mime == mime, "the bytes of message {n}");
            assert!(
                mail.contents == [file.as_bytes()],
                "the file of message {n}"
            );
        }
    }
    assert_eq!(n, 20);

    let is_marking = |line: &String| line.contains("BODY[");
    assert!(
        !fakes.imap.commands().iter().any(is_marking),
        "the source shows read mail"
    );
    let open = fakes.graph.most_open_requests();
    assert!(open <= 4, "{open} requests at once");
}

impl Running {
    /// SIGKILL. Returns when the process is gone.
    pub fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}
