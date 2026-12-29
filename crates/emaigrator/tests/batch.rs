//! A job with many mailboxes, each with its own password, from the command line.
#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

mod common;

use std::time::{Duration, Instant};

use common::{DATE, Fakes, Output, cli, fakes, start};
use emaigrator::{build::build, settings::load_from};
use emaigrator_core::Access;
use emaigrator_server::wire;
use emaigrator_testkit::{FakeGraph, Fault, columns_holding, message};
use serde_json::{Value, json};

const FROM: &str = "EMAIGRATOR_SECRET_FROM";
const JOBS: &str = "select count(*) from jobs";
const SECRETS: &str = "select count(*) from credentials";

/// Mailboxes `a`, `b` … with this many messages each, and a profile with one pair for each. The password of `a` is `pw-a`.
async fn batch(mail: &[(&str, u32)]) -> Fakes {
    let fakes = fakes().await;
    for (name, count) in mail {
        let source = format!("{name}@old.example.com");
        fakes.imap.add_user(&source, &format!("pw-{name}"));
        fakes.graph.add_mailbox(&format!("{name}@new.example.com"));
        for n in 1..=*count {
            let id = format!("<{name}{n}@old.example.com>");
            let mime = message(Some(&id), "Subject", "body", &[]);
            fakes.imap.append(&source, "INBOX", "\\Seen", DATE, &mime);
        }
    }
    let names: Vec<_> = mail.iter().map(|(name, _)| *name).collect();
    fakes.profile(&json!({ "pairs": pairs(&names) }));
    fakes
}

fn pairs(names: &[&str]) -> Value {
    let pair = |name: &&str| json!({ "sourceMailbox": format!("{name}@old.example.com"), "destMailbox": format!("{name}@new.example.com") });
    names.iter().map(pair).collect()
}

/// The object with the password of each of these mailboxes.
fn passwords(names: &[&str]) -> String {
    let one = |name: &&str| {
        (
            format!("{name}@old.example.com"),
            json!(format!("pw-{name}")),
        )
    };
    Value::Object(names.iter().map(one).collect()).to_string()
}

/// `common` looks for its own secrets, this one for those of the mailboxes.
#[track_caller]
fn silent(output: Output) -> Output {
    let hidden = !output.out.contains("pw-") && !output.err.contains("pw-");
    assert!(hidden, "a password is in the output");
    output
}

/// Runs a command with the passwords of these mailboxes.
#[track_caller]
fn with(fakes: &Fakes, args: &[&str], names: &[&str]) -> Output {
    silent(cli(fakes, args, &[(FROM, &passwords(names))]))
}

/// The message ids in the new Inbox, sorted and without their domain.
fn arrived(fakes: &Fakes, name: &str) -> Vec<String> {
    let stored = fakes
        .graph
        .folder(&format!("{name}@new.example.com"), &["Inbox"]);
    let ids = stored
        .into_iter()
        .map(|mail| mail.internet_message_id.unwrap());
    let mut ids: Vec<_> = ids
        .map(|id| id.replace("@old.example.com>", "").replace('<', ""))
        .collect();
    ids.sort();
    ids
}

/// Status and error of each mailbox.
async fn ended(fakes: &Fakes) -> String {
    let each = "select string_agg(split_part(source_account, '@', 1) || ' ' || status || coalesce(' ' || error_code, ''), ', ' \
                order by position) from mailboxes";
    fakes.sql(each).await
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
async fn g15_each_destination_gets_only_its_own_mail() {
    let fakes = batch(&[("a", 3), ("b", 2), ("c", 1)]).await;
    with(&fakes, &["run"], &["a", "b", "c"]).exits(0);
    assert_eq!(arrived(&fakes, "a"), ["a1", "a2", "a3"]);
    assert_eq!(arrived(&fakes, "b"), ["b1", "b2"]);
    assert_eq!(arrived(&fakes, "c"), ["c1"]);
    // The profile does not say `isBatch`. The page and the report ask for it.
    assert_eq!(fakes.sql("select is_batch::text from jobs").await, "true");
}

#[tokio::test(flavor = "multi_thread")]
async fn g63_each_mailbox_signs_in_with_its_own_password() {
    let fakes = batch(&[("a", 3), ("b", 2), ("c", 1)]).await;
    let held = Fault::Delay(Duration::from_secs(2));
    let first = "POST /users/a@new.example.com/messages";
    fakes.graph.fault(first, 1, held);
    let secrets = passwords(&["a", "b", "c"]);
    let running = start(&fakes, &["run", "--verbose"], &[(FROM, &secrets)]);
    until(async || copying(&fakes)).await;
    let stored = "select string_agg(side || ' ' || coalesce(m.source_account, '-'), ', ' order by side, m.position nulls first)
                  from credentials c left join mailboxes m on m.id = c.mailbox_id";
    let each = "from -, from b@old.example.com, from c@old.example.com, to -";
    assert_eq!(fakes.sql(stored).await, each);
    for password in ["pw-a", "pw-b", "pw-c"] {
        assert_eq!(columns_holding(&fakes.pool, password).await.0, [""; 0]);
    }
    silent(running.end()).exits(0);
    assert_eq!(fakes.sql(SECRETS).await, "0");
    let all = ["a", "b", "c"].map(|name| arrived(&fakes, name).len());
    assert_eq!(all, [3, 2, 1]);
}

/// The first message is on its way to `a`.
fn copying(fakes: &Fakes) -> bool {
    let requests = fakes.graph.requests();
    let sent = |request: &String| {
        request.starts_with("POST") && request.contains("a@new.example.com/messages")
    };
    requests.iter().any(sent)
}

#[tokio::test(flavor = "multi_thread")]
async fn g69_command_line_runs_every_pair() {
    let fakes = batch(&[("a", 3), ("b", 2)]).await;
    let ran = with(&fakes, &["run", "--json"], &["a", "b"]).exits(0);
    let status = with(&fakes, &["status", "--id", &ran.id(), "--json"], &[]).exits(0);
    assert_eq!(status.json()["status"], "Completed");
    assert_eq!(status.json()["migrated"], 5);
    assert_eq!(ended(&fakes).await, "a Completed, b Completed");
}

#[tokio::test(flavor = "multi_thread")]
async fn g69_a_missing_password_exits_7_and_names_the_mailbox() {
    let fakes = batch(&[("a", 3), ("b", 2)]).await;
    cli(&fakes, &["migrate"], &[]).exits(0);
    for command in ["run", "preflight"] {
        let refused = with(&fakes, &[command], &["a"]).exits(7);
        assert!(refused.err.contains("b@old.example.com"), "{refused:?}");
        // An empty password is none.
        let empty = r#"{"a@old.example.com":"pw-a","b@old.example.com":""}"#;
        let refused = silent(cli(&fakes, &[command], &[(FROM, empty)])).exits(7);
        assert!(refused.err.contains("b@old.example.com"), "{refused:?}");
        // Nothing at all.
        let refused = cli(&fakes, &[command], &[(FROM, "")]).exits(7);
        assert!(refused.err.contains(FROM), "{refused:?}");
        assert!(refused.err.contains("b@old.example.com"), "{refused:?}");
    }
    assert_eq!(fakes.sql(JOBS).await, "0");
    assert_eq!(fakes.imap.commands().len(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn g69_a_second_run_needs_every_password() {
    let fakes = batch(&[("a", 3), ("b", 2)]).await;
    let id = with(&fakes, &["run"], &["a", "b"]).exits(0).id();
    let resume = ["resume", "--id", &id, "--json"];
    // Without `--json`, so that the error goes to standard error.
    let refused = with(&fakes, &resume[..3], &["a"]).exits(7);
    assert!(refused.err.contains("b@old.example.com"), "{refused:?}");
    let run = "select run_no from jobs";
    assert_eq!(fakes.sql(run).await, "1");
    assert_eq!(fakes.sql(SECRETS).await, "0");

    let again = with(&fakes, &resume, &["a", "b"]).exits(0).json();
    assert_eq!(fakes.sql(run).await, "2");
    assert_eq!([&again["migrated"], &again["skipped"]], [0, 5]);
    let reconciled = with(&fakes, &["reconcile", "--id", &id], &["a", "b"]).exits(0);
    assert!(reconciled.out.contains("migrated=0"), "{reconciled:?}");
}

const KEEP: &str = "update jobs set keep_secrets_until = now() + interval '1 day';";
const OF_A: &str = "(select id from mailboxes where position = 1)";

/// A password of this mailbox, or with "null" of the source connection, in an envelope with the key id "aa".
fn lost(mailbox: &str) -> String {
    format!(
        "insert into credentials (id, job_id, side, mailbox_id, sealed)
         select gen_random_uuid(), j.id, 'from', {mailbox}, '\\x02026161' from jobs j;"
    )
}

/// The connection and the list each have a password for `a`, and no key fits one of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_mailbox_with_two_lost_passwords_is_asked_for_once() {
    let fakes = batch(&[("a", 1), ("b", 1)]).await;
    let id = with(&fakes, &["run"], &["a", "b"]).exits(0).id();
    fakes
        .change(&format!("{KEEP} {} {}", lost("null"), lost(OF_A)))
        .await;
    let resume = ["resume", "--id", &id];
    // The account of the connection can be written in other letters than in the list.
    for account in ["a@old.example.com", "A@OLD.example.com"] {
        let write = format!(
            "update connections set settings = settings || '{{\"account\":\"{account}\"}}' where side = 'from'"
        );
        fakes.change(&write).await;
        let refused = cli(&fakes, &resume, &[(FROM, "")]).exits(7);
        let named = format!("No password for {account}, b@old.example.com.");
        assert!(refused.err.contains(&named), "{refused:?}");
    }
    with(&fakes, &resume, &["a", "b"]).exits(0);
}

/// That of the connection opens, but the list has one of its own for `a`.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_password_of_a_mailbox_is_asked_for_beside_a_good_one_of_the_connection() {
    let fakes = batch(&[("a", 1), ("b", 1)]).await;
    let id = with(&fakes, &["run"], &["a", "b"]).exits(0).id();
    fakes.change(KEEP).await;
    let resume = ["resume", "--id", &id];
    with(&fakes, &resume, &["a", "b"]).exits(0);
    cli(&fakes, &resume, &[(FROM, "")]).exits(0); // every password is still there
    fakes.change(&lost(OF_A)).await;
    let refused = cli(&fakes, &resume, &[(FROM, "")]).exits(7);
    let named = "No password for a@old.example.com.";
    assert!(refused.err.contains(named), "{refused:?}");
}

/// Most likely a mistake in typing, and then a mailbox is without its password.
#[tokio::test(flavor = "multi_thread")]
async fn an_object_that_does_not_fit_the_pairs_exits_7_and_shows_nothing_of_it() {
    let fakes = batch(&[("a", 1), ("b", 1)]).await;
    cli(&fakes, &["migrate"], &[]).exits(0);
    let a = r#""a@old.example.com":"pw-a""#;
    let b = r#""b@old.example.com":"pw-b""#;
    for (secret, named) in [
        // Address and password turned round, and an address in no pair.
        (
            format!(r#"{{{a},"pw-b":"b@old.example.com"}}"#),
            "Entry 2 of EMAIGRATOR_SECRET_FROM",
        ),
        (
            format!(r#"{{{a},{b},"pw-d@old.example.com":"x"}}"#),
            "Entry 3 of EMAIGRATOR_SECRET_FROM",
        ),
        // One of the two would be lost.
        (
            format!(r#"{{{a},{b}," B@OLD.example.com ":"pw-c"}}"#),
            "Entry 3 of EMAIGRATOR_SECRET_FROM",
        ),
        ("pw-a".to_owned(), "JSON object"),
        (format!("{{{a},{b}"), "JSON object"),
        (
            format!(r#"{{{a},"b@old.example.com":["pw-b"]}}"#),
            "JSON object",
        ),
        (format!("{{{a},{b}}} pw-c"), "JSON object"),
        (r#""pw-a""#.to_owned(), "JSON object"),
    ] {
        for args in [&["run"][..], &["connect", "test", "--side", "from"]] {
            let refused = silent(cli(&fakes, args, &[(FROM, &secret)])).exits(7);
            assert!(refused.err.contains(named), "{named}: {refused:?}");
        }
    }
    assert_eq!(fakes.sql(JOBS).await, "0");
    assert_eq!(fakes.imap.commands().len(), 0);
}

/// Any text can be a password.
#[tokio::test(flavor = "multi_thread")]
async fn with_one_pair_the_variable_is_the_password_itself() {
    let fakes = batch(&[("a", 1)]).await;
    fakes.profile(&json!({ "pairs": [
        { "sourceMailbox": "a@old.example.com", "destMailbox": "x@new.example.com" }
    ] }));
    let password = passwords(&["a"]);
    fakes.imap.add_user("a@old.example.com", &password);
    cli(
        &fakes,
        &["connect", "test", "--side", "from"],
        &[(FROM, &password)],
    )
    .exits(0);
    let ran = cli(&fakes, &["run"], &[(FROM, &password)]).exits(0);
    cli(&fakes, &["resume", "--id", &ran.id()], &[(FROM, &password)]).exits(0);
}

/// An address matches in any letter case, and a password keeps each of its spaces.
#[tokio::test(flavor = "multi_thread")]
async fn a_password_is_taken_as_it_is() {
    let fakes = batch(&[("a", 1), ("b", 1)]).await;
    let odd = r#" "p,w";b\ "#;
    fakes.imap.add_user("b@old.example.com", odd);
    let secret = json!({ "A@old.example.com": "pw-a", " b@OLD.example.com": odd }).to_string();
    let connected = cli(
        &fakes,
        &["connect", "test", "--side", "from"],
        &[(FROM, &secret)],
    );
    connected.exits(0);
    let ran = silent(cli(&fakes, &["run", "--json"], &[(FROM, &secret)])).exits(0);
    assert_eq!(ran.json()["migrated"], 1);
    assert!(!ran.err.contains(odd), "a password is in the output");
}

#[tokio::test(flavor = "multi_thread")]
async fn f1_a_failing_pair_does_not_stop_the_others() {
    let fakes = batch(&[("a", 3), ("b", 2), ("c", 1)]).await;
    let write = "POST /users/b@new.example.com/messages";
    fakes.graph.fault(write, 100, Fault::Status(403));
    let ran = with(&fakes, &["run", "--json"], &["a", "b", "c"]).exits(6);
    assert_eq!(ran.json()["status"], "Partial");
    let each = "a Completed, b Failed graph:403:ErrorAccessDenied, c Completed";
    assert_eq!(ended(&fakes).await, each);
    assert!(ran.err.contains("b@old.example.com: "), "{ran:?}");
    assert_eq!(arrived(&fakes, "a").len() + arrived(&fakes, "c").len(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scan_that_fails_names_each_mailbox_that_failed() {
    let fakes = batch(&[("a", 1), ("b", 1), ("c", 1)]).await;
    for name in ["b@old.example.com", "c@old.example.com"] {
        fakes.imap.add_user(name, "changed");
    }
    for command in ["run", "preflight"] {
        let refused = with(&fakes, &[command], &["a", "b", "c"]).exits(3);
        for (name, there) in [("a", false), ("b", true), ("c", true)] {
            let line = format!("{name}@old.example.com: The mail server refused the sign-in.");
            assert_eq!(refused.err.contains(&line), there, "{name}: {refused:?}");
        }
    }
    assert_eq!(fakes.sql(JOBS).await, "0");
}

/// A typing error in the new address of one pair.
#[tokio::test(flavor = "multi_thread")]
async fn a_scan_names_the_pair_whose_new_mailbox_does_not_exist() {
    let names = ["a", "b", "c", "d", "e"];
    let fakes = batch(&names.map(|name| (name, 1))).await;
    let mut list = pairs(&names);
    list[2]["destMailbox"] = json!("typo@new.example.com");
    fakes.profile(&json!({ "pairs": list }));
    let refused = with(&fakes, &["preflight"], &names).exits(3);
    for name in names {
        let is_there = refused.err.contains(&format!("{name}@old.example.com: "));
        assert_eq!(is_there, name == "c", "{name}: {refused:?}");
    }
}

/// Two mailboxes with the same folder give the same text twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_warning_names_its_mailbox_when_there_are_several() {
    let said = |output: &str| {
        let texts = output
            .lines()
            .filter_map(|line| line.split_once("IllegalFolderName: "));
        let of = texts.map(|(_, text)| text.split_once(": ").unwrap().0.to_owned());
        of.collect::<Vec<_>>()
    };
    for names in [&["a", "b", "c"][..], &["a", "b"]] {
        let mailboxes: Vec<_> = names.iter().map(|&name| (name, 1)).collect();
        let fakes = batch(&mailboxes).await;
        // All but the first one have such a folder.
        let mut addresses = Vec::new();
        for name in &names[1..] {
            let address = format!("{name}@old.example.com");
            fakes.imap.add_folder(&address, "x:y", "");
            addresses.push(address);
        }
        let checked = with(&fakes, &["preflight"], names).exits(0);
        assert_eq!(said(&checked.out), addresses, "{checked:?}");
        let ran = with(&fakes, &["run", "--accept-fixes"], names).exits(0);
        assert_eq!(said(&ran.err), addresses, "{ran:?}");
    }
}

/// Allowed, and said before the run. The addresses stay out of the log.
#[tokio::test(flavor = "multi_thread")]
async fn two_mailboxes_may_go_into_one() {
    let names = ["a", "b", "c"];
    let fakes = batch(&names.map(|name| (name, 1))).await;
    let mut list = pairs(&names);
    list[1]["destMailbox"] = json!("A@new.example.com");
    fakes.profile(&json!({ "pairs": list }));
    let note = "SharedDestination: 2 mailboxes go into a@new.example.com: a@old.example.com and b@old.example.com. \
                If this is not what you want, correct the list.";
    let checked = with(&fakes, &["preflight", "--verbose"], &names).exits(0);
    assert!(checked.out.contains(note), "{checked:?}");
    let ran = with(&fakes, &["run", "--verbose"], &names).exits(0);
    for output in [&checked, &ran] {
        // The plan of a run stands there too. A line of the log begins with its time.
        let log: Vec<_> = output
            .err
            .lines()
            .filter(|line| line.contains(" DEBUG ") || line.contains(" INFO "))
            .collect();
        assert!(
            !log.is_empty() && !log.concat().contains("example.com"),
            "{output:?}"
        );
    }
    assert_eq!(arrived(&fakes, "a"), ["a1", "b1"]);
    assert_eq!(arrived(&fakes, "c"), ["c1"]);
}

/// One mailbox after the other: `a` has ended, and nobody has counted `b` in this run.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_is_not_almost_done_before_every_mailbox_has_started() {
    let fakes = batch(&[("a", 3), ("b", 30)]).await;
    fakes.settings("[engine]\nmax_mailboxes = 1\n");
    let wait = |seconds| Fault::Delay(Duration::from_secs(seconds));
    let write = "POST /users/a@new.example.com/messages";
    fakes.graph.fault(write, 1, wait(1));
    let secrets = passwords(&["a", "b"]);
    let running = start(&fakes, &["run"], &[(FROM, &secrets)]);
    until(async || copying(&fakes)).await;
    // `a` has signed in, so the next one is `b`.
    fakes.imap.fault("AUTHENTICATE", 1, wait(4));
    until(async || ended(&fakes).await.starts_with("a Completed")).await;

    let settings = load_from(Some(&fakes.path("settings.toml")), []).unwrap();
    let store = build(settings, fakes.graph.urls()).await.unwrap().store;
    let access = Access::Tenant(store.install_tenant().await.unwrap());
    let job = fakes.sql("select id from jobs").await.parse().unwrap();
    let shown = async || wire::progress(&store.view(access, job).await.unwrap());
    let counted =
        "select enumerated_run is not distinct from run_no from mailboxes, jobs where position = 2";
    let progress = shown().await;
    assert_eq!(fakes.sql(counted).await, "false");
    assert_eq!((progress.counts.total, progress.percent), (33, 9.0));

    // Counted now: what the scan found does not matter any more.
    fakes
        .change("update jobs set plan = jsonb_set(plan, '{estimate,messageCount}', '99')")
        .await;
    running.end().exits(0);
    let progress = shown().await;
    assert_eq!((progress.counts.total, progress.percent), (33, 100.0));
}

/// The secret of the destination opens every mailbox there. It is asked for as before.
#[tokio::test(flavor = "multi_thread")]
async fn the_destination_keeps_its_one_secret() {
    let fakes = batch(&[("a", 1), ("b", 1)]).await;
    let object = passwords(&["a", "b"]);
    let env = [(FROM, object.as_str()), ("EMAIGRATOR_SECRET_TO", "")];
    let refused = silent(cli(&fakes, &["run"], &env)).exits(7);
    assert!(refused.err.contains("EMAIGRATOR_SECRET_TO"), "{refused:?}");
    let env = [(FROM, ""), ("EMAIGRATOR_SECRET_TO", FakeGraph::SECRET)];
    cli(&fakes, &["connect", "test", "--side", "to"], &env).exits(0);
}
