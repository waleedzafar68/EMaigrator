//! The command line from outside: exit codes, both outputs, the servers and the database.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};

use clap::CommandFactory;
use common::{DATE, Fakes, NEW, OLD, Output, PASSWORD, TEST_KEY, cli, fakes, program, start};
use emaigrator::{
    build::build,
    cli::{Cli, Exit},
    output::{Checked, Connected, Console, Ended, Numbers, Outcome, State},
    profile::Profile,
    prompt::key_file,
    settings::load_from,
};
use emaigrator_connectors::BaseUrls;
use emaigrator_core::{
    ErrorCode, Estimate, FolderPath, Issue, IssueType, JobStatus, Plan, Probe, RemediationAction,
    Severity, Side,
};
use emaigrator_testkit::{FakeGraph, Fault};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const INBOX: &[&str] = &["Inbox"];
const JOBS: &str = "select count(*) from jobs";
const SECRETS: &str = "select count(*) from credentials";

/// A database that is up to date, with 20 messages at the source that `run` has copied. Returns the id.
async fn finished() -> (Fakes, String) {
    let fakes = fakes().await;
    fakes.mail(1..=20);
    let id = cli(&fakes, &["run"], &[]).exits(0).id();
    assert_eq!(fakes.arrived(INBOX), 20);
    (fakes, id)
}

/// Waits until this holds, at most 20 s.
async fn until(mut holds: impl AsyncFnMut() -> bool) {
    let since = Instant::now();
    while !holds().await {
        assert!(since.elapsed() < Duration::from_secs(20), "it never came");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g10_preflight_from_the_command_line_ends_with_a_plan() {
    let fakes = fakes().await;
    fakes.mail(1..=20);
    let checked = cli(&fakes, &["preflight", "--json"], &[]).exits(0).json();
    assert_eq!(checked["estimate"]["messageCount"], 20);
    assert_eq!(checked["estimate"]["mailboxCount"], 1);
    assert_eq!(checked["issues"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn g69_zero_or_mismatched_pairs_stop_before_the_database() {
    let fakes = fakes().await;
    cli(&fakes, &["migrate"], &[]).exits(0);
    let pair = |source, dest| json!({ "sourceMailbox": source, "destMailbox": dest });
    let (b, y) = ("b@old.example.com", "y@new.example.com");
    for pairs in [
        json!([]),
        json!([pair(b, NEW)]),
        json!([pair(OLD, y)]),
        // Whose password would be the one of the connection?
        json!([pair(b, NEW), pair("c@old.example.com", y)]),
        json!([pair(OLD, NEW), pair("A@OLD.example.com", y)]),
        json!([pair(OLD, NEW), pair(b, "")]),
        json!([pair(OLD, NEW), pair("no address", y)]),
    ] {
        fakes.profile(&json!({ "pairs": pairs }));
        for command in ["run", "preflight"] {
            let refused = cli(&fakes, &[command], &[]).exits(7);
            assert!(refused.err.contains("scope.pairs"), "{refused:?}");
            assert!(!refused.err.contains("no address"), "{refused:?}");
        }
    }
    assert_eq!(fakes.sql(JOBS).await, "0");
    assert_eq!(fakes.imap.commands().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn g70_the_report_holds_every_row() {
    let (fakes, id) = finished().await;
    let shown = cli(&fakes, &["report", "--id", &id], &[]).exits(0);
    // An older file is replaced, not continued.
    fs::write(fakes.path("r.csv"), "old\n".repeat(1000)).unwrap();
    let silent = cli(&fakes, &["report", "--id", &id, "--out", "r.csv"], &[]).exits(0);
    assert_eq!(silent.out, "");
    let report = fs::read_to_string(fakes.path("r.csv")).unwrap();
    assert_eq!(report, shown.out);
    let lines: Vec<_> = report.lines().collect();
    assert_eq!(lines.len(), 21);
    let header = "messageId,date,sourceFolder,destFolder,status,errorCode,size";
    assert_eq!(lines[0], header);
    let copied = lines.iter().filter(|line| line.contains(",Migrated,"));
    assert_eq!(copied.count(), 20);
    let first = lines[1];
    let begin = "1@old.example.com,2026-01-05T10:00:00Z,INBOX,INBOX,Migrated,,";
    let size = first.strip_prefix(begin).unwrap();
    let stored = "select size_bytes from ledger where message_id = '1@old.example.com'";
    assert_eq!(size, fakes.sql(stored).await);
    assert!(size.parse::<u64>().unwrap() > 0);
    // More rows than one page, and what a field must be quoted for.
    fakes
        .change(
            "update ledger set status = 'Failed', error_code = 'graph:gone' where message_id = '2@old.example.com';
             update folders set dest_path = '[\"A\", \"b, \\\"c\\\"\"]';
             insert into ledger (mailbox_id, folder_id, identity_key, source_ref, status, run_no)
                 select f.mailbox_id, f.id, 'more' || n, 'r', 'Skipped', 1 from folders f, generate_series(1, 1000) n",
        )
        .await;
    let report = cli(&fakes, &["report", "--id", &id], &[]).exits(0).out;
    assert_eq!(report.lines().count(), 1021);
    let failed: Vec<_> = report
        .lines()
        .filter(|line| line.contains(",Failed,graph:gone,"))
        .collect();
    let begin = r#"2@old.example.com,2026-01-05T10:00:00Z,INBOX,"A/b, ""c""",Failed,graph:gone,"#;
    let stored = "select size_bytes from ledger where message_id = '2@old.example.com'";
    let size = fakes.sql(stored).await;
    assert_eq!(failed, [format!("{begin}{size}")]);
    let different: BTreeSet<_> = report.lines().filter(|line| line.contains('@')).collect();
    assert_eq!(different.len(), 20);
}

#[tokio::test(flavor = "multi_thread")]
async fn g71_a_file_in_the_current_folder_is_never_read() {
    let (fakes, id) = finished().await;
    let wrong = "[database]\nurl = \"postgres://127.0.0.1:1/none\"\n";
    fs::write(fakes.path("emaigrator.toml"), wrong).unwrap();
    let wrong = r#"{"Infrastructure":{"PostgresConnectionString":"Host=127.0.0.1;Port=1"}}"#;
    fs::write(fakes.path("appsettings.json"), wrong).unwrap();
    let state = cli(&fakes, &["status", "--id", &id, "--json"], &[]).exits(0);
    assert_eq!(state.json()["status"], "Completed");

    let text = fs::read_to_string(fakes.path("settings.toml")).unwrap();
    fs::write(
        fakes.path("typo.toml"),
        text + "[retention]\nlog_dayz = 3\n",
    )
    .unwrap();
    // `--config` wins over the variable.
    let typo = ["status", "--id", &id, "--config", "typo.toml"];
    let refused = cli(&fakes, &typo, &[]).exits(7);
    assert!(refused.err.contains("retention.log_dayz"), "{refused:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn g72_an_unknown_id_ends_within_five_seconds() {
    let fakes = fakes().await;
    cli(&fakes, &["migrate"], &[]).exits(0);
    let id = Uuid::now_v7().to_string();
    for command in ["run", "resume", "reconcile", "status", "report"] {
        let since = Instant::now();
        let refused = cli(&fakes, &[command, "--id", &id], &[]).exits(7);
        assert!(since.elapsed() < Duration::from_secs(5), "{command}");
        let text = format!("ERROR: No migration with id {id}.");
        assert!(refused.err.lines().any(|line| line == text), "{refused:?}");
        assert_eq!(refused.out, "", "{command}");
    }
    // The report of another migration stays as it is.
    fs::write(fakes.path("r.csv"), "mine").unwrap();
    cli(&fakes, &["report", "--id", &id, "-o", "r.csv"], &[]).exits(7);
    assert_eq!(fs::read_to_string(fakes.path("r.csv")).unwrap(), "mine");
    assert_eq!(fakes.sql("select count(*) from work").await, "0");
}

#[test]
fn g73_wrong_usage_exits_2() {
    let id = Uuid::now_v7().to_string();
    let folder = std::env::temp_dir();
    for args in [
        &["explode"][..],
        &["connect", "test", "--side", "sideways"],
        &["connect", "test", "--side", "FROM"],
        &["resume"],
        &["reconcile"],
        &["status"],
        &["report"],
        &["status", "--id", "x"],
        &[],
        &["reconcile", "--id", &id, "--match", "hash"],
        &["run", "--id", &id, "--accept-fixes"],
    ] {
        let refused = program(&folder, args, &[]).exits(2);
        assert!(!refused.err.is_empty(), "{args:?}");
        assert_eq!(refused.out, "", "{args:?}");
    }
    let all = Cli::command();
    let preflight = all.find_subcommand("preflight").unwrap();
    assert_eq!(preflight.get_arguments().count(), 0, "OPS-6");
}

/// The text of every `.rs` file under a folder, by file name.
fn sources(folder: &Path, into: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, into);
        } else if path.extension().is_some_and(|end| end == "rs") {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            into.push((name, fs::read_to_string(path).unwrap()));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g100_one_build_function_puts_the_parts_together() {
    let fakes = fakes().await;
    let settings = load_from(Some(&fakes.path("settings.toml")), []).unwrap();
    let app = build(settings, BaseUrls::default()).await.unwrap();
    app.store.migrate().await.unwrap();
    app.store.ready().await.unwrap();

    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    for (constructor, own) in [
        ("Engine::new(", "engine"),
        ("Connectors::new(", "connectors"),
        ("key_wrapper(", "engine"),
    ] {
        let mut files = Vec::new();
        for name in ["core", "connectors", "engine", "server", "emaigrator"] {
            if name != own {
                sources(&crates.join(name).join("src"), &mut files);
            }
        }
        let found = files
            .iter()
            .flat_map(|(name, text)| text.matches(constructor).map(move |_| name.as_str()));
        assert_eq!(found.collect::<Vec<_>>(), ["build.rs"], "{constructor}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn core_new_15_zero_log_days_stop_every_command() {
    let (fakes, id) = finished().await;
    // Old enough for every sweep.
    fakes
        .change("update jobs set finished_at = now() - interval '10 years'; update ledger set subject = 'old'")
        .await;
    for days in ["0", "-5"] {
        for args in [&["run"][..], &["status", "--id", &id], &["migrate"]] {
            let env = [("EMAIGRATOR_RETENTION__LOG_DAYS", days)];
            let refused = cli(&fakes, args, &env).exits(7);
            assert!(refused.err.contains("retention.log_days"), "{refused:?}");
        }
    }
    let kept = "select count(*) from ledger where subject = 'old'";
    assert_eq!(fakes.sql(kept).await, "20");
    assert_eq!(fakes.sql(JOBS).await, "1");
}

#[tokio::test(flavor = "multi_thread")]
async fn wrk_new_9_reconcile_waits_for_its_own_run() {
    let (fakes, id) = finished().await;
    let before = fakes.sql("select finished_at from jobs").await;
    let ended = cli(&fakes, &["reconcile", "--id", &id, "--json"], &[]).exits(0);
    let expected = json!({
        "mailboxMigrationId": id, "migrated": 0, "skipped": 20, "failed": 0, "pending": 0, "status": "Completed"
    });
    assert_eq!(ended.json(), expected);
    let row = "select run_no || ' ' || mode from jobs";
    assert_eq!(fakes.sql(row).await, "2 reconcile");
    let later = format!("select finished_at > '{before}' from jobs");
    assert_eq!(fakes.sql(&later).await, "true");
    assert_eq!(fakes.arrived(INBOX), 20);
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_new_1_one_reconcile_call_copies_the_new_mail() {
    for command in ["reconcile", "resume"] {
        let (fakes, id) = finished().await;
        fakes.mail(21..=25);
        cli(&fakes, &[command, "--id", &id], &[]).exits(0);
        assert_eq!(fakes.arrived(INBOX), 25, "{command}");
        // The secrets of a finished run do not stay.
        assert_eq!(fakes.sql(SECRETS).await, "0", "{command}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_new_2_reading_commands_take_no_work() {
    let fakes = fakes().await;
    fakes.mail(1..=1);
    cli(&fakes, &["migrate"], &[]).exits(0);
    let other = fakes.other_job("y@new.example.com").await.to_string();
    cli(&fakes, &["status", "--id", &other], &[]).exits(0);
    cli(&fakes, &["report", "--id", &other], &[]).exits(0);
    cli(&fakes, &["connect", "test", "--side", "from"], &[]).exits(0);
    cli(&fakes, &["run"], &[]).exits(0);
    let item = format!("select state || ' ' || attempt from work where job_id = '{other}'");
    assert_eq!(fakes.sql(&item).await, "ready 0");
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_new_3_standard_output_holds_only_the_result() {
    let fakes = fakes().await;
    fakes.mail(1..=20);
    let json = ["--json", "--verbose"];
    let tested = |side| {
        cli(
            &fakes,
            &[&["connect", "test", "--side", side], &json[..]].concat(),
            &[],
        )
    };
    let from = tested("from").exits(0).json();
    assert_eq!(
        from,
        json!({ "ok": true, "folderCount": 1, "messageCount": 20, "errorCode": null })
    );
    assert_eq!(tested("to").exits(0).json()["ok"], true);
    let checked = cli(&fakes, &[&["preflight"], &json[..]].concat(), &[]).exits(0);
    assert_eq!(checked.json()["estimate"]["messageCount"], 20);
    let ran = cli(&fakes, &[&["run"], &json[..]].concat(), &[]).exits(0);
    assert_eq!(
        (&ran.json()["migrated"], &ran.json()["failed"]),
        (&json!(20), &json!(0))
    );
    let id = ran.id();
    let state = cli(&fakes, &[&["status", "--id", &id], &json[..]].concat(), &[]).exits(0);
    assert_eq!(state.json()["mailboxMigrationId"], id);
    let report = cli(&fakes, &["report", "--id", &id, "--verbose"], &[]).exits(0);
    assert!(report.out.starts_with("messageId,date,"), "{report:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_new_4_verbose_turns_the_log_on() {
    let fakes = fakes().await;
    fakes.mail(1..=1);
    for (args, verbose) in [(&["run"][..], false), (&["run", "-v"], true)] {
        let ran = cli(&fakes, args, &[]).exits(0);
        let id = ran.id();
        let place = |text: &str| ran.err.lines().position(|line| line.contains(text));
        let scan = [place("scan"), place("Pre-flight")]
            .into_iter()
            .flatten()
            .min();
        assert!(place(&format!("Migration {id}")) < scan, "{ran:?}");
        let debug = ran.err.lines().filter(|line| line.contains(" DEBUG "));
        let ours = debug.filter(|line| line.contains(" emaigrator")).count();
        assert_eq!(ours > 0, verbose, "{ran:?}");
        assert!(verbose || !ran.err.contains("DEBUG"), "{ran:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_beside_it_keeps_the_metrics_port() {
    let fakes = fakes().await;
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap();
    fakes.settings(&format!("[telemetry]\nmetrics_listen = \"{address}\"\n"));
    cli(&fakes, &["migrate"], &[]).exits(0);
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_new_5_a_database_that_is_down_gives_one_line_and_exit_3() {
    let fakes = fakes().await;
    // Taken and given back, so nobody listens there.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("postgres://postgres@{}/none", port.local_addr().unwrap());
    drop(port);
    let since = Instant::now();
    let env = [("EMAIGRATOR_DATABASE__URL", &url[..])];
    let id = Uuid::now_v7().to_string();
    let down = cli(&fakes, &["status", "--id", &id], &env).exits(3);
    assert!(since.elapsed() < Duration::from_secs(35));
    let errors: Vec<_> = down
        .err
        .lines()
        .filter(|line| line.starts_with("ERROR: "))
        .collect();
    assert_eq!(errors, ["ERROR: The database cannot be reached."]);
    assert!(!down.err.contains("panicked"), "{down:?}");
    assert_eq!(down.out, "");

    let env = [("EMAIGRATOR_SECRETS__MASTER_KEY", "c2hvcnQ=")];
    let broken = cli(&fakes, &["resume", "--id", &id], &env).exits(7);
    assert!(broken.err.contains("secrets.master_key"), "{broken:?}");
    assert!(!broken.err.contains("c2hvcnQ="), "{broken:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_was_reached_is_not_called_away() {
    let fakes = fakes().await;
    let id = Uuid::now_v7().to_string();
    // The database of the tests speaks no TLS.
    for query in [
        "sslmode=require",
        "sslmode=verify-full&sslrootcert=/no/such/file",
    ] {
        let url = format!(
            "{}?{query}",
            fakes.database_url().split('?').next().unwrap()
        );
        let env = [("EMAIGRATOR_DATABASE__URL", &url[..])];
        let refused = cli(&fakes, &["status", "--id", &id], &env).exits(3);
        let text = "ERROR: A secure connection to the database could not be set up.";
        assert!(refused.err.contains(text), "{refused:?}");
        assert!(!refused.err.contains("/no/such"), "{refused:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_database_address_exits_7() {
    let fakes = fakes().await;
    let id = Uuid::now_v7().to_string();
    for (query, hidden) in [
        ("sslmode=requird", "requird"),
        ("port=abc", "abc"),
        ("password=a#b", "a#b"),
        ("connect_timeout=10", "=10"),
    ] {
        let url = format!("postgres://nobody@127.0.0.1:1/private?{query}");
        let env = [("EMAIGRATOR_DATABASE__URL", &url[..])];
        let refused = cli(&fakes, &["status", "--id", &id], &env).exits(7);
        assert!(refused.err.contains("database.url"), "{refused:?}");
        for part in [hidden, "nobody", "127.0.0.1", "private"] {
            assert!(!refused.err.contains(part), "{part}: {refused:?}");
        }
        if query.starts_with("connect_timeout") {
            for name in ["sslmode", "sslrootcert", "options"] {
                assert!(refused.err.contains(name), "{refused:?}");
            }
        }
    }
    let env = [("EMAIGRATOR_IMAP__ALLOWED_PRIVATE_HOSTS", "10.0.0.5")];
    let refused = cli(&fakes, &["status", "--id", &id], &env).exits(7);
    let text = "imap.allowed_private_hosts: must be a host name";
    assert!(refused.err.contains(text), "{refused:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_new_7_run_copies_only_the_dates_and_folders_of_the_profile() {
    let fakes = fakes().await;
    fakes.imap.add_folder(OLD, "Projects", "");
    fakes.imap.add_folder(OLD, "Projects/2024", "");
    for (n, date) in (1..).zip([
        "09-Jan-2026 23:59:59 +0000",
        "09-Jan-2026 23:30:00 -0800",
        "11-Jan-2026 23:59:59 +0000",
        "11-Jan-2026 23:30:00 -0800",
    ]) {
        fakes.append("Projects/2024", n, date);
    }
    fakes.imap.add_folder(OLD, "Projects/2023", "");
    for (n, folder) in [(5, "INBOX"), (6, "Projects/2023")] {
        fakes.append(folder, n, "10-Jan-2026 12:00:00 +0000");
    }
    fakes.profile(&json!({
        "since": "2026-01-10T00:00:00Z", "before": "2026-01-12", "includeFolders": ["Projects/2024", "Projects/2023"],
        "excludeFolders": ["Projects/2023"]
    }));
    let ran = cli(&fakes, &["run", "--json"], &[]).exits(0);
    assert_eq!(ran.json()["migrated"], 2);
    let mail = fakes.graph.folder(NEW, &["Projects", "2024"]);
    let ids: BTreeSet<_> = mail
        .iter()
        .filter_map(|m| m.internet_message_id.as_deref())
        .collect();
    assert_eq!(
        ids,
        BTreeSet::from(["<2@old.example.com>", "<3@old.example.com>"])
    );
    assert_eq!(fakes.arrived(INBOX), 0);
}

/// The mail stands only in a folder below the one that the list names.
#[tokio::test(flavor = "multi_thread")]
async fn ops_new_7_a_folder_list_takes_all_below_its_folders() {
    let below = vec!["Projects".to_owned(), "2024".to_owned()];
    for (list, in_inbox, in_below) in [("excludeFolders", 1, None), ("includeFolders", 0, Some(2))]
    {
        let fakes = fakes().await;
        fakes.imap.add_folder(OLD, "Projects", "");
        fakes.imap.add_folder(OLD, "Projects/2024", "");
        fakes.mail(1..=1);
        for n in 2..=3 {
            fakes.append("Projects/2024", n, DATE);
        }
        fakes.profile(&json!({ list: ["Projects"] }));
        let ran = cli(&fakes, &["run", "--json"], &[]).exits(0);
        let copied = in_inbox + in_below.unwrap_or(0);
        assert_eq!(ran.json()["migrated"], copied, "{list}");
        assert_eq!(fakes.arrived(INBOX), in_inbox, "{list}");
        let made = fakes.graph.folders(NEW).contains(&below);
        let arrived = made.then(|| fakes.arrived(&["Projects", "2024"]));
        assert_eq!(arrived, in_below, "{list}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_new_8_preflight_leaves_no_row_and_no_secret() {
    let fakes = fakes().await;
    fakes.mail(1..=3);
    let nothing = async || {
        assert_eq!(fakes.sql(JOBS).await, "0");
        assert_eq!(fakes.sql(SECRETS).await, "0");
    };
    cli(&fakes, &["preflight"], &[]).exits(0);
    nothing().await;

    let env = [("EMAIGRATOR_SECRET_FROM", "wrong")];
    let refused = cli(&fakes, &["preflight"], &env).exits(3);
    assert!(
        refused.err.contains("The mail server refused the sign-in."),
        "{refused:?}"
    );
    nothing().await;

    // The first one is the count of the connection test, if any. The scan opens the folder.
    fakes
        .imap
        .fault("EXAMINE", 1, Fault::Delay(Duration::from_secs(60)));
    let running = start(&fakes, &["preflight"], &[]);
    let opened = fakes.imap.commands().len();
    until(async || {
        let commands = fakes.imap.commands();
        commands[opened..]
            .iter()
            .any(|line| line.starts_with("EXAMINE"))
    })
    .await;
    assert_eq!(fakes.sql(SECRETS).await, "2");
    running.interrupt();
    let ended = running.end().exits(130);
    assert!(ended.err.contains("ERROR: Cancelled."), "{ended:?}");
    nothing().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_new_14_commands_with_an_id_need_no_profile() {
    let (fakes, id) = finished().await;
    fs::remove_file(fakes.path("profile.json")).unwrap();
    for command in ["status", "report", "resume", "reconcile", "run"] {
        let ended = cli(&fakes, &[command, "--id", &id], &[]).exits(0);
        assert!(!ended.err.to_lowercase().contains("profile"), "{ended:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ops_new_17_no_terminal_and_no_variable_exits_7() {
    let fakes = fakes().await;
    for (side, variable) in [
        ("from", "EMAIGRATOR_SECRET_FROM"),
        ("to", "EMAIGRATOR_SECRET_TO"),
    ] {
        let args = ["connect", "test", "--side", side];
        let refused = cli(&fakes, &args, &[(variable, "")]).exits(7);
        assert!(refused.err.contains(variable), "{refused:?}");
        // Not the error of a question that was asked.
        assert!(
            refused.err.contains("or start in a terminal"),
            "{refused:?}"
        );
        assert_eq!(refused.out, "");
    }
    // That an empty answer is asked again: `prompt::tests`.
}

#[test]
fn ops_new_18_a_mistyped_key_file_is_refused() {
    let wrong = key_file("/no/such/key.json".to_owned()).unwrap_err();
    assert!(!wrong.contains("such"), "{wrong}");
    let json = r#"{"type":"service_account"}"#;
    let path = std::env::temp_dir().join(format!("emaigrator-key-{}.json", Uuid::now_v7()));
    fs::write(&path, json).unwrap();
    let read = key_file(path.to_str().unwrap().to_owned());
    fs::remove_file(path).unwrap();
    assert_eq!(read.unwrap(), json);
    assert_eq!(key_file(json.to_owned()).unwrap(), json);
}

/// The first start with `docker run` ends here, so the text says what to write down.
#[test]
fn a_missing_master_key_is_named_with_both_ways_to_set_a_key() {
    let folder = std::env::temp_dir().join(format!("emaigrator-key-{}", Uuid::now_v7()));
    fs::create_dir(&folder).unwrap();
    let start = "listen = \"127.0.0.1:0\"\n[database]\nurl = \"postgres://127.0.0.1:1/none\"\n";
    let empty = [("EMAIGRATOR_SECRETS__MASTER_KEY", "")];
    for (case, secrets, variable) in [
        ("no section", "", &[][..]),
        ("an empty section", "[secrets]\n", &[]),
        ("an empty variable", "", &empty),
        ("the example file", "[secrets]\nmaster_key = \"\"\n", &[]),
    ] {
        fs::write(folder.join("settings.toml"), format!("{start}{secrets}")).unwrap();
        let env = [&[("EMAIGRATOR_CONFIG", "settings.toml")], variable].concat();
        let refused = program(&folder, &["serve"], &env).exits(7);
        assert_eq!(
            refused.err,
            "ERROR: secrets.master_key: is missing; set it to the base64 of 32 random bytes, or \
             set secrets.mode to AzureKeyVault and secrets.key_url to the address of a key\n",
            "{case}"
        );
    }
    fs::remove_dir_all(&folder).unwrap();
}

/// The program as it is shipped has the key service in it, and says which setting stops its start.
#[test]
fn a_wrong_key_address_stops_the_start_and_is_named() {
    let folder = std::env::temp_dir().join(format!("emaigrator-vault-{}", Uuid::now_v7()));
    fs::create_dir(&folder).unwrap();
    let settings = "listen = \"127.0.0.1:0\"\n[database]\nurl = \"postgres://127.0.0.1:1/none\"\n\
                    [secrets]\nmode = \"AzureKeyVault\"\n";
    let all = [
        "AZURE_CLIENT_ID",
        "AZURE_CLIENT_SECRET",
        "AZURE_FEDERATED_TOKEN_FILE",
        "AZURE_TENANT_ID",
    ];
    // As a compose file passes a variable that nobody set.
    let mut env = all.map(|name| (name, "")).to_vec();
    env.push(("EMAIGRATOR_CONFIG", "settings.toml"));
    let file = |more: &str| fs::write(folder.join("settings.toml"), format!("{settings}{more}"));

    file("key_url = \"not-an-address\"\n").unwrap();
    for command in ["serve", "migrate"] {
        let refused = program(&folder, &[command], &env).exits(7);
        assert!(refused.err.contains("secrets.key_url"), "{refused:?}");
        assert!(!refused.err.contains("secrets.master_key"), "{refused:?}");
        assert!(!refused.err.contains("not-an-address"), "{refused:?}");
    }
    let started = program(&folder, &["serve"], &env).exits(7);
    let lines = started.err + &started.out;
    assert!(lines.contains("managed identity"), "{lines}");

    file("").unwrap();
    let missing = program(&folder, &["serve"], &env).exits(7);
    assert!(
        missing.err.contains("secrets.key_url: is missing"),
        "{missing:?}"
    );

    file("key_url = \"https://test.vault.azure.net/keys/master\"\n").unwrap();
    env[1].1 = "canary-secret";
    let half = program(&folder, &["serve"], &env).exits(7);
    assert!(half.err.contains("AZURE_TENANT_ID"), "{half:?}");
    assert!(!format!("{half:?}").contains("canary-secret"));
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn ops_new_24_the_starter_profile_is_the_lead_path() {
    let folder = std::env::temp_dir().join(format!("emaigrator-new-{}", Uuid::now_v7()));
    fs::create_dir(&folder).unwrap();
    let path = folder.join("p.json");
    let new = ["migration", "new", "-p", "p.json"];
    // Reads no settings: this one would stop every other command.
    let env = [("EMAIGRATOR_CONFIG", "/no/such/file")];
    let made = program(&folder, &new, &env).exits(0);
    assert!(made.err.contains("(owner-only permissions)"), "{made:?}");
    assert_eq!(made.out, "");
    let rights = || fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(rights(), 0o600);
    let text = fs::read_to_string(&path).unwrap();
    let profile: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(profile["from"]["settings"]["preset"], "workmail");
    assert_eq!(profile["to"]["provider"], "graph");
    let checked = Profile::parse(&text).unwrap();
    let (from, to) = (checked.connection(Side::From), checked.connection(Side::To));
    checked.scope(&from.unwrap(), &to.unwrap()).unwrap();

    fs::write(&path, "mine").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let refused = program(&folder, &new, &env).exits(7);
    assert!(
        refused
            .err
            .contains("Refusing to overwrite existing profile"),
        "{refused:?}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
    program(&folder, &[&new[..], &["--force"]].concat(), &env).exits(0);
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
    assert_eq!(rights(), 0o600);
    let nowhere = program(&folder, &new[..2], &env).exits(7);
    assert!(
        nowhere
            .err
            .contains("migration new requires --profile <path>"),
        "{nowhere:?}"
    );
    let no_folder = ["migration", "new", "--profile", "none/p.json"];
    let failed = program(&folder, &no_folder, &env).exits(7);
    assert!(
        failed.err.contains("Could not write profile: "),
        "{failed:?}"
    );
    fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn frozen_exit_codes() {
    use Exit as E;
    let codes = [
        E::Success,
        E::Usage,
        E::Connection,
        E::PreflightBlocked,
        E::Failed,
        E::Partial,
        E::Config,
        E::Cancelled,
    ];
    assert_eq!(codes.map(|exit| exit as u8), [0, 2, 3, 4, 5, 6, 7, 130]);
}

/// A profile of the lead path with one change.
fn profile_with(change: impl FnOnce(&mut Value)) -> String {
    let mut profile = json!({
        "from": { "provider": "imap", "auth": "ImapBasic", "settings": {
            "host": "imap.old.example.com", "port": "993", "accountEmail": OLD } },
        "to": { "provider": "graph", "auth": "GraphAppOAuth", "settings": {
            "tenantId": FakeGraph::TENANT, "clientId": FakeGraph::CLIENT, "accountEmail": NEW } },
        "scope": { "pairs": [ { "sourceMailbox": OLD, "destMailbox": NEW } ] }
    });
    change(&mut profile);
    profile.to_string()
}

/// Reads and checks a whole profile. Every error ends with 7.
fn check(text: &str) -> Result<emaigrator_engine::Scope, String> {
    let checked = Profile::parse(text).and_then(|profile| {
        let from = profile.connection(Side::From)?;
        let to = profile.connection(Side::To)?;
        profile.scope(&from, &to)
    });
    checked.map_err(|failure| {
        assert_eq!(failure.exit, Exit::Config);
        assert!(!failure.text.contains("hunter2"), "{}", failure.text);
        failure.text
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn profile_vectors() {
    let fakes = fakes().await;
    // V4, V11
    let missing = program(&fakes.folder, &["run", "--profile", "nope.json"], &[]).exits(7);
    assert!(
        missing.err.contains("Profile file not found: /"),
        "{missing:?}"
    );
    assert!(missing.err.contains("nope.json"), "{missing:?}");
    let none = program(&fakes.folder, &["run", "--json"], &[]).exits(7);
    let text = "No --profile specified. Pass --profile <path>.";
    assert_eq!(none.json(), json!({ "error": text }));

    // V5, V10
    let broken = check("{ this is not json ").unwrap_err();
    assert!(
        broken.starts_with("Profile file is not valid JSON: "),
        "{broken}"
    );
    assert_eq!(
        check("null").unwrap_err(),
        "Profile file deserialized to null."
    );
    assert!(check("[]").is_err());
    // V6, V7
    for key in [
        "password",
        "Secret",
        "accessToken",
        "apiKey",
        "clientCredential",
        "accountKeyboard",
    ] {
        for side in ["from", "to"] {
            let text = profile_with(|p| p[side]["settings"][key] = json!("hunter2"));
            let refused = check(&text).unwrap_err();
            assert!(
                refused.contains("env") && refused.contains("prompt"),
                "{refused}"
            );
            assert!(refused.contains(&format!("'{key}'")), "{refused}");
        }
    }
    // V8, and names of fields in another letter case
    for auth in ["imapBasic", "IMAPBASIC"] {
        check(&profile_with(|p| p["from"]["auth"] = json!(auth))).unwrap();
    }
    let plain = check(&profile_with(|_| {})).unwrap();
    assert!(!plain.store_subjects);
    let shouted = profile_with(|p| p["storeSubjects"] = json!(true));
    let shouted = [
        "from",
        "provider",
        "auth",
        "scope",
        "pairs",
        "destMailbox",
        "storeSubjects",
    ]
    .iter()
    .fold(shouted, |text, name| {
        text.replace(
            &format!("\"{name}\":"),
            &format!("\"{}\":", name.to_uppercase()),
        )
    });
    assert!(check(&shouted).unwrap().store_subjects);
}

#[test]
fn no_time_is_cut_and_no_field_is_skipped() {
    // Cut to a day, each of these but the first five would leave mail behind without a word.
    for time in [
        "2026-01-10x",
        "2026-02-30",
        "2026-W02-6",
        "2026-010",
        "20260110",
        "2026-01-10T23:59:59",
        "2026-01-10 23:59",
        "2026-01-10T23:59Z",
        "2026-01-10T23:59:59+0000",
        "2026-01-10T23:59:59,5Z",
        "2026-01-10T23:59:60Z",
        "2026-01-10T24:00:00Z",
        "2026-01-10T23:59:59Z or so",
    ] {
        for name in ["since", "before"] {
            let refused = check(&profile_with(|p| p["scope"][name] = json!(time))).unwrap_err();
            let named = format!("Profile: scope.{name}: use a day such as");
            assert!(refused.starts_with(&named), "{refused}");
            assert!(!refused.contains(time), "{refused}");
        }
    }
    for (path, named) in [
        ("", "sinse"),
        ("/from", "from.sinse"),
        ("/to", "to.sinse"),
        ("/scope", "scope.sinse"),
        ("/scope/pairs/0", "scope.pairs.sinse"),
    ] {
        let text = profile_with(|p| p.pointer_mut(path).unwrap()["sinse"] = json!("hunter2"));
        let refused = check(&text).unwrap_err();
        assert_eq!(refused, format!("Profile: {named}: unknown field."));
    }
}

/// JSON itself keeps the last one, and a list or a day before it is lost without a word.
#[test]
fn a_field_that_stands_twice_is_refused() {
    let profile = profile_with(|_| {});
    for (object, name) in [
        ("{", "from"),
        ("\"from\":{", "provider"),
        ("\"settings\":{", "host"),
        ("\"scope\":{", "pairs"),
        ("\"pairs\":[{", "sourceMailbox"),
    ] {
        for first in [name.to_owned(), name.to_uppercase()] {
            let twice = format!("{object}\"{first}\":\"hunter2\",");
            let text = profile.replacen(object, &twice, 1);
            assert_ne!(text, profile);
            let refused = check(&text).unwrap_err();
            assert_eq!(
                refused,
                format!("Profile: {name}: this field stands twice.")
            );
        }
    }
    // The same name in two objects is no fault, and what follows the profile is.
    check(&profile).unwrap();
    let more = check(&format!("{profile} {{}}")).unwrap_err();
    assert!(
        more.starts_with("Profile file is not valid JSON: trailing characters"),
        "{more}"
    );
    // As deep as JSON is read, and one deeper.
    for (deep, problem) in [(126, "x: unknown field."), (127, "recursion limit")] {
        let text = format!("{{\"x\":{}{}}}", "[".repeat(deep), "]".repeat(deep));
        let refused = check(&text).unwrap_err();
        assert!(refused.contains(problem), "{refused}");
    }
}

#[test]
fn a_profile_error_names_the_field_and_not_the_value() {
    type Change = fn(&mut Value);
    // V9: the wrong value is not repeated.
    let number = check(&profile_with(|p| {
        p["from"]["settings"]["port"] = json!(993);
    }))
    .unwrap_err();
    assert!(number.contains("from: expected a string"), "{number}");
    let text = check(&profile_with(|p| p["scope"]["isBatch"] = json!("hunter2"))).unwrap_err();
    assert!(text.contains("scope: expected a boolean"), "{text}");

    for (side, auth, works) in [
        ("from", "ImapOAuthXoauth2", "ImapBasic"),
        ("to", "GraphDelegatedOAuth", "GraphAppOAuth"),
        ("from", "hunter2", "ImapBasic"),
    ] {
        let refused = check(&profile_with(|p| p[side]["auth"] = json!(auth))).unwrap_err();
        assert!(refused.contains(works), "{refused}");
    }
    let unknown = check(&profile_with(|p| p["to"]["provider"] = json!("yahoo"))).unwrap_err();
    assert_eq!(
        unknown,
        "No connector plugin registered for provider 'yahoo'."
    );
    let changes: [(Change, &str); 11] = [
        (|p| p["to"] = p["from"].clone(), "to.provider"),
        (
            |p| p["from"]["settings"]["accountEmail"] = json!(""),
            "from.accountEmail",
        ),
        (
            |p| p["from"]["settings"]["hunter"] = json!("hunter2"),
            "from.hunter: Unknown setting.",
        ),
        (|p| p["scope"] = Value::Null, "scope: expected an object"),
        (
            |p| p["from"] = json!({ "auth": "ImapBasic" }),
            "from: missing field `provider`",
        ),
        (|p| p["scope"]["since"] = json!("hunter2"), "scope.since"),
        (
            |p| {
                p["scope"]["since"] = json!("2026-01-02");
                p["scope"]["before"] = json!("2026-01-02");
            },
            "scope.since: must be earlier than before",
        ),
        (
            |p| p["scope"]["excludeFolders"] = json!(["a//b"]),
            "scope.excludeFolders",
        ),
        (
            |p| p["scope"]["includeFolders"] = json!([1]),
            "scope.includeFolders: expected a list",
        ),
        (
            |p| p["scope"]["excludeFolders"] = json!("hunter2"),
            "scope.excludeFolders: expected a list",
        ),
        (
            |p| p["scope"]["excludeFolders"] = json!([["a", "b\0c"]]),
            "scope.excludeFolders: a folder name holds a NUL",
        ),
    ];
    for (change, expected) in changes {
        let refused = check(&profile_with(change)).unwrap_err();
        assert!(refused.contains(expected), "{expected}: {refused}");
    }
    let scope = check(&profile_with(|p| {
        p["scope"]["includeFolders"] = json!(["Projects/2024", ["A/B", "C"]]);
        p["scope"]["excludeFolders"] = json!(["Projects/2024/Old"]);
        p["scope"]["since"] = json!("2026-01-10");
        p["scope"]["before"] = json!("2026-01-10T23:59:59+02:00");
        p["scope"]["pairs"][0]["sourceMailbox"] = json!(OLD.to_uppercase());
        p["tenantId"] = json!("self-host");
    }))
    .unwrap();
    let path = |names: &[&str]| FolderPath(names.iter().map(|&name| name.to_owned()).collect());
    assert_eq!(
        scope.include,
        [path(&["Projects", "2024"]), path(&["A/B", "C"])]
    );
    assert_eq!(scope.exclude, [path(&["Projects", "2024", "Old"])]);
    let range = [scope.since, scope.before].map(|time| time.unwrap().unix_timestamp());
    // `date -u -r` gives 2026-01-10 00:00:00 and 21:59:59.
    assert_eq!(range, [1_768_003_200, 1_768_082_399]);
}

#[test]
fn a_name_from_a_server_cannot_steer_the_terminal() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        json: false,
        written: false,
    };
    let name = "\u{1b}[2J\r\u{9b}\nERROR: x\u{202e}\u{2066}\u{200f}\u{2028}\u{2029}é";
    console.note(name);
    let plan = Plan {
        issues: vec![Issue {
            id: "i1".into(),
            issue_type: IssueType::FolderTooDeep,
            severity: Severity::Warning,
            mailbox_id: Uuid::nil(),
            path: FolderPath(vec![name.into()]),
            count: None,
            recommended_action: RemediationAction::FlattenFolder,
            options: vec![],
            description: name.into(),
        }],
        ..Plan::default()
    };
    console.result(&Checked::from(&plan)).unwrap();
    let clean =
        "\u{fffd}[2J\u{fffd}\u{fffd}\u{fffd}ERROR: x\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}é";
    assert_eq!(String::from_utf8(err).unwrap(), format!("{clean}\n"));
    let shown = String::from_utf8(out).unwrap();
    assert_eq!(shown.lines().count(), 3, "{shown}");
    assert_eq!(shown.matches(clean).count(), 2, "{shown}");
}

#[test]
fn standard_output_holds_one_json_value_at_most() {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut console = Console {
        out: &mut out,
        err: &mut err,
        json: true,
        written: false,
    };
    console.error("first");
    console.error("second");
    let shown: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(shown, json!({ "error": "first" }));
    assert_eq!(err, b"ERROR: second\n");
}

/// A database that lets no job go.
async fn keeps_its_jobs(fakes: &Fakes) {
    cli(fakes, &["migrate"], &[]).exits(0);
    fakes
        .change(
            "create function no() returns trigger language plpgsql as $$ begin raise exception 'not today'; end $$;
             create trigger no before delete on jobs for each row execute function no();",
        )
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn who_leaves_secrets_behind_says_so_once() {
    let fakes = fakes().await;
    keeps_its_jobs(&fakes).await;
    let later = "The first run that starts 30 days from now or later deletes them.";
    let checked = cli(&fakes, &["preflight", "--json"], &[]).exits(3);
    // The plan is the one value of standard output.
    assert_eq!(checked.json()["issues"], json!([]));
    assert!(checked.err.contains(later), "{checked:?}");

    fakes.imap.add_folder(OLD, "a:b", "");
    fakes.append("a:b", 1, DATE);
    let blocked = cli(&fakes, &["run"], &[]).exits(4);
    assert!(blocked.err.contains(later), "{blocked:?}");
    // That is true for an install that has only the command line.
    let old = "update credentials set created_at = now() - interval '31 days';
               update work set run_at = now() - interval '31 days', lease_until = now() - interval '31 days'";
    fakes.change(old).await;
    let kept = "select count(*) from credentials where created_at < now() - interval '30 days'";
    assert_eq!(fakes.sql(kept).await, "4");
    cli(&fakes, &["preflight"], &[]).exits(3);
    assert_eq!(fakes.sql(kept).await, "0");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_closed_output_does_not_change_the_end_of_a_run() {
    let fakes = fakes().await;
    fakes.mail(1..=3);
    let pipe = fakes.path("pipe");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    let env = [("CLI_CHILD_OUT", pipe.to_str().unwrap())];
    let running = start(&fakes, &["run", "--json"], &env);
    // Opens when the program does, and closes at once.
    drop(fs::File::open(&pipe).unwrap());
    let ended = running.end().exits(0);
    assert!(ended.err.contains("Nobody read the result"), "{ended:?}");
    assert_eq!(fakes.arrived(INBOX), 3);

    let id = ended.id();
    let settings = fakes.path("settings.toml");
    for command in ["report", "status"] {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_emaigrator"))
            .args([command, "--id", &id, "--config"])
            .arg(&settings)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        let done = child.wait_with_output().unwrap();
        let err = String::from_utf8(done.stderr).unwrap();
        assert_eq!(done.status.code(), Some(0), "{err}");
        assert_eq!(err.is_empty(), command == "report", "{err}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_limits_of_the_settings_reach_the_connectors() {
    let fakes = fakes().await;
    // Six requests at once, then five in two seconds. The test sends more than six.
    fakes.settings("[limits]\ngraph_requests_per_10_min = 1500\n");
    let since = Instant::now();
    cli(&fakes, &["connect", "test", "--side", "to"], &[]).exits(0);
    assert!(since.elapsed() > Duration::from_millis(500));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_engine_settings_reach_the_engine() {
    let fakes = fakes().await;
    fakes.settings("[engine]\ncopies_per_mailbox = 3\n");
    fakes.mail(1..=3);
    let slow = Fault::Delay(Duration::from_secs(3));
    fakes.graph.fault("POST /messages", 3, slow);
    cli(&fakes, &["run"], &[]).exits(0);
    assert_eq!(fakes.graph.most_open_requests(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_retention_settings_reach_the_engine() {
    let (fakes, _) = finished().await;
    fakes.settings("[retention]\nledger_days = 1\n");
    // Far from the 90 days of the default.
    fakes
        .change("update jobs set finished_at = now() - interval '2 days'")
        .await;
    let settings = load_from(Some(&fakes.path("settings.toml")), []).unwrap();
    let app = build(settings, fakes.graph.urls()).await.unwrap();
    let stop = CancellationToken::new();
    let run = tokio::spawn(app.engine.run(stop.clone()));
    let rows = "select count(*) from ledger";
    until(async || fakes.sql(rows).await == "0").await;
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[test]
fn texts_of_ops_34() {
    let connected = |tested: Result<Probe, ErrorCode>| Connected::from(&tested).text();
    let probe = |folders, messages| Ok(Probe { folders, messages });
    assert_eq!(
        connected(probe(12, Some(3400))),
        "Connection OK — 12 folders, 3400 messages."
    );
    let part = connected(probe(1240, None));
    assert!(part.contains("at least 1,240 folders"), "{part}");
    assert!(part.contains("Not all was counted in time"), "{part}");
    assert!(connected(probe(999, None)).contains(" 999 "));
    assert!(connected(probe(1_234_567, None)).contains(" 1,234,567 "));
    let failed = |code| connected(Err(ErrorCode::new(code)));
    assert_eq!(
        failed("imap:auth-failed"),
        "Connection FAILED — error: IMAP_AUTH_FAILED."
    );
    assert_eq!(
        failed("odd:thing"),
        "Connection FAILED — error: UNKNOWN_ERROR."
    );

    let mut plan = Plan {
        estimate: Estimate {
            mailbox_count: 1,
            folder_count: 12,
            message_count: 3400,
            total_bytes: 1_000_000,
            estimated_duration_seconds: 9,
        },
        ..Plan::default()
    };
    let head = "Pre-flight: 1 mailbox(es), 12 folders, 3400 messages, 1000000 bytes.";
    assert_eq!(
        Checked::from(&plan).text(),
        format!("{head}\nNo issues found.")
    );
    plan.issues.push(Issue {
        id: "i1".into(),
        issue_type: IssueType::FolderTooDeep,
        severity: Severity::Warning,
        mailbox_id: Uuid::nil(),
        path: FolderPath(["A", "B", "C"].map(Into::into).to_vec()),
        count: None,
        recommended_action: RemediationAction::FlattenFolder,
        options: vec![RemediationAction::FlattenFolder],
        description: "Too deep.".into(),
    });
    let line = "  [Warning] FolderTooDeep: Too deep. → recommended: FlattenFolder (paths: A/B/C)";
    assert_eq!(
        Checked::from(&plan).text(),
        format!("{head}\n1 issue(s):\n{line}")
    );
    let json = serde_json::to_value(Checked::from(&plan)).unwrap();
    let issue = json!({
        "issueType": "FolderTooDeep", "severity": "Warning", "recommendedAction": "FlattenFolder",
        "affectedPaths": [["A", "B", "C"]], "description": "Too deep."
    });
    assert_eq!(json["issues"], json!([issue]));

    let numbers = Numbers {
        id: Uuid::nil(),
        status: JobStatus::Partial,
        migrated: 1,
        skipped: 2,
        failed: 3,
        pending: 4,
    };
    let rest = "00000000-0000-0000-0000-000000000000: status=Partial migrated=1 skipped=2 failed=3 pending=4.";
    assert_eq!(Ended::from(numbers).text(), format!("Run {rest}"));
    assert_eq!(State::from(numbers).text(), format!("Migration {rest}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn run_with_an_open_issue_exits_4_and_writes_nothing() {
    let fakes = fakes().await;
    fakes.imap.add_folder(OLD, "a:b", "");
    fakes.append("a:b", 1, DATE);
    let folders = fakes.graph.folders(NEW);
    let blocked = cli(&fakes, &["run"], &[]).exits(4);
    assert!(blocked.err.contains("--accept-fixes"), "{blocked:?}");
    // The only mailbox needs no name.
    let warned = "IllegalFolderName: The folder name";
    assert!(blocked.err.contains(warned), "{blocked:?}");
    assert_eq!(blocked.out, "");
    let wrote = |request: &&String| request.starts_with("POST") && request.contains("/messages");
    assert_eq!(fakes.graph.requests().iter().filter(wrote).count(), 0);
    assert_eq!(fakes.graph.folders(NEW), folders);
    assert_eq!(fakes.sql(JOBS).await, "0");
    assert_eq!(fakes.sql(SECRETS).await, "0");
    // Only a blocker stops the look before a run.
    cli(&fakes, &["preflight"], &[]).exits(0);

    cli(&fakes, &["run", "--accept-fixes"], &[]).exits(0);
    let mut all = fakes.graph.folders(NEW);
    all.retain(|path| !folders.contains(path));
    let [made] = &all[..] else { panic!("{all:?}") };
    let made: Vec<_> = made.iter().map(String::as_str).collect();
    assert_eq!(fakes.arrived(&made), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocker_stops_the_look_and_the_run() {
    let fakes = fakes().await;
    fakes.mail(1..=1);
    // One byte more than Microsoft 365 takes. Only its size is read.
    fakes
        .imap
        .append(OLD, "INBOX", "", DATE, &vec![b'x'; 150 * 1024 * 1024 + 1]);
    let found = cli(&fakes, &["preflight", "--json"], &[]).exits(4);
    let issues = &found.json()["issues"];
    assert_eq!(issues[0]["issueType"], "MessageTooLarge", "{issues}");
    cli(&fakes, &["run"], &[]).exits(4);
    assert_eq!(fakes.sql(JOBS).await, "0");
    assert_eq!(fakes.arrived(INBOX), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_that_cannot_end_exits_3_with_its_reason() {
    let fakes = fakes().await;
    // Both sides are tested before the scan, the new one last. Then the password changes.
    let slow = Fault::Delay(Duration::from_secs(1));
    fakes.graph.fault("*", 1, slow);
    let running = start(&fakes, &["run"], &[]);
    until(async || !fakes.graph.requests().is_empty()).await;
    fakes.imap.add_user(OLD, "changed");
    let ended = running.end().exits(3);
    let reason = "The pre-flight could not end. The mail server refused the sign-in.";
    assert!(ended.err.contains(reason), "{ended:?}");
    assert_eq!(fakes.sql(JOBS).await, "0");
    assert_eq!(fakes.sql(SECRETS).await, "0");
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_exits_6() {
    let fakes = fakes().await;
    fakes.mail(1..=3);
    fakes.graph.fault("POST /messages", 1, Fault::Status(400));
    let ran = cli(&fakes, &["run", "--json"], &[]).exits(6);
    assert_eq!(ran.json()["failed"], 1);
    assert_eq!(ran.json()["migrated"], 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_exits_5() {
    let fakes = fakes().await;
    fakes.mail(1..=3);
    fakes.graph.fault("POST /messages", 99, Fault::Status(403));
    let ran = cli(&fakes, &["run", "--json"], &[]).exits(5);
    assert_eq!(ran.json()["status"], "Failed");
    let reason = "The app has no permission for this mailbox.";
    assert!(ran.err.contains(reason), "{ran:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_was_left_out_exits_6_with_a_reason() {
    let (fakes, id) = finished().await;
    fakes.imap.answer("EXAMINE", 1, "NO not allowed");
    let ended = cli(&fakes, &["resume", "--id", &id, "--json"], &[]).exits(6);
    assert_eq!(ended.json()["failed"], 0);
    let reason = "The mail server refused a command";
    assert!(ended.err.contains(reason), "{ended:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_waits_for_another_process_says_so() {
    let line = "Waiting: another process works on this mailbox. If it was killed, the wait ends after 60 seconds.";
    let said = |ran: &Output| ran.err.lines().filter(|said| *said == line).count();
    let fakes = fakes().await;
    fakes.mail(1..=3);
    let ran = cli(&fakes, &["run"], &[]).exits(0);
    assert_eq!(said(&ran), 0, "{ran:?}");

    let other = fakes.other_job(NEW).await;
    let held = format!(
        "update work set state = 'leased', lease_token = gen_random_uuid(), attempt = 1,
             lease_until = now() + interval '10 s' where job_id = '{other}'"
    );
    fakes.change(&held).await;
    fakes.mail(4..=5);
    let ran = cli(&fakes, &["run", "--json"], &[]).exits(0);
    assert_eq!(said(&ran), 1, "{ran:?}");
    let ended = ran.json();
    assert_eq!(
        (&ended["migrated"], &ended["pending"]),
        (&json!(2), &json!(0))
    );
    assert_eq!(fakes.arrived(INBOX), 5);
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_exits_130_and_gives_the_lease_back() {
    let fakes = fakes().await;
    fakes.mail(1..=20);
    let slow = Fault::Delay(Duration::from_millis(300));
    fakes.graph.fault("POST /messages", 99, slow);
    let running = start(&fakes, &["run"], &[]);
    until(async || !fakes.graph.folders(NEW).is_empty() && fakes.arrived(INBOX) > 0).await;
    running.interrupt();
    let ended = running.end().exits(130);
    assert!(ended.err.contains("ERROR: Run cancelled."), "{ended:?}");
    let id = ended.id();
    let next = format!("emaigrator resume --id {id}");
    assert!(ended.err.contains(&next), "{ended:?}");
    assert_eq!(ended.out, "");
    let item = "select state from work where kind = 'mailbox'";
    assert_eq!(fakes.sql(item).await, "ready");
    assert!(fakes.arrived(INBOX) < 20);

    // While it is open, `reconcile` would be another kind of run.
    let refused = cli(&fakes, &["reconcile", "--id", &id], &[]).exits(7);
    assert!(refused.err.contains("Running"), "{refused:?}");
    // The secrets are still stored.
    let env = [("EMAIGRATOR_SECRET_FROM", ""), ("EMAIGRATOR_SECRET_TO", "")];
    cli(&fakes, &["resume", "--id", &id], &env).exits(0);
    assert_eq!(fakes.arrived(INBOX), 20);
    assert_eq!(fakes.sql(SECRETS).await, "0");
}

/// The passwords are locked with the old key. Whoever puts it back loses nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_master_key_makes_a_run_wait_and_says_why() {
    let fakes = fakes().await;
    fakes.mail(1..=20);
    let slow = Fault::Delay(Duration::from_millis(300));
    fakes.graph.fault("POST /messages", 99, slow);
    let running = start(&fakes, &["run"], &[]);
    until(async || !fakes.graph.folders(NEW).is_empty() && fakes.arrived(INBOX) > 0).await;
    running.interrupt();
    let id = running.end().exits(130).id();

    let other = "QkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkI=";
    let env = [
        ("EMAIGRATOR_SECRETS__MASTER_KEY", other),
        ("EMAIGRATOR_LISTEN", "127.0.0.1:0"),
    ];
    let why = "secrets.master_key: the stored passwords were locked with another key, put the old key \
               back or add it to secrets.previous_keys";
    let resume = ["resume", "--id", &id];
    for (args, code, line) in [
        (
            &resume[..],
            130,
            format!("the work on a mailbox waits for the key: {why}"),
        ),
        (
            &["serve"],
            0,
            format!("2 stored passwords do not open: {why}"),
        ),
    ] {
        // As after the wait.
        fakes
            .change("update work set last_error = null, run_at = now()")
            .await;
        let waits = start(&fakes, args, &env);
        let error = "select coalesce(last_error, '') from work where kind = 'mailbox'";
        until(async || fakes.sql(error).await == "engine:key-service").await;
        waits.interrupt();
        let ended = waits.end().exits(code);
        assert!(ended.err.contains(&line), "{ended:?}");
        assert_eq!(fakes.sql("select status from jobs").await, "Running");
        assert_eq!(fakes.sql(SECRETS).await, "2");
    }
    fakes
        .change("update jobs set keep_secrets_until = now() + interval '1 day'")
        .await;
    cli(&fakes, &resume, &[]).exits(0);
    assert_eq!(fakes.arrived(INBOX), 20);

    // Passwords of another job are not the business of this one.
    fakes
        .change(
            "with other as (insert into jobs (id, tenant_id, status, run_no)
                 select gen_random_uuid(), tenant_id, 'Draft', 0 from jobs returning id)
             insert into credentials (id, job_id, side, sealed)
                 select gen_random_uuid(), other.id, side, sealed from credentials, other",
        )
        .await;
    // The next run asks for the passwords. First the way that needs none.
    let nobody = [("EMAIGRATOR_SECRET_FROM", ""), ("EMAIGRATOR_SECRET_TO", "")];
    let env = [&env[..], &nobody].concat();
    let asked = cli(&fakes, &resume, &env).exits(7).err;
    let at = |text: &str| asked.find(text).unwrap_or_else(|| panic!("{asked}"));
    let two = format!(" 2 stored passwords do not open: {why}");
    assert!(at(&two) < at("EMAIGRATOR_SECRET_FROM"), "{asked}");
    cli(&fakes, &resume, &nobody).exits(0);
}

/// The state can be read while the key service is away.
#[tokio::test(flavor = "multi_thread")]
async fn status_and_report_need_no_key() {
    let (fakes, id) = finished().await;
    // Refused before anybody is asked.
    let env = [
        ("EMAIGRATOR_SECRETS__MODE", "AzureKeyVault"),
        ("EMAIGRATOR_SECRETS__KEY_URL", "not-an-address"),
    ];
    for command in ["status", "report"] {
        cli(&fakes, &[command, "--id", &id], &env).exits(0);
    }
    cli(&fakes, &["resume", "--id", &id], &env).exits(7);
}

/// The real program with a database that never answers.
#[test]
fn the_program_ends_at_ctrl_c_and_at_sigterm() {
    let id = Uuid::now_v7().to_string();
    let database = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "postgres://postgres@{}/none",
        database.local_addr().unwrap()
    );
    for (signal, command, code, text) in [
        ("-INT", "status", Some(130), "ERROR: Cancelled.\n"),
        (
            "-TERM",
            "reconcile",
            Some(130),
            "ERROR: Reconcile cancelled.\n",
        ),
        // Left alone, or `nohup` would do nothing: here it ends the process.
        ("-HUP", "status", None, ""),
    ] {
        let child = std::process::Command::new(env!("CARGO_BIN_EXE_emaigrator"))
            .args([command, "--id", &id])
            .env("EMAIGRATOR_DATABASE__URL", &url)
            .env("EMAIGRATOR_SECRETS__MASTER_KEY", TEST_KEY)
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // It has begun to ask.
        let _asking = database.accept().unwrap();
        let since = Instant::now();
        let pid = child.id().to_string();
        let sent = std::process::Command::new("kill")
            .args([signal, &pid])
            .status();
        assert!(sent.unwrap().success());
        let ended = child.wait_with_output().unwrap();
        assert_eq!(ended.status.code(), code, "{signal}");
        assert_eq!(String::from_utf8(ended.stderr).unwrap(), text);
        assert!(since.elapsed() < Duration::from_secs(5), "{signal}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_ctrl_c_says_what_may_be_left() {
    let fakes = fakes().await;
    fakes.mail(1..=3);
    let slow = Fault::Delay(Duration::from_secs(5));
    fakes.graph.fault("POST /messages", 1, slow);
    let running = start(&fakes, &["run"], &[]);
    until(async || {
        let asked = fakes.graph.requests();
        asked
            .iter()
            .any(|line| line.starts_with("POST") && line.ends_with("/messages"))
    })
    .await;
    running.interrupt();
    tokio::time::sleep(Duration::from_millis(300)).await;
    running.interrupt();
    let ended = running.end().exits(130);
    let last = ended.err.lines().last().unwrap();
    assert!(
        last.starts_with("Stopped at once, nothing was cleaned up."),
        "{ended:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_c_beside_a_working_process_says_who_goes_on() {
    let fakes = fakes().await;
    fakes.mail(1..=10);
    let slow = Fault::Delay(Duration::from_millis(300));
    fakes.graph.fault("POST /messages", 99, slow);
    let works = start(&fakes, &["run"], &[]);
    until(async || !fakes.graph.folders(NEW).is_empty() && fakes.arrived(INBOX) > 0).await;
    let id = fakes.sql("select id from jobs").await;
    let beside = start(&fakes, &["resume", "--id", &id], &[]);
    tokio::time::sleep(Duration::from_millis(700)).await;
    beside.interrupt();
    let line = "Another process still works on this mailbox.";
    let ended = beside.end().exits(130);
    assert!(ended.err.contains(line), "{ended:?}");
    works.interrupt();
    let alone = works.end().exits(130);
    assert!(!alone.err.contains(line), "{alone:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_migration_goes_on() {
    let fakes = fakes().await;
    fakes.mail(1..=20);
    let slow = Fault::Delay(Duration::from_millis(100));
    fakes.graph.fault("POST /messages", 99, slow);
    let running = start(&fakes, &["run"], &[]);
    until(async || !fakes.graph.folders(NEW).is_empty() && fakes.arrived(INBOX) > 0).await;
    // As the web app does it.
    let settings = load_from(Some(&fakes.path("settings.toml")), []).unwrap();
    let app = build(settings, fakes.graph.urls()).await.unwrap();
    let id: Uuid = fakes.sql("select id from jobs").await.parse().unwrap();
    app.store
        .pause(emaigrator_core::Access::System, id)
        .await
        .unwrap();
    let ended = running.end().exits(6);
    assert!(ended.out.contains("status=Paused"), "{ended:?}");
    let next = format!("emaigrator resume --id {id}");
    assert!(ended.err.contains(&next), "{ended:?}");
    cli(&fakes, &["resume", "--id", &id.to_string()], &[]).exits(0);
    assert_eq!(fakes.arrived(INBOX), 20);
}

#[tokio::test(flavor = "multi_thread")]
async fn migrate_refuses_a_dotnet_database() {
    let fakes = fakes().await;
    fakes
        .change(r#"create table "__EFMigrationsHistory" (id int)"#)
        .await;
    let refused = cli(&fakes, &["migrate"], &[]).exits(7);
    assert!(
        refused.err.contains("needs an empty database"),
        "{refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn migrate_refuses_a_database_of_a_newer_program() {
    let fakes = fakes().await;
    cli(&fakes, &["migrate"], &[]).exits(0);
    fakes
        .change(
            "insert into _sqlx_migrations (version, description, success, checksum, execution_time)
                 values (999, 'x', true, '', 0)",
        )
        .await;
    // Not "Run emaigrator migrate."
    let refused = cli(&fakes, &["migrate"], &[]).exits(3);
    assert!(refused.err.contains("a newer version"), "{refused:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_commands_never_change_the_schema() {
    let fakes = fakes().await;
    let id = Uuid::now_v7().to_string();
    for command in ["status", "report"] {
        let refused = cli(&fakes, &[command, "--id", &id], &[]).exits(3);
        let text = "ERROR: Run emaigrator migrate.";
        assert!(refused.err.lines().any(|line| line == text), "{refused:?}");
    }
    let tables = "select count(*) from pg_tables where schemaname = 'public'";
    assert_eq!(fakes.sql(tables).await, "0");
    // Neither does a connection test: it opens no database at all.
    let nowhere = [("EMAIGRATOR_DATABASE__URL", "postgres://127.0.0.1:1/none")];
    cli(&fakes, &["connect", "test", "--side", "to"], &nowhere).exits(0);
    let wrong = [nowhere[0], ("EMAIGRATOR_SECRET_FROM", "wrong")];
    let refused = cli(&fakes, &["connect", "test", "--side", "from"], &wrong).exits(3);
    assert_eq!(
        refused.out,
        "Connection FAILED — error: IMAP_AUTH_FAILED.\n"
    );
    assert!(
        refused.err.contains("Check the username and the password."),
        "{refused:?}"
    );
}

#[test]
fn version_is_the_one_of_the_workspace() {
    let folder = std::env::temp_dir();
    let shown = program(&folder, &["--version"], &[]).exits(0);
    assert_eq!(
        shown.out,
        format!("emaigrator {}\n", env!("CARGO_PKG_VERSION"))
    );
    let help = program(&folder, &["--help"], &[]).exits(0);
    let about = "emaigrator — non-destructive, idempotent, resumable email migration.";
    assert!(help.out.contains(about), "{help:?}");
}

#[test]
fn no_option_can_carry_a_secret() {
    fn walk(command: &clap::Command, seen: &mut Vec<String>) {
        for argument in command.get_arguments() {
            assert!(!argument.is_positional(), "{argument}");
            seen.extend(argument.get_long().map(str::to_lowercase));
        }
        command.get_subcommands().for_each(|next| walk(next, seen));
    }
    let mut names = Vec::new();
    walk(&Cli::command(), &mut names);
    assert!(names.contains(&"accept-fixes".to_owned()), "{names:?}");
    for name in names {
        for word in ["password", "secret", "token", "credential", "apikey"] {
            assert!(!name.contains(word), "{name}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_job_cancelled_before_its_first_run_exits_7() {
    let fakes = fakes().await;
    cli(&fakes, &["migrate"], &[]).exits(0);
    let id = fakes.other_job(NEW).await.to_string();
    // Its secrets are gone, and none is given: a question for one would end with another text.
    fakes
        .change(&format!(
            "insert into connections (job_id, side, provider, auth, settings)
                 values ('{id}', 'from', 'imap', 'ImapBasic', '{{}}')"
        ))
        .await;
    let env = [("EMAIGRATOR_SECRET_FROM", ""), ("EMAIGRATOR_SECRET_TO", "")];
    for (status, run_no) in [
        ("Cancelled", 0),
        ("Draft", 0),
        ("PreFlight", 0),
        ("AwaitingApproval", 0),
    ] {
        fakes
            .change(&format!(
                "update jobs set status = '{status}', run_no = {run_no}"
            ))
            .await;
        let refused = cli(&fakes, &["resume", "--id", &id], &env).exits(7);
        assert!(refused.err.contains(status), "{refused:?}");
    }
    assert_eq!(fakes.sql(SECRETS).await, "0");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_of_the_browser_names_the_mailboxes_without_a_password() {
    let (fakes, id) = finished().await;
    fakes
        .change(
            "insert into mailboxes (id, job_id, position, source_account, dest_account)
                 select gen_random_uuid(), id, 2, 'b@old.example.com', 'y@new.example.com' from jobs",
        )
        .await;
    // The password of one mailbox, as it was before the job had two.
    for secret in ["", PASSWORD] {
        let env = [("EMAIGRATOR_SECRET_FROM", secret)];
        let refused = cli(&fakes, &["resume", "--id", &id], &env).exits(7);
        assert!(refused.err.contains("b@old.example.com"), "{refused:?}");
    }
    // One pair, but not of the account of the connection: whose password would it be?
    fakes
        .change("delete from mailboxes where position = 1")
        .await;
    let refused = cli(&fakes, &["resume", "--id", &id], &[]).exits(7);
    assert!(refused.err.contains("JSON object"), "{refused:?}");
    assert_eq!(fakes.sql(SECRETS).await, "0");
    let env = [("EMAIGRATOR_SECRET_FROM", ""), ("EMAIGRATOR_SECRET_TO", "")];
    fakes
        .change("update jobs set data_deleted_at = now()")
        .await;
    let refused = cli(&fakes, &["resume", "--id", &id], &env).exits(7);
    assert!(refused.err.contains("deleted"), "{refused:?}");
}

/// The run is good: everything that the old mailbox still has is in the new one.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_only_message_vanished_is_completed_with_0_of_0() {
    let fakes = fakes().await;
    fakes.mail(1..=1);
    let open = "UID FETCH 101 (UID FLAGS BODY.PEEK[])";
    let held = Fault::Delay(Duration::from_secs(5));
    fakes.imap.fault(open, 1, held);
    let running = start(&fakes, &["run"], &[]);
    until(async || fakes.imap.commands().iter().any(|asked| asked == open)).await;
    // The mailbox is empty from now on.
    fakes.imap.add_user(OLD, PASSWORD);
    let ran = running.end().exits(0);
    let counts = "status=Completed migrated=0 skipped=0 failed=0 pending=0.\n";
    assert!(ran.out.ends_with(counts), "{ran:?}");
    let code = "select coalesce(error_code, '') from mailboxes";
    assert_eq!(fakes.sql(code).await, "");
    let row = "select status || ' ' || error_code from ledger";
    assert_eq!(fakes.sql(row).await, "Skipped engine:source-gone");
}

/// One Ctrl+C is enough when the end does not come.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_does_not_stop_is_ended() {
    let fakes = fakes().await;
    fakes.mail(1..=3);
    let slow = Fault::Delay(Duration::from_secs(5));
    fakes.graph.fault("POST /messages", 1, slow);
    let mut running = start(&fakes, &["run"], &[("CLI_CHILD_WAIT_MS", "300")]);
    until(async || {
        let asked = fakes.graph.requests();
        asked
            .iter()
            .any(|line| line.starts_with("POST") && line.ends_with("/messages"))
    })
    .await;
    // The wait begins with the signal, not with the start.
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(running.still_runs());
    running.interrupt();
    let ended = running.end().exits(130);
    let last = ended.err.lines().last().unwrap();
    assert!(
        last.starts_with("Stopped at once, nothing was cleaned up."),
        "{ended:?}"
    );
}
