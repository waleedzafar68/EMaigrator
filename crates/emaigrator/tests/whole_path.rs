//! The whole lead path with the shipped parts: from the command line to the socket. Only the two servers are fake.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::{
    fs::{self, File},
    sync::Mutex,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use common::{
    BODY, DATE, Fakes, NEW, OLD, PASSWORD, assert_complete, cli, fakes, lead_mailbox,
    lead_mailbox_with, lead_message, lead_text, program, start,
};
use emaigrator::{build::build, profile::Profile, settings::load_from};
use emaigrator_core::{Access, ErrorCode, JobStatus, Side};
use emaigrator_engine::{NewConnection, Scope};
use emaigrator_server::AppState;
use emaigrator_testkit::{FakeGraph, Fault, columns_holding};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio_util::sync::CancellationToken;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::{
    Layer, filter::Targets, fmt, layer::SubscriberExt, util::SubscriberInitExt,
};
use uuid::Uuid;

/// Waits until this holds, at most 60 s.
async fn until(mut holds: impl AsyncFnMut() -> bool) {
    let since = Instant::now();
    while !holds().await {
        assert!(since.elapsed() < Duration::from_secs(60), "it never came");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// How many requests the fake got that begin and end like this. The end is that of the path.
fn sent(fakes: &Fakes, method: &str, end: &str) -> usize {
    let all = fakes.graph.requests();
    let fits = |line: &&String| {
        let (verb, rest) = line.split_once(' ').unwrap();
        verb == method && rest.split('?').next().unwrap().ends_with(end)
    };
    all.iter().filter(fits).count()
}

/// Everything but reading.
fn writes(fakes: &Fakes) -> Vec<String> {
    let mut all = fakes.graph.requests();
    all.retain(|line| !line.starts_with("GET "));
    all
}

/// What the test of a connection sends besides reading: the sign-in, and the check that nothing is made by.
fn of_a_connection_test() -> [String; 2] {
    [
        format!("POST /{}/oauth2/v2.0/token", FakeGraph::TENANT),
        format!("POST /v1.0/users/{NEW}/mailFolders"),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn g96_the_shipped_wiring_copies_a_mailbox_end_to_end() {
    let fakes = fakes().await;
    lead_mailbox(&fakes);
    fs::remove_file(fakes.path("profile.json")).unwrap();
    cli(&fakes, &["migration", "new"], &[]).exits(0);
    assert!(fakes.path("profile.json").exists());
    // The starter file names WorkMail itself.
    fakes.profile(&json!({}));

    let test = |side| cli(&fakes, &["connect", "test", "--side", side, "--json"], &[]);
    let from = test("from").exits(0).json();
    assert_eq!(
        (&from["ok"], &from["messageCount"]),
        (&json!(true), &json!(20))
    );
    assert_eq!(test("to").exits(0).json()["ok"], true);
    let checked = cli(&fakes, &["preflight", "--json"], &[]).exits(0).json();
    assert_eq!(checked["estimate"]["messageCount"], 20);
    // `preflight` tests the connections too. Until here nothing was written.
    let tested = of_a_connection_test();
    assert_eq!(writes(&fakes), [&tested[..], &tested].concat());

    // `cli` fails when a secret is in an output.
    let id = cli(&fakes, &["run"], &[]).exits(0).id();
    let state = cli(&fakes, &["status", "--id", &id, "--json"], &[])
        .exits(0)
        .json();
    assert_eq!(
        (&state["migrated"], &state["failed"]),
        (&json!(20), &json!(0))
    );
    let report = cli(&fakes, &["report", "--id", &id], &[]).exits(0).out;
    let copied = report.lines().filter(|line| line.contains(",Migrated,,"));
    assert_eq!(
        (copied.count(), report.lines().count()),
        (20, 21),
        "{report}"
    );
    assert_complete(&fakes);
}

/// The steps of `run` before the scan. Returns the job.
async fn new_job(app: &AppState, fakes: &Fakes, password: &str) -> Uuid {
    let (store, access) = (&app.store, Access::System);
    let profile = Profile::read(Some(&fakes.path("profile.json"))).unwrap();
    let from = profile.connection(Side::From).unwrap();
    let to = profile.connection(Side::To).unwrap();
    let scope = Scope {
        store_subjects: true,
        ..profile.scope(&from, &to).unwrap()
    };
    let tenant = store.install_tenant().await.unwrap();
    let job = store.create_job(tenant, None).await.unwrap().id;
    let providers = (from.spec.provider(), to.spec.provider());
    let set = store.set_providers(access, job, providers.0, providers.1);
    set.await.unwrap();
    for (connection, secret) in [(from, password), (to, FakeGraph::SECRET)] {
        let connection = NewConnection {
            side: connection.side,
            auth: connection.auth,
            spec: connection.spec,
            secret: Some(secret.into()),
        };
        store.set_connection(access, job, connection).await.unwrap();
    }
    store.set_scope(access, job, scope).await.unwrap();
    job
}

/// The other steps of `run`.
async fn run(app: &AppState, job: Uuid) -> JobStatus {
    let (store, access) = (&app.store, Access::System);
    for side in [Side::From, Side::To] {
        let tested = app.engine.test_connection(access, job, side).await;
        tested.unwrap().unwrap();
    }
    store.start_preflight(access, job).await.unwrap();
    let work = async || {
        let work = app.engine.clone().run_job(job, CancellationToken::new());
        work.await.unwrap()
    };
    assert_eq!(work().await, JobStatus::AwaitingApproval);
    store.approve(access, job, 1, vec![]).await.unwrap();
    work().await
}

/// It sets the subscriber of the whole process. `cargo nextest` gives each test its own.
#[tokio::test(flavor = "multi_thread")]
async fn g88_real_connectors_log_no_address() {
    const WRONG: &str = "wrong-canary-7319";
    let fakes = fakes().await;
    lead_mailbox(&fakes);
    let log = fakes.path("log");
    // TRACE of `io-imap` prints received mail, and a release build has no such line.
    let filter = Targets::new()
        .with_default(LevelFilter::DEBUG)
        .with_target("emaigrator", LevelFilter::TRACE);
    let lines = fmt::layer().with_writer(Mutex::new(File::create(&log).unwrap()));
    let lines = lines.with_ansi(false).with_filter(filter);
    tracing_subscriber::registry().with(lines).init();

    let settings = load_from(Some(&fakes.path("settings.toml")), []).unwrap();
    let app = build(settings, fakes.graph.urls()).await.unwrap();
    app.store.migrate().await.unwrap();
    let job = new_job(&app, &fakes, WRONG).await;
    let tested = app.engine.test_connection(Access::System, job, Side::From);
    let refused = tested.await.unwrap().unwrap_err();
    assert_eq!(refused, ErrorCode::new("imap:auth-failed"));

    let job = new_job(&app, &fakes, PASSWORD).await;
    assert_eq!(run(&app, job).await, JobStatus::Completed);
    assert_complete(&fakes);
    // Not their text: the log has the statement of this question too.
    let subjects = "select count(subject) from ledger";
    assert_eq!(fakes.sql(subjects).await, "20");

    fakes.imap.append(OLD, "INBOX", "", DATE, &lead_message(21));
    fakes.graph.fault("POST /messages", 1, Fault::Status(403));
    let job = new_job(&app, &fakes, PASSWORD).await;
    assert_eq!(run(&app, job).await, JobStatus::Failed);
    let mailboxes = app.store.mailboxes(Access::System, job).await.unwrap();
    let denied = ErrorCode::new("graph:403:ErrorAccessDenied");
    assert_eq!(mailboxes[0].error_code, Some(denied));

    let log = fs::read_to_string(log).unwrap();
    for target in [
        "emaigrator_connectors::imap",
        "emaigrator_connectors::graph",
        // Speaks through the crate `log`, so the bridge is there.
        "io_imap::",
    ] {
        assert!(log.contains(target), "no line of {target}");
    }
    // The sign-in sends address and password as one text.
    let [wrong, right] =
        [WRONG, PASSWORD].map(|password| STANDARD.encode(format!("\0{OLD}\0{password}")));
    for hidden in [
        "old.example.com",
        "new.example.com",
        WRONG,
        PASSWORD,
        FakeGraph::SECRET,
        "subject-canary-",
        &wrong,
        &right,
        // How each access token and each upload address of the fake begins, and the token of such an address.
        "AAMkToken",
        "/upload/",
        "AAMkKey",
        "Projects",
        "Grüße",
        "file-",
        // In every text of both servers.
        "hunter2",
        BODY,
    ] {
        let line = log.lines().find(|line| line.contains(hidden));
        assert_eq!(line, None, "{hidden}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g100_the_command_line_runs_on_the_real_scan() {
    let fakes = fakes().await;
    lead_mailbox_with(&fakes, "a:b");
    let folders = fakes.graph.folders(NEW);
    let blocked = cli(&fakes, &["run"], &[]).exits(4);
    assert!(blocked.err.contains("IllegalFolderName"), "{blocked:?}");
    assert_eq!(writes(&fakes), of_a_connection_test());
    assert_eq!(fakes.graph.folders(NEW), folders);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_shipped_program_reads_the_source() {
    let fakes = fakes().await;
    lead_mailbox(&fakes);
    let args = [
        "connect",
        "test",
        "--side",
        "from",
        "--json",
        "--profile",
        "profile.json",
    ];
    let env = [
        ("EMAIGRATOR_CONFIG", "settings.toml"),
        ("EMAIGRATOR_SECRET_FROM", PASSWORD),
    ];
    let tested = program(&fakes.folder, &args, &env).exits(0).json();
    let expected = json!({ "ok": true, "folderCount": 7, "messageCount": 20, "errorCode": null });
    assert_eq!(tested, expected);
}

/// As in `Retry-After`: `Fri, 02 Jan 2026 03:04:05 GMT`.
fn http_date(at: OffsetDateTime) -> String {
    let (day, month) = (at.weekday(), at.month());
    let (hour, minute, second) = at.to_hms();
    format!(
        "{day:.3}, {:02} {month:.3} {} {hour:02}:{minute:02}:{second:02} GMT",
        at.day(),
        at.year()
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn faults_on_the_way_fail_no_message() {
    let fakes = fakes().await;
    lead_mailbox(&fakes);
    let now = Fault::Delay(Duration::ZERO);
    // The first one meets the listing of the scan, the second one the body of message 7: only that is asked for alone.
    fakes.imap.fault("UID FETCH", 1, Fault::DropConnection);
    fakes.imap.fault("UID FETCH 107", 1, Fault::DropConnection);
    fakes.graph.fault("POST /move", 1, now.clone());
    fakes.graph.fault("POST /move", 1, Fault::ApplyThenDrop);
    // Message 3 gets the others. Message 2 has no Message-ID, and nobody finds its draft after a lost answer.
    fakes.graph.fault("POST /messages", 2, now);
    let wait = |after| Fault::StatusWithRetryAfter(429, after);
    fakes.graph.fault("POST /messages", 1, wait("5".into()));
    let running = start(&fakes, &["run", "--json"], &[]);
    let imports = async |n| until(async || sent(&fakes, "POST", "/messages") >= n).await;
    imports(3).await;
    // Within the 5 s. The date is so far ahead that the 10 s of a throttle without a wait of its own are too short.
    let date = OffsetDateTime::now_utc() + Duration::from_secs(22);
    for fault in [
        wait(http_date(date)),
        Fault::Status(502),
        Fault::ApplyThenDrop,
    ] {
        fakes.graph.fault("POST /messages", 1, fault);
    }
    let ahead = || date.unix_timestamp() - OffsetDateTime::now_utc().unix_timestamp();
    imports(4).await;
    assert!(ahead() > 12, "only {} s are left", ahead());
    imports(5).await;
    assert!(ahead() <= 0, "{} s before the date", ahead());

    let ended = running.end().exits(0).json();
    assert_eq!(
        (&ended["migrated"], &ended["failed"]),
        (&json!(20), &json!(0))
    );
    assert_complete(&fakes);
    // Each refused import was sent once more. Those that were done were not.
    assert_eq!(sent(&fakes, "POST", "/messages"), 23);
    assert_eq!(sent(&fakes, "POST", "/move"), 20);
    let commands = fakes.imap.commands();
    let body = |line: &&String| line.starts_with("UID FETCH 107 ");
    assert_eq!(commands.iter().filter(body).count(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_mailbox_stops_at_once_and_goes_on_later() {
    let fakes = fakes().await;
    lead_mailbox(&fakes);
    let now = Fault::Delay(Duration::ZERO);
    fakes.graph.fault("POST /messages", 2, now);
    fakes.graph.fault("POST /messages", 1, Fault::Status(507));
    let full = cli(&fakes, &["run"], &[]).exits(5);
    let diagnosis = "The Microsoft 365 mailbox is full.";
    assert!(full.err.contains(diagnosis), "{full:?}");
    let all = fakes.graph.folders(NEW).into_iter().map(|path| {
        let path: Vec<_> = path.iter().map(String::as_str).collect();
        fakes.arrived(&path)
    });
    assert_eq!(all.sum::<usize>(), 2);
    assert_eq!(sent(&fakes, "POST", "/messages"), 3);

    cli(&fakes, &["resume", "--id", &full.id()], &[]).exits(0);
    assert_complete(&fakes);
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_9_in_the_middle_loses_and_doubles_nothing() {
    const HELD: Duration = Duration::from_secs(30);
    let mut ended = Vec::new();
    // The request that is held, and which one of its kind.
    for (method, path, end, nth) in [
        ("PATCH", "/messages/*", "", 5),
        ("POST", "/move", "/move", 5),
        ("PUT", "*", "", 1),
    ] {
        let fakes = fakes().await;
        lead_mailbox(&fakes);
        let matching = format!("{method} {path}");
        fakes
            .graph
            .fault(&matching, nth - 1, Fault::Delay(Duration::ZERO));
        fakes.graph.fault(&matching, 1, Fault::Delay(HELD));
        let running = start(&fakes, &["run"], &[]);
        until(async || sent(&fakes, method, end) == nth).await;
        let seen = Instant::now();
        running.kill();
        let (found, _) = columns_holding(&fakes.pool, BODY).await;
        assert_eq!(found, Vec::<String>::new(), "{matching}");
        let state = "select status || ' ' || (select count(*) from ledger where status = 'Writing') from jobs";
        assert_eq!(fakes.sql(state).await, "Running 1", "{matching}");
        // The lease of a dead worker takes 60 s.
        fakes.change("update work set lease_until = now()").await;
        let id = fakes.sql("select id from jobs").await;
        cli(&fakes, &["resume", "--id", &id], &[]).exits(0);
        assert_complete(&fakes);
        ended.push((fakes, seen));
    }
    // The server does each held request late, for a client that is dead.
    for (fakes, seen) in ended {
        let left = (HELD + Duration::from_secs(1)).saturating_sub(seen.elapsed());
        tokio::time::sleep(left).await;
        assert_complete(&fakes);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_run_copies_nothing() {
    let fakes = fakes().await;
    lead_mailbox(&fakes);
    let id = cli(&fakes, &["run"], &[]).exits(0).id();
    let before = writes(&fakes).len();
    // The same job, and a new one from the same profile.
    for args in [&["resume", "--id", &id, "--json"][..], &["run", "--json"]] {
        let ended: Value = cli(&fakes, args, &[]).exits(0).json();
        let numbers = ["migrated", "skipped", "failed"].map(|name| &ended[name]);
        assert_eq!(numbers, [&json!(0), &json!(20), &json!(0)], "{args:?}");
    }
    let tested = of_a_connection_test();
    let more = &writes(&fakes)[before..];
    assert!(more.iter().all(|line| tested.contains(line)), "{more:?}");
    assert_complete(&fakes);
}

#[tokio::test(flavor = "multi_thread")]
async fn kill_9_in_a_reconcile_leaves_no_draft() {
    let fakes = fakes().await;
    lead_mailbox(&fakes);
    let id = cli(&fakes, &["run"], &[]).exits(0).id();
    let lost = &fakes.graph.folder(NEW, &["Inbox"])[2];
    fakes.graph.remove(NEW, &["Inbox"], &lost.id);
    let held = Fault::Delay(Duration::from_secs(30));
    fakes.graph.fault("PATCH /messages/*", 1, held);
    let before = sent(&fakes, "PATCH", "");
    let running = start(&fakes, &["reconcile", "--id", &id], &[]);
    until(async || sent(&fakes, "PATCH", "") > before).await;
    running.kill();
    assert_eq!(fakes.arrived(&["Drafts"]), 1);
    let state = "select count(*) from ledger where status = 'Writing' and dest_id is not null";
    assert_eq!(fakes.sql(&format!("select ({state})::text")).await, "1");
    fakes
        .change("update work set lease_until = now() where state = 'leased'")
        .await;
    cli(&fakes, &["resume", "--id", &id], &[]).exits(0);
    assert_complete(&fakes);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reconcile_adds_the_files_that_another_tool_left_out_and_nothing_else() {
    let fakes = fakes().await;
    lead_mailbox(&fakes);
    let id = cli(&fakes, &["run"], &[]).exits(0).id();
    let unchanged = async |what: &str| {
        let before = writes(&fakes).len();
        cli(&fakes, &["reconcile", "--id", &id], &[]).exits(0);
        let tested = of_a_connection_test();
        let more = &writes(&fakes)[before..];
        let changes: Vec<_> = more.iter().filter(|line| !tested.contains(line)).collect();
        assert!(changes.is_empty(), "{what}: {changes:?}");
        assert_complete(&fakes);
    };
    unchanged("our own copy").await;

    // Its files take upload sessions, and one of them is a picture in the text.
    let first = "2026-01-02T07:30:01Z";
    let inbox = fakes.graph.folder(NEW, &["Inbox"]);
    let copy = inbox
        .iter()
        .find(|mail| mail.received.as_deref() == Some(first));
    fakes.graph.remove(NEW, &["Inbox"], &copy.unwrap().id);
    fakes
        .graph
        .add_message(NEW, &["Inbox"], &lead_text(1), first, 9);
    cli(&fakes, &["reconcile", "--id", &id], &[]).exits(0);
    assert_complete(&fakes);
    unchanged("after the repair").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_check_finds_what_the_user_moved_and_names_what_is_lost() {
    for lost in [false, true] {
        let fakes = fakes().await;
        lead_mailbox(&fakes);
        let now = Fault::Delay(Duration::ZERO);
        fakes.graph.fault("POST /move", 19, now);
        // The user acts while the last message is on its way, so after the copy and before the check.
        let held = Fault::Delay(Duration::from_secs(5));
        fakes.graph.fault("POST /move", 1, held);
        let running = start(&fakes, &["run"], &[]);
        until(async || sent(&fakes, "POST", "/move") == 20).await;
        let inbox = fakes.graph.folder(NEW, &["Inbox"]);
        // One goes to a folder that was not there, and one to a folder that was empty.
        fakes.graph.move_message(NEW, &inbox[0].id, &["New"]);
        fakes.graph.move_message(NEW, &inbox[1].id, &["Junk Email"]);
        if lost {
            fakes.graph.remove(NEW, &["Inbox"], &inbox[2].id);
        }
        let (exit, code, numbers) = if lost {
            (6, "engine:missing-at-destination", "20 19 1")
        } else {
            (0, "", "20 20 0")
        };
        running.end().exits(exit);
        let stored = "select coalesce(error_code, '') from mailboxes";
        assert_eq!(fakes.sql(stored).await, code);
        let sums = "select concat_ws(' ', sum(source_count), sum(dest_found), sum(dest_missing)) from folders";
        assert_eq!(fakes.sql(sums).await, numbers);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_folder_that_vanishes_during_the_check_is_not_called_complete() {
    let fakes = fakes().await;
    lead_mailbox(&fakes);
    fakes
        .graph
        .fault("POST /move", 19, Fault::Delay(Duration::ZERO));
    let held = Fault::Delay(Duration::from_secs(5));
    fakes.graph.fault("POST /move", 1, held);
    let running = start(&fakes, &["run"], &[]);
    until(async || sent(&fakes, "POST", "/move") == 20).await;
    // Only the check is left, and it begins with INBOX.
    let gone = "NO [NONEXISTENT] hunter2";
    fakes.imap.answer("EXAMINE", 1, gone);
    fakes.imap.append(OLD, "INBOX", "", DATE, &lead_message(21));
    let inbox = fakes.graph.folder(NEW, &["Inbox"]);
    fakes.graph.remove(NEW, &["Inbox"], &inbox[0].id);
    running.end().exits(0);
    let stored = "select coalesce(error_code, '') from mailboxes";
    assert_eq!(fakes.sql(stored).await, "engine:source-changed");
    let numbers = "select concat_ws(' ', source_count, dest_found, dest_missing) from folders order by id limit 1";
    assert_eq!(fakes.sql(numbers).await, "0 9 0");
}

/// As the built-in calendar: the name is taken, and by no mail folder.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_named_like_the_calendar_stops_no_mailbox() {
    let fakes = fakes().await;
    lead_mailbox(&fakes);
    fakes.imap.add_folder(OLD, "Calendar", "");
    fakes
        .imap
        .append(OLD, "Calendar", "", DATE, &lead_message(21));
    fakes.graph.add_search_folder(NEW, "Calendar", &[]);
    cli(&fakes, &["run"], &[]).exits(0);
    assert_eq!(fakes.graph.folder(NEW, &["Calendar_"]).len(), 1);
    // A new migration finds the copy there.
    cli(&fakes, &["run"], &[]).exits(0);
    assert_eq!(fakes.graph.folder(NEW, &["Calendar_"]).len(), 1);
    let sums = "select string_agg(concat_ws(' ', status, migrated, skipped), ', ' order by id) from mailboxes";
    assert_eq!(fakes.sql(sums).await, "Completed 21 0, Completed 0 21");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_body_reaches_the_database() {
    let fakes = fakes().await;
    lead_mailbox(&fakes);
    cli(&fakes, &["run"], &[]).exits(0);
    assert_complete(&fakes);
    let (found, read) = columns_holding(&fakes.pool, BODY).await;
    assert_eq!(found, Vec::<String>::new());
    assert!(read > 50, "{read} columns");
    // The control: what is stored is found.
    let (found, _) = columns_holding(&fakes.pool, "lead-20").await;
    assert!(found.contains(&"ledger.message_id".to_owned()), "{found:?}");
}
