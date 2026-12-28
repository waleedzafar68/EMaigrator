//! The recorded run between two real mailboxes, the old one at `WorkMail` or at another IMAP server. Needs the variables
//! of `scripts/live/env.example`, a PostgreSQL server in `TEST_DATABASE_URL`, and a count of both sides:
//!
//! `python3 scripts/live/count.py source`
//! `python3 scripts/live/count.py dest`
//! `cargo nextest run -p emaigrator --test live --run-ignored only --no-capture`
//!
//! It prints numbers and `folder-NN` only. What the program says goes into files in `LIVE_DIR`, with names and the id.

use std::{
    cell::Cell,
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use url::Url;

/// The crash comes when so many messages are done.
const KILL_AT: u64 = 300;
/// The exit code of the program when it cannot reach a server.
const UNREACHABLE: i32 = 3;
/// So long a command that cannot reach a server is tried again.
const PATIENCE: Duration = Duration::from_mins(1);

/// An error is a text of ours: an error of a library can hold a name or an address.
type Done<T> = Result<T, String>;

#[test]
#[ignore = "needs two real mailboxes, see the head of the file"]
fn g131_live_to_microsoft_365() -> Done<()> {
    let live = Live::prepare()?;
    let source = Source::read(&live.dir)?;
    println!(
        "source by count.py: folders {}, messages {}, megabytes {:.1}",
        source.expected.len(),
        source.messages(),
        source.megabytes
    );
    must_be_empty(&live.dir)?;

    for side in ["from", "to"] {
        let args = ["connect", "test", "--side", side, "--json"];
        let found = live.json(&format!("connect-{side}"), &args, &[0])?;
        let messages = found["messageCount"].as_u64();
        println!(
            "connection test {side}: folders {}, messages {}",
            found["folderCount"],
            messages.map_or("not counted".to_owned(), |n| n.to_string())
        );
    }
    let found = live.json("preflight", &["preflight", "--json"], &[0, 4])?;
    let estimate = &found["estimate"];
    println!(
        "pre-flight: folders {}, messages {}, issues {}",
        estimate["folderCount"],
        estimate["messageCount"],
        found["issues"].as_array().map_or(0, Vec::len)
    );

    let began = Instant::now();
    let args = ["run", "--accept-fixes", "--json", "--verbose"];
    let id = live.crash(live.start("run", &args)?)?;
    let killed = live.status(&id)?;
    println!("killed: {killed}");

    let args = ["resume", "--id", &id, "--json", "--verbose"];
    let first = Numbers::of(&live.json("resume", &args, &[0, 6])?)?;
    let minutes = began.elapsed().as_secs_f64() / 60.0;
    println!("after resume: {first}");
    #[expect(clippy::cast_precision_loss, reason = "a number for people")]
    let speed = first.migrated as f64 / minutes;
    println!(
        "took {minutes:.1} minutes, with the wait after the crash: messages per minute {speed:.0}, megabytes per minute \
         {:.1}, answers 429: {}",
        source.megabytes / minutes,
        live.throttled()?
    );

    let report = live.dir.join("report.csv");
    let file = report.to_str().ok_or("LIVE_DIR is no UTF-8")?;
    // The program keeps the mode of a file that is there.
    live.file("report.csv", false)?;
    live.run("report", &["report", "--id", &id, "--out", file], &[0])?;
    let strange = source.compare(&report)?;

    let again = Numbers::of(&live.json("again", &args[..4], &[0, 6])?)?;
    println!("second run: {again}");
    println!("commands tried again: {}", live.failed.get());

    let mut wrong = strange;
    let mut must = |good: bool, text: &str| {
        if !good {
            wrong.push(text.to_owned());
        }
    };
    must(killed.migrated < source.messages(), "the crash came late");
    must(
        first.status == "Completed" && again.status == "Completed",
        "a run is not completed",
    );
    must(first.failed == 0 && again.failed == 0, "messages failed");
    must(first.pending == 0, "messages are left");
    must(
        first.migrated == source.messages(),
        "the total is not right",
    );
    must(
        again.migrated == 0 && again.skipped == source.messages(),
        "the second run did not skip every message",
    );
    if wrong.is_empty() {
        println!("RESULT: good. Now count.py dest, count.py compare and count.py source");
        Ok(())
    } else {
        Err(wrong.join("; "))
    }
}

#[test]
fn only_listed_messages_make_the_destination_full() {
    let dir = std::env::temp_dir().join(format!("emaigrator-live-{}", uuid::Uuid::now_v7()));
    fs::create_dir(&dir).unwrap();
    let count = |side: &str, second: u8, messages: Value| {
        // As a hidden folder of Exchange: it says 4 items, whatever it lists.
        let folders = json!([{ "path": ["x"], "hidden": true, "says": 4, "messages": messages }]);
        let count =
            json!({ "counted": format!("2026-01-05 10:00:0{second} UTC"), "folders": folders });
        fs::write(dir.join(format!("{side}.json")), count.to_string()).unwrap();
    };
    let says = |text: &str| must_be_empty(&dir).unwrap_err().contains(text);

    count("source", 5, json!([["a"]]));
    assert!(says("dest.json is missing: run count.py dest"));
    count("dest", 4, json!([]));
    assert!(says(
        "dest.json is older than source.json: run count.py dest"
    ));
    count("dest", 5, json!([]));
    must_be_empty(&dir).unwrap();
    count("dest", 6, json!([["a"]]));
    assert!(says(
        "found 1 messages at the destination, so nothing was copied"
    ));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_old_mailbox_is_at_one_server() {
    let old = |filled: &[(&str, &str)]| {
        let filled: BTreeMap<_, _> = filled.iter().copied().collect();
        Old::read(|name| filled.get(name).map(ToString::to_string))
    };
    let workmail = [
        ("LIVE_WORKMAIL_REGION", "eu-west-1"),
        ("LIVE_WORKMAIL_ACCOUNT", "a@example.com"),
        ("LIVE_WORKMAIL_PASSWORD", "x"),
    ];
    let imap = [
        ("LIVE_IMAP_HOST", "localhost"),
        ("LIVE_IMAP_ACCOUNT", "b@example.com"),
        ("LIVE_IMAP_PASSWORD", "y"),
    ];

    let found = old(&workmail).unwrap();
    let preset =
        json!({ "preset": "workmail", "region": "eu-west-1", "accountEmail": "a@example.com" });
    assert_eq!(
        (found.server, found.settings, found.imap.as_str()),
        ("WorkMail", preset, "")
    );
    // Empty values, as in the example file, are none.
    let found = old(&[&imap[..], &[("LIVE_WORKMAIL_REGION", "")]].concat()).unwrap();
    let custom = json!({ "preset": "custom", "host": "localhost", "port": "993", "accountEmail": "b@example.com" });
    assert_eq!((found.settings, found.password.as_str()), (custom, "y"));
    assert_eq!(
        found.imap,
        "[imap]\nallowed_private_hosts = [\"localhost\"]\nallowed_ports = [993]\n"
    );
    let more = [
        ("LIVE_IMAP_PORT", "1993"),
        ("LIVE_IMAP_CA_FILE", "/a b/ca.pem"),
    ];
    let found = old(&[&imap[..], &more].concat()).unwrap();
    assert_eq!(found.settings["port"], "1993");
    assert!(
        found
            .imap
            .ends_with("allowed_ports = [1993]\nextra_ca_file = \"/a b/ca.pem\"\n")
    );

    for filled in [&[][..], &[&workmail[..], &imap].concat()] {
        let error = old(filled).err().unwrap();
        for (name, _) in workmail.iter().chain(&imap) {
            assert!(error.contains(name), "{error}");
        }
    }
    assert_eq!(
        old(&imap[..1]).err().unwrap(),
        "missing variables: LIVE_IMAP_ACCOUNT, LIVE_IMAP_PASSWORD"
    );
    for port in ["imap", "0", "65536", "+993", "000993"] {
        let wrong = [&imap[..], &[("LIVE_IMAP_PORT", port)]].concat();
        assert!(old(&wrong).err().unwrap().contains("LIVE_IMAP_PORT"));
    }
}

/// The old mailbox, from exactly one of the two groups of variables.
struct Old {
    server: &'static str,
    account: String,
    password: String,
    /// `from.settings` of the profile.
    settings: Value,
    /// The section `[imap]` of the settings file.
    imap: String,
}

impl Old {
    fn read(value: impl Fn(&str) -> Option<String>) -> Done<Self> {
        const WORKMAIL: [&str; 3] = [
            "LIVE_WORKMAIL_REGION",
            "LIVE_WORKMAIL_ACCOUNT",
            "LIVE_WORKMAIL_PASSWORD",
        ];
        const IMAP: [&str; 3] = ["LIVE_IMAP_HOST", "LIVE_IMAP_ACCOUNT", "LIVE_IMAP_PASSWORD"];
        let value = |name: &str| value(name).filter(|value| !value.is_empty());
        let used = |names: [&str; 3]| names.into_iter().any(|name| value(name).is_some());
        let workmail = used(WORKMAIL);
        if workmail == used(IMAP) {
            return Err(format!(
                "{} filled in. Fill in exactly one group: {}, or {}",
                if workmail {
                    "both old mailboxes are"
                } else {
                    "no old mailbox is"
                },
                WORKMAIL.join(", "),
                IMAP.join(", ")
            ));
        }
        let names = if workmail { WORKMAIL } else { IMAP };
        let [Some(place), Some(account), Some(password)] = names.map(value) else {
            let missing = names.into_iter().filter(|name| value(name).is_none());
            let missing = missing.collect::<Vec<_>>().join(", ");
            return Err(format!("missing variables: {missing}"));
        };
        let (server, settings, imap) = if workmail {
            let settings =
                json!({ "preset": "workmail", "region": place, "accountEmail": account });
            ("WorkMail", settings, String::new())
        } else {
            // One to five digits, as count.py wants it: parse() alone would also take "+993".
            let digits =
                |port: &String| port.len() < 6 && port.bytes().all(|byte| byte.is_ascii_digit());
            let port = value("LIVE_IMAP_PORT")
                .map_or(Some(993), |port| Some(port).filter(digits)?.parse().ok());
            let port = port.filter(|port: &u16| *port > 0);
            let port = port.ok_or("LIVE_IMAP_PORT is no number from 1 to 65535")?;
            let authority =
                value("LIVE_IMAP_CA_FILE").map(|file| format!("extra_ca_file = {}\n", json!(file)));
            // The person named this server, so it may be on this computer.
            let imap = format!(
                "[imap]\nallowed_private_hosts = [{}]\nallowed_ports = [{port}]\n{}",
                json!(place),
                authority.unwrap_or_default()
            );
            let settings = json!({
                "preset": "custom", "host": place, "port": port.to_string(), "accountEmail": account });
            ("the server of LIVE_IMAP_HOST", settings, imap)
        };
        Ok(Self {
            server,
            account,
            password,
            settings,
            imap,
        })
    }
}

struct Live {
    dir: PathBuf,
    secrets: [(&'static str, String); 2],
    /// Commands that could not reach a server and were tried again.
    failed: Cell<u32>,
}

impl Live {
    /// Checks everything that a person can forget, then makes a new database, the settings and the profile.
    fn prepare() -> Done<Self> {
        let old = Old::read(|name| std::env::var(name).ok())?;
        let mut missing = Vec::new();
        let mut need = |name| match std::env::var(name) {
            Ok(value) if !value.is_empty() => value,
            _ => {
                missing.push(name);
                String::new()
            }
        };
        let dir = PathBuf::from(need("LIVE_DIR"));
        let (tenant, client) = (need("LIVE_GRAPH_TENANT_ID"), need("LIVE_GRAPH_CLIENT_ID"));
        let new = need("LIVE_GRAPH_ACCOUNT");
        let secrets = [
            ("EMAIGRATOR_SECRET_FROM", old.password),
            ("EMAIGRATOR_SECRET_TO", need("LIVE_GRAPH_CLIENT_SECRET")),
        ];
        let server = need("TEST_DATABASE_URL");
        if !missing.is_empty() {
            return Err(format!("missing variables: {}", missing.join(", ")));
        }

        let mode = fs::metadata(&dir).map(|found| found.permissions().mode() & 0o777);
        if !dir.is_absolute() || mode.ok() != Some(0o700) {
            return Err("LIVE_DIR is no folder with a full path and mode 0700".to_owned());
        }
        let real = dir.canonicalize().map_err(|_| "LIVE_DIR: not found")?;
        if real.ancestors().any(|above| above.join(".git").exists()) {
            return Err("LIVE_DIR is inside a repository".to_owned());
        }
        if dir.join("run.err").exists() {
            return Err(
                "LIVE_DIR holds an earlier run. Keep it as the record and change nothing in it. Empty the \
                 destination, Deleted Items too, take a new LIVE_DIR, then start again with count.py source"
                    .to_owned(),
            );
        }

        let (url, key) = tokio::runtime::Runtime::new()
            .map_err(|_| "no runtime")?
            .block_on(database(&server))?;
        let failed = Cell::new(0);
        let live = Self {
            dir,
            secrets,
            failed,
        };
        let settings = format!(
            "[database]\nurl = {}\n[secrets]\nmaster_key = {}\n{}",
            json!(url),
            json!(key),
            old.imap
        );
        live.write("settings.toml", &settings)?;
        let profile = json!({
            "from": { "provider": "imap", "auth": "ImapBasic", "settings": old.settings },
            "to": { "provider": "graph", "auth": "GraphAppOAuth", "settings": {
                "tenantId": tenant, "clientId": client, "accountEmail": new } },
            // `large` has a run of its own.
            "scope": { "pairs": [ { "sourceMailbox": old.account, "destMailbox": new } ], "excludeFolders": ["large"] }
        });
        live.write("profile.json", &profile.to_string())?;
        println!("old mailbox: at {}", old.server);
        Ok(live)
    }

    fn write(&self, name: &str, text: &str) -> Done<()> {
        // The mode is only for a new file.
        let _ = fs::remove_file(self.dir.join(name));
        let mut file = self.file(name, false)?;
        std::io::Write::write_all(&mut file, text.as_bytes())
            .map_err(|_| format!("cannot write {name}"))
    }

    fn file(&self, name: &str, append: bool) -> Done<File> {
        let mut options = OpenOptions::new();
        let options = options.write(true).create(true).mode(0o600);
        let options = options.append(append).truncate(!append);
        let file = options.open(self.dir.join(name));
        file.map_err(|_| format!("cannot write {name} in LIVE_DIR"))
    }

    fn read(&self, name: &str) -> Done<String> {
        fs::read_to_string(self.dir.join(name))
            .map_err(|_| format!("cannot read {name} in LIVE_DIR"))
    }

    /// Starts the shipped program. The secrets are in its environment, never in an argument.
    fn start(&self, name: &str, args: &[&str]) -> Done<Child> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_emaigrator"));
        for (variable, _) in std::env::vars_os() {
            let variable = variable.to_string_lossy().into_owned();
            if variable.starts_with("EMAIGRATOR_") || variable.starts_with("LIVE_") {
                command.env_remove(variable);
            }
        }
        if !args.contains(&"--id") {
            command.arg("--profile").arg(self.dir.join("profile.json"));
        }
        command
            .args(args)
            .current_dir(&self.dir)
            .env("EMAIGRATOR_CONFIG", self.dir.join("settings.toml"))
            .envs(self.secrets.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stdout(self.file(&format!("{name}.out"), false)?)
            // A second try must not take away what the first one said.
            .stderr(self.file(&format!("{name}.err"), true)?)
            .spawn()
            .map_err(|_| format!("{name}: the program does not start"))
    }

    /// With `--id` a command only reads or goes on, so it may be tried again.
    fn run(&self, name: &str, args: &[&str], good: &[i32]) -> Done<()> {
        let mut failing: Option<Instant> = None;
        loop {
            let ended = self.start(name, args)?.wait();
            let code = ended.ok().and_then(|status| status.code()).unwrap_or(-1);
            if good.contains(&code) {
                return Ok(());
            }
            let since = failing.get_or_insert_with(Instant::now).elapsed();
            if code != UNREACHABLE || !args.contains(&"--id") || since > PATIENCE {
                return Err(format!(
                    "{name} ended with exit code {code}: see {name}.out and {name}.err in LIVE_DIR"
                ));
            }
            self.failed.set(self.failed.get() + 1);
            sleep(Duration::from_secs(1));
        }
    }

    fn json(&self, name: &str, args: &[&str], good: &[i32]) -> Done<Value> {
        self.run(name, args, good)?;
        serde_json::from_str(&self.read(&format!("{name}.out"))?)
            .map_err(|_| format!("{name} printed no JSON"))
    }

    fn status(&self, id: &str) -> Done<Numbers> {
        let args = ["status", "--id", id, "--json"];
        Numbers::of(&self.json("status", &args, &[0])?)
    }

    /// Kills the run in the middle, as a power cut does. Returns the id that it printed.
    fn crash(&self, mut run: Child) -> Done<String> {
        let result = self.middle(&mut run);
        // Also after an error: nobody else would end it. `kill` sends SIGKILL.
        let _ = run.kill();
        let _ = run.wait();
        result
    }

    fn middle(&self, run: &mut Child) -> Done<String> {
        loop {
            sleep(Duration::from_millis(500));
            if let Ok(Some(ended)) = run.try_wait() {
                let code = ended.code().unwrap_or(-1);
                return Err(format!(
                    "the run ended with exit code {code} before {KILL_AT} messages: see run.err in LIVE_DIR"
                ));
            }
            let said = self.read("run.err")?;
            let id = said
                .lines()
                .find_map(|line| line.strip_prefix("Migration "));
            if let Some(id) = id
                && self.status(id)?.migrated >= KILL_AT
            {
                return Ok(id.to_owned());
            }
        }
    }

    /// Answers "too many requests" that the program wrote down.
    fn throttled(&self) -> Done<usize> {
        let said = self.read("run.err")? + &self.read("resume.err")?;
        Ok(said
            .lines()
            .filter(|line| line.contains("status=429"))
            .count())
    }
}

/// A new database on this server, and a random master key. No test drops it: the later passes need it.
async fn database(server: &str) -> Done<(String, String)> {
    let mut url: Url = server.parse().map_err(|_| "TEST_DATABASE_URL: no URL")?;
    let connected = PgConnection::connect(server).await;
    let mut admin = connected.map_err(|_| "TEST_DATABASE_URL: no connection to the server")?;
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let name = format!(
        "emaigrator_live_{}",
        since.map_err(|_| "a wrong clock")?.as_secs()
    );
    let create = format!("create database {name} template template0");
    let made = sqlx::query(AssertSqlSafe(create)).execute(&mut admin).await;
    made.map_err(|_| "TEST_DATABASE_URL: the server makes no database")?;
    let key =
        "select encode(sha256((gen_random_uuid()::text || gen_random_uuid())::bytea), 'base64')";
    let key = sqlx::query_scalar(key).fetch_one(&mut admin).await;
    url.set_path(&name);
    Ok((url.into(), key.map_err(|_| "no random key")?))
}

struct Numbers {
    status: String,
    migrated: u64,
    skipped: u64,
    failed: u64,
    pending: u64,
}

impl Numbers {
    fn of(value: &Value) -> Done<Self> {
        let number = |name: &str| value[name].as_u64().ok_or(format!("no number {name}"));
        Ok(Self {
            status: value["status"].as_str().ok_or("no status")?.to_owned(),
            migrated: number("migrated")?,
            skipped: number("skipped")?,
            failed: number("failed")?,
            pending: number("pending")?,
        })
    }
}

impl std::fmt::Display for Numbers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            status,
            migrated,
            skipped,
            failed,
            pending,
        } = self;
        write!(
            f,
            "{status}, migrated {migrated}, skipped {skipped}, failed {failed}, pending {pending}"
        )
    }
}

/// What `count.py source` or `count.py dest` wrote into `LIVE_DIR`.
fn counted(dir: &Path, side: &str) -> Done<Value> {
    let text = fs::read_to_string(dir.join(format!("{side}.json"))).map_err(|_| {
        format!("{side}.json is missing: run count.py {side}, then start again with this LIVE_DIR")
    })?;
    serde_json::from_str(&text).map_err(|_| format!("{side}.json: no JSON"))
}

/// The connection test cannot say this: its number has hidden items in it, and can be missing.
fn must_be_empty(dir: &Path) -> Done<()> {
    let (source, dest) = (counted(dir, "source")?, counted(dir, "dest")?);
    let when = |count: &Value| count["counted"].as_str().map(str::to_owned);
    if when(&dest).ok_or("dest.json: old")? < when(&source).ok_or("source.json: old")? {
        return Err(
            "dest.json is older than source.json: run count.py dest, then start again with this LIVE_DIR"
                .to_owned(),
        );
    }
    let mut messages = 0;
    for folder in dest["folders"].as_array().ok_or("dest.json: old")? {
        messages += folder["messages"].as_array().ok_or("dest.json: old")?.len();
    }
    if messages > 0 {
        return Err(format!(
            "count.py dest found {messages} messages at the destination, so nothing was copied. Empty all its folders, \
             Deleted Items too. Run count.py dest until it says 0 messages, then start again with this LIVE_DIR"
        ));
    }
    Ok(())
}

/// What `count.py source` found, without the folder `large`.
struct Source {
    /// The number that `count.py` gave the folder, by its path.
    numbers: BTreeMap<String, u64>,
    /// Messages by that number.
    expected: BTreeMap<u64, u64>,
    megabytes: f64,
}

impl Source {
    fn read(dir: &Path) -> Done<Self> {
        let count = counted(dir, "source")?;
        let (mut numbers, mut expected) = (BTreeMap::new(), BTreeMap::new());
        let mut bytes = 0;
        for folder in count["folders"].as_array().ok_or("source.json: old")? {
            // Without a number: `large`, or a folder that cannot hold mail.
            let Some(nr) = folder["nr"].as_u64() else {
                continue;
            };
            let path = folder["path"].as_array().ok_or("source.json: no path")?;
            let mut path: Vec<_> = path.iter().filter_map(Value::as_str).collect();
            // The report has the inbox in capitals, whatever the server says.
            if path.len() == 1 && path[0].eq_ignore_ascii_case("INBOX") {
                path = vec!["INBOX"];
            }
            let messages = folder["messages"].as_array().ok_or("source.json: old")?;
            numbers.insert(path.join("/"), nr);
            *expected.entry(nr).or_default() += messages.len() as u64;
            bytes += messages.iter().filter_map(|m| m[2].as_u64()).sum::<u64>();
        }
        #[expect(clippy::cast_precision_loss, reason = "a number for people")]
        let megabytes = bytes as f64 / 1e6;
        Ok(Self {
            numbers,
            expected,
            megabytes,
        })
    }

    fn messages(&self) -> u64 {
        self.expected.values().sum()
    }

    /// Prints the `Migrated` rows of the report beside the count of the source. Returns what is wrong.
    fn compare(&self, report: &Path) -> Done<Vec<String>> {
        let mut rows = csv::Reader::from_path(report).map_err(|_| "report.csv: cannot be read")?;
        let (mut migrated, mut others) = (BTreeMap::<u64, u64>::new(), BTreeMap::new());
        let mut nowhere = 0;
        for row in rows.records() {
            let row = row.map_err(|_| "report.csv: a row cannot be read")?;
            let [_, _, folder, _, status, code, _] = row.iter().collect::<Vec<_>>()[..] else {
                return Err("report.csv: other columns".to_owned());
            };
            if status != "Migrated" {
                *others.entry(format!("{status} {code}")).or_insert(0_u64) += 1;
            } else if let Some(nr) = self.numbers.get(folder) {
                *migrated.entry(*nr).or_default() += 1;
            } else {
                nowhere += 1;
            }
        }
        let mut wrong = Vec::new();
        for (nr, source) in &self.expected {
            let rows = migrated.get(nr).copied().unwrap_or_default();
            println!("folder-{nr:02} source {source}, Migrated rows {rows}");
            if rows != *source {
                wrong.push(format!("folder-{nr:02} is not right"));
            }
        }
        for (what, rows) in others {
            println!("other rows: {} {rows}", what.trim_end());
        }
        if nowhere > 0 {
            wrong.push(format!(
                "{nowhere} rows are in folders that count.py did not see"
            ));
        }
        Ok(wrong)
    }
}
