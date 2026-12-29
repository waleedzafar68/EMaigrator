//! The settings parser, the factory and the connection test.
#![allow(clippy::unwrap_used, clippy::panic)]

mod log;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use axum::{Router, http::Method, http::Uri};
use bytes::Bytes;
use emaigrator_connectors::{
    BaseUrls, ConnectionSpec, ConnectorFactory as _, Connectors, Credential, Endpoint, ImapTls,
    providers,
};
use emaigrator_core::{
    Account, Attachments, Attempt, AuthMethod, DestId, ErrorClass, Flags, FolderPath, GraphImport,
    GraphSettings, IdentityKey, ImapSettings, ItemKind, LimitSettings, MailError, MessageMeta,
    MigrationKey, Probe, ProviderId, RawMessage, Side, SourceRef, WriteJournal, WriteRequest,
};
use emaigrator_testkit::{FakeGraph, FakeImap, Fault, message};
use log::Log;
use secrecy::SecretString;
use tokio::{
    net::TcpListener,
    task::JoinHandle,
    time::{Instant, timeout},
};

const OLD: &str = "user@old.example.com";
const NEW: &str = "user@new.example.com";
const PASSWORD: &str = "app-pass-1";
const DATE: &str = "05-Jan-2026 10:00:00 +0000";
const REGIONS: [&str; 3] = ["us-east-1", "us-west-2", "eu-west-1"];

type Map = BTreeMap<String, String>;

fn map(pairs: &[(&str, &str)]) -> Map {
    let own = |(key, value): &(&str, &str)| ((*key).to_owned(), (*value).to_owned());
    pairs.iter().map(own).collect()
}

fn imap_spec(pairs: &[(&str, &str)]) -> Result<ConnectionSpec, BTreeMap<String, Vec<String>>> {
    ConnectionSpec::parse(ProviderId::Imap, AuthMethod::ImapBasic, &map(pairs))
}

fn graph_spec(pairs: &[(&str, &str)]) -> Result<ConnectionSpec, BTreeMap<String, Vec<String>>> {
    ConnectionSpec::parse(ProviderId::Graph, AuthMethod::GraphAppOAuth, &map(pairs))
}

/// The keys that have an error.
fn wrong(result: Result<ConnectionSpec, BTreeMap<String, Vec<String>>>) -> Vec<String> {
    result.unwrap_err().into_keys().collect()
}

fn workmail(region: &str, account: Option<&str>) -> ConnectionSpec {
    ConnectionSpec::WorkMail {
        region: region.to_owned(),
        account: account.map(|text| Account::parse(text).unwrap()),
    }
}

fn custom(host: &str, port: u16, tls: ImapTls) -> ConnectionSpec {
    ConnectionSpec::Imap {
        host: host.to_owned(),
        port,
        tls,
        account: None,
    }
}

#[test]
fn mail_new_5_a_workmail_host_sent_as_custom_becomes_the_preset() {
    let sent = |region| {
        imap_spec(&[
            ("host", "imap.mail.us-east-1.awsapps.com"),
            ("port", "993"),
            ("region", region),
            ("accountEmail", "user@corp.example"),
        ])
    };
    let expected = workmail("us-east-1", Some("user@corp.example"));
    assert_eq!(sent("us-east-1"), Ok(expected.clone()));
    assert_eq!(sent("US-East-1"), Ok(expected.clone()));
    // Without a region the host names it.
    assert_eq!(sent(" "), Ok(expected));
    assert_eq!(wrong(sent("eu-west-1")), ["region"]);
    // The host as a person may type it, with the preset named or not.
    for preset in ["custom", "anything"] {
        let spec = imap_spec(&[
            ("preset", preset),
            ("host", "IMAP.Mail.EU-West-1.awsapps.com."),
            ("port", "143"),
            ("security", "starttls"),
        ]);
        assert_eq!(spec, Ok(workmail("eu-west-1", None)));
    }
    // Under `awsapps.com` only the three hosts are anything.
    for host in [
        "imap.mail.mars-east-9.awsapps.com",
        "imap.mail.eu-central-1.awsapps.com.",
        "Mail.AwsApps.com",
    ] {
        let errors = imap_spec(&[("host", host), ("region", "us-east-1")]).unwrap_err();
        assert_eq!(errors.keys().collect::<Vec<_>>(), ["host"], "{host}");
        for region in REGIONS {
            assert!(errors["host"][0].contains(region), "{errors:?}");
        }
    }
    let other = "imap.mail.us-east-1.awsapps.com.example.org";
    let spec = imap_spec(&[("host", other)]);
    assert_eq!(spec, Ok(custom(other, 993, ImapTls::Implicit)));
}

#[test]
fn presets_follow_the_table() {
    for region in REGIONS {
        let spec = imap_spec(&[
            ("preset", "WorkMail"),
            ("region", region),
            ("accountEmail", "user@corp.example"),
        ]);
        assert_eq!(spec, Ok(workmail(region, Some("user@corp.example"))));
    }
    let unknown = imap_spec(&[
        ("preset", "workmail"),
        ("region", "mars-east-9"),
        ("secret", "secret/abc"),
    ]);
    let errors = unknown.unwrap_err();
    let text = errors["region"].join(" ");
    for named in ["mars-east-9"].into_iter().chain(REGIONS) {
        assert!(text.contains(named), "{text}");
    }
    assert!(!format!("{errors:?}").contains("secret/abc"), "{errors:?}");
    assert_eq!(wrong(imap_spec(&[("preset", "workmail")])), ["region"]);
    let long = "r".repeat(41);
    for text in [long.as_str(), "a\nb", "a\u{1b}[2J", "z\u{fc}rich", "a b"] {
        let errors = imap_spec(&[("preset", "workmail"), ("region", text)]).unwrap_err();
        let problem = errors["region"].join(" ");
        assert!(!problem.contains(text), "{problem}");
        assert!(problem.contains("us-east-1"), "{problem}");
    }

    let zoho = imap_spec(&[("preset", "custom"), ("host", "imap.zoho.com")]);
    assert_eq!(zoho, Ok(custom("imap.zoho.com", 993, ImapTls::Implicit)));
    let own_port = imap_spec(&[("host", "mail.example.org"), ("port", "1993")]);
    assert_eq!(
        own_port,
        Ok(custom("mail.example.org", 1993, ImapTls::Implicit))
    );

    // The planted host is ignored, and so is all else that the preset fixes.
    let planted = imap_spec(&[
        ("preset", "workmail"),
        ("region", "eu-west-1"),
        ("host", "169.254.169.254"),
        ("port", "no number"),
        ("security", "none"),
    ]);
    assert_eq!(planted, Ok(workmail("eu-west-1", None)));
    let capitals = imap_spec(&[("preset", "workmail"), ("region", "US-EAST-1")]);
    assert_eq!(capitals, Ok(workmail("us-east-1", None)));

    let host = ("host", "mail.example.org");
    for (pairs, port, tls) in [
        (
            &[host, ("security", "starttls"), ("port", "143")][..],
            143,
            ImapTls::StartTls,
        ),
        (&[host, ("security", "StartTLS")], 143, ImapTls::StartTls),
        (&[host, ("port", "143")], 143, ImapTls::Implicit),
        (&[host, ("security", "implicit")], 993, ImapTls::Implicit),
        (
            &[host, ("security", " "), ("port", "")],
            993,
            ImapTls::Implicit,
        ),
    ] {
        let expected = custom("mail.example.org", port, tls);
        assert_eq!(imap_spec(pairs), Ok(expected), "{pairs:?}");
    }
}

#[test]
fn a_host_and_a_client_id_must_look_like_one() {
    for bad in [
        "imap.zoho.com/evil",
        "a b",
        "[mail.example.org]",
        "a..b",
        "a.example..",
        "imap.mail.us-east-1.awsapps.com;",
        "\"mail.example.org\"",
        "<b>.invalid",
        "a!b.invalid",
        "-a.invalid",
        "a.-b.invalid",
        "a-.invalid",
        "a.b-",
        "a-.example",
        "m\u{fc}nchen.invalid",
        "mail.example.org\u{fe0f}",
        "127.1",
        "2130706433",
        "127.0.0.0x1",
        "mail.0X7F",
    ] {
        assert_eq!(wrong(imap_spec(&[("host", bad)])), ["host"], "{bad}");
    }
    for good in [
        "mail.example.org.",
        "xn--mnchen-3ya.de",
        "my_server",
        "a-b.example",
        "10.0.0.1",
        "3com.example",
    ] {
        assert!(imap_spec(&[("host", good)]).is_ok(), "{good}");
    }
    let label = "a".repeat(63);
    assert!(imap_spec(&[("host", &format!("{label}.example"))]).is_ok());
    let longer = format!("a{label}.example");
    assert_eq!(wrong(imap_spec(&[("host", &longer)])), ["host"]);
    let long = "c".repeat(3_000_000);
    for client in ["c", "a\nb", long.as_str()] {
        let spec = graph_spec(&[("tenantId", FakeGraph::TENANT), ("clientId", client)]);
        let errors = spec.unwrap_err();
        assert_eq!(
            errors["clientId"],
            ["Use the application (client) id, a GUID."]
        );
    }
}

#[test]
fn unknown_or_missing_keys_are_named() {
    let host = ("host", "mail.example.org");
    assert_eq!(wrong(imap_spec(&[host, ("useSsl", "false")])), ["useSsl"]);

    let graph = graph_spec(&[("tenantId", "<guid>")]);
    assert_eq!(wrong(graph), ["clientId", "tenantId"]);
    for tenant in [
        "a/../b",
        "..",
        "contoso",
        "contoso.com/x",
        "contoso.com?x",
        "%2e%2e.com",
        "a..com",
        "-a.com",
        "common",
        "11111111-2222-3333-4444-55555555555g",
    ] {
        let spec = graph_spec(&[("tenantId", tenant), ("clientId", FakeGraph::CLIENT)]);
        assert_eq!(wrong(spec), ["tenantId"], "{tenant}");
    }
    for tenant in [FakeGraph::TENANT, "contoso.onmicrosoft.com", "Contoso.COM"] {
        let spec = graph_spec(&[("tenantId", tenant), ("clientId", FakeGraph::CLIENT)]);
        let expected = ConnectionSpec::Graph {
            tenant_id: tenant.to_owned(),
            client_id: FakeGraph::CLIENT.to_owned(),
            account: None,
        };
        assert_eq!(spec, Ok(expected), "{tenant}");
    }

    // All wrong fields at once, and no value of a field that nobody asked for.
    let all = imap_spec(&[
        ("host", "user@mail.example.org"),
        ("port", "70000"),
        ("security", "none"),
        ("accountEmail", "nobody"),
        ("password", "hunter2"),
        ("allowPlaintext", "true"),
    ]);
    let errors = all.unwrap_err();
    assert_eq!(
        errors.keys().collect::<Vec<_>>(),
        [
            "accountEmail",
            "allowPlaintext",
            "host",
            "password",
            "port",
            "security"
        ]
    );
    assert!(!format!("{errors:?}").contains("hunter2"), "{errors:?}");

    for port in ["0", "-1", "99 3", "+993"] {
        let spec = imap_spec(&[host, ("port", port)]);
        assert_eq!(wrong(spec), ["port"], "{port}");
    }
    // A wrong sign-in method does not hide what else is wrong.
    let both = ConnectionSpec::parse(
        ProviderId::Imap,
        AuthMethod::GraphAppOAuth,
        &map(&[("port", "x")]),
    );
    let text = "The sign-in method GraphAppOAuth is not supported here.";
    assert_eq!(both.as_ref().unwrap_err()["auth"], [text]);
    assert_eq!(wrong(both), ["auth", "host", "port"]);
    assert_eq!(wrong(imap_spec(&[])), ["host"]);
    assert!(imap_spec(&[("host", "[2606:4700:4700::1111]")]).is_ok());

    for (provider, auth, key) in [
        (
            ProviderId::Gmail,
            AuthMethod::GmailServiceAccountDwd,
            "provider",
        ),
        (ProviderId::Imap, AuthMethod::GraphAppOAuth, "auth"),
        (ProviderId::Graph, AuthMethod::ImapBasic, "auth"),
    ] {
        let settings = map(&[
            host,
            ("tenantId", FakeGraph::TENANT),
            ("clientId", FakeGraph::CLIENT),
        ]);
        let spec = ConnectionSpec::parse(provider, auth, &settings);
        assert_eq!(wrong(spec), [key], "{provider:?} {auth:?}");
    }
}

fn connectors(imap: ImapSettings, limits: LimitSettings, urls: BaseUrls) -> Arc<Connectors> {
    Connectors::new(imap, GraphSettings::default(), limits, urls).unwrap()
}

fn graph_connectors(fake: &FakeGraph) -> Arc<Connectors> {
    connectors(
        ImapSettings::default(),
        LimitSettings::default(),
        fake.urls(),
    )
}

fn graph_at(mailbox: &str, secret: &str) -> Endpoint {
    Endpoint {
        spec: ConnectionSpec::Graph {
            tenant_id: FakeGraph::TENANT.into(),
            client_id: FakeGraph::CLIENT.into(),
            account: None,
        },
        credential: Credential {
            auth: AuthMethod::GraphAppOAuth,
            secret: SecretString::from(secret),
        },
        mailbox: Account::parse(mailbox).unwrap(),
    }
}

fn imap_settings(fake: &FakeImap) -> ImapSettings {
    ImapSettings {
        allowed_private_hosts: vec!["localhost".into()],
        allowed_ports: vec![fake.port()],
        extra_ca_file: Some(fake.ca_file()),
    }
}

fn imap_at(fake: &FakeImap, mailbox: &str) -> Endpoint {
    Endpoint {
        spec: custom("localhost", fake.port(), ImapTls::Implicit),
        credential: Credential {
            auth: AuthMethod::ImapBasic,
            secret: SecretString::from(PASSWORD),
        },
        mailbox: Account::parse(mailbox).unwrap(),
    }
}

fn check(error: &MailError, code: &str, class: ErrorClass) {
    assert_eq!((error.code.as_str(), error.class), (code, class));
}

#[tokio::test]
async fn graph_new_13_a_read_only_app_fails_the_test_and_a_wrong_secret_is_named() {
    let fake = FakeGraph::start().await;
    fake.add_mailbox(NEW);
    fake.add_folder(NEW, &["Inbox", "Projects"]);
    for _ in 0..3 {
        let mail = message(None, "s", "hello", &[]);
        fake.add_message(NEW, &["Inbox"], &mail, "2026-01-05T10:00:00Z", 10);
    }
    let folders = fake.folders(NEW);
    let connectors = graph_connectors(&fake);
    let at = graph_at(NEW, FakeGraph::SECRET);

    let probe = connectors.probe(Side::To, &at).await.unwrap();
    let expected = Probe {
        folders: folders.len() as u64,
        messages: Some(3),
    };
    assert_eq!(probe, expected);
    let asked = fake.json_bodies("POST /mailFolders");
    assert_eq!(asked, [serde_json::json!({"displayName": ""})]);

    fake.fault("POST /mailFolders", 1, Fault::Status(403));
    let error = connectors.probe(Side::To, &at).await.unwrap_err();
    check(&error, "graph:403:ErrorAccessDenied", ErrorClass::Fatal);
    // Neither "may write" nor "may not": the test has no result.
    fake.fault("POST /mailFolders", 1, Fault::Status(500));
    let error = connectors.probe(Side::To, &at).await.unwrap_err();
    assert_eq!(error.code.as_str(), "graph:500:InternalServerError");

    let error = connectors
        .probe(Side::To, &graph_at(NEW, "wrong secret"))
        .await
        .unwrap_err();
    check(&error, "graph:token:invalid_client", ErrorClass::Fatal);

    assert_eq!(fake.folders(NEW), folders);
    assert_eq!(fake.folder(NEW, &["Inbox"]).len(), 3);
    let changed = |line: &String| line.starts_with("PATCH ") || line.starts_with("DELETE ");
    assert!(!fake.requests().iter().any(changed));
}

/// A Microsoft 365 that answers the write check as told. Its mailbox has the folder `listed-1`,
/// and every folder with a fixed name is `std-1`.
async fn write_check(
    status: u16,
    body: &'static str,
    removal: u16,
) -> (Result<Probe, MailError>, Vec<String>, String) {
    write_check_after(false, status, body, removal).await
}

/// With `slow`, the folders below the first of two take 41 s, so the second one is not asked.
async fn write_check_after(
    slow: bool,
    status: u16,
    body: &'static str,
    removal: u16,
) -> (Result<Probe, MailError>, Vec<String>, String) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    let server = Router::new().fallback(move |method: Method, uri: Uri| {
        let kept = kept.clone();
        async move {
            let path = uri.path().to_owned();
            kept.lock().unwrap().push(format!("{method} {path}"));
            let (status, body) = if path.ends_with("/token") {
                (200, r#"{"access_token":"t","expires_in":3599}"#)
            } else if method == Method::POST {
                (status, body)
            } else if method == Method::DELETE {
                (removal, "")
            } else if path.ends_with("/childFolders") {
                tokio::time::sleep(Duration::from_secs(41)).await;
                (200, r#"{"value":[]}"#)
            } else if path.ends_with("/mailFolders") && slow {
                (
                    200,
                    r#"{"value":[{"id":"listed-1","childFolderCount":1},{"id":"listed-2","childFolderCount":1}]}"#,
                )
            } else if path.ends_with("/mailFolders") {
                (
                    200,
                    r#"{"value":[{"id":"listed-1","displayName":"A","childFolderCount":0}]}"#,
                )
            } else {
                (200, r#"{"id":"std-1","childFolderCount":0}"#)
            };
            (axum::http::StatusCode::from_u16(status).unwrap(), body)
        }
    });
    tokio::spawn(async move { axum::serve(listener, server).await });
    let urls = BaseUrls {
        graph: base.clone(),
        graph_login: base.clone(),
        google: base.clone(),
        google_token: base,
    };
    let connectors = connectors(ImapSettings::default(), LimitSettings::default(), urls);
    let (log, _guard) = Log::start();
    let at = graph_at(NEW, "any");
    let probe = if slow {
        let asked = || {
            seen.lock()
                .unwrap()
                .iter()
                .any(|l| l.contains("/childFolders"))
        };
        timed(&connectors, Side::To, at, asked).await.0
    } else {
        connectors.probe(Side::To, &at).await
    };
    let removed = seen.lock().unwrap().clone();
    let removed = removed
        .iter()
        .filter_map(|line| line.strip_prefix("DELETE /v1.0/users/user%40new.example.com/"))
        .map(str::to_owned)
        .collect();
    let warnings = log.text().lines().filter(|l| l.contains("WARN")).collect();
    (probe, removed, warnings)
}

/// Graph refuses a folder without a name. A server that makes one all the same gets it removed,
/// but only what is surely new.
#[tokio::test]
async fn the_test_removes_only_a_folder_that_it_surely_made() {
    let left = "graph:test-folder-left";
    let (probe, removed, warnings) = write_check(201, r#"{"id":"made/1="}"#, 204).await;
    assert!(probe.is_ok(), "{probe:?}");
    assert_eq!(removed, ["mailFolders/made%2F1%3D"]);
    assert_eq!(warnings, "");

    let (probe, removed, warnings) = write_check(201, r#"{"id":"made-1"}"#, 500).await;
    assert!(probe.is_ok(), "{probe:?}");
    assert_eq!(removed.len(), 1);
    assert!(warnings.contains(left), "{warnings}");

    for (status, body) in [
        (200, r#"{"id":"made-1"}"#),
        (204, ""),
        (201, ""),
        (201, "<html>"),
        (201, r#"{"id":""}"#),
        (201, r#"{"id":"."}"#),
        (201, r#"{"id":".."}"#),
        // In the list that was just read.
        (201, r#"{"id":"listed-1"}"#),
        (201, r#"{"id":"std-1"}"#),
        // The fixed name of a folder, which no id is.
        (201, r#"{"id":"inbox"}"#),
        (201, r#"{"id":"DeletedItems"}"#),
    ] {
        let (probe, removed, warnings) = write_check(status, body, 204).await;
        assert!(probe.is_ok(), "{status} {body}: {probe:?}");
        assert_eq!(removed, [""; 0], "{status} {body}");
        assert_eq!(
            warnings.matches(left).count(),
            1,
            "{status} {body}: {warnings}"
        );
    }
}

/// Only a refusal of the empty name says that the right to write is there.
#[tokio::test]
async fn a_400_passes_only_when_graph_says_what_it_refused() {
    let (probe, removed, _) =
        write_check(400, r#"{"error":{"code":"ErrorInvalidRequest"}}"#, 204).await;
    assert!(probe.is_ok(), "{probe:?}");
    assert_eq!(removed, [""; 0]);
    // One line for the log says what Graph said.
    let failed = |probe: Result<Probe, MailError>, warnings: &str, said: &str| {
        check(
            &probe.unwrap_err(),
            "graph:write-check-failed",
            ErrorClass::Fatal,
        );
        assert_eq!(warnings.lines().count(), 1, "{warnings}");
        assert!(warnings.contains(said), "{warnings}");
    };
    for code in [
        "ErrorAccessDenied",
        "Authorization_RequestDenied",
        "ErrorInvalidUser",
        "ErrorNonExistentMailbox",
        "MailboxNotEnabledForRESTAPI",
        "mailboxnotsupportedforrestapi",
    ] {
        let body = format!(r#"{{"error":{{"code":"{code}","message":"of {NEW}"}}}}"#).leak();
        let (probe, _, warnings) = write_check(400, body, 204).await;
        assert!(!warnings.contains(NEW), "{warnings}");
        failed(probe, &warnings, code);
    }
    for body in [
        "",
        "<html>Bad Request</html>",
        r#"{"error":{"code":"a b"}}"#,
    ] {
        let (probe, _, warnings) = write_check(400, body, 204).await;
        failed(probe, &warnings, "graph:400:unknown");
    }
}

/// A list that is not complete cannot say that a folder is new.
#[tokio::test]
async fn a_test_that_did_not_read_every_folder_removes_nothing() {
    let made = r#"{"id":"made-1"}"#;
    let (probe, removed, warnings) = write_check_after(true, 201, made, 204).await;
    let expected = Probe {
        folders: 3,
        messages: None,
    };
    assert_eq!(probe, Ok(expected));
    assert_eq!(removed, [""; 0]);
    assert_eq!(
        warnings.matches("graph:test-folder-left").count(),
        1,
        "{warnings}"
    );
}

/// Whoever does not know whether the folder was made says that it may be there.
#[tokio::test]
async fn a_write_check_without_a_clear_answer_leaves_a_warning() {
    let fake = FakeGraph::start().await;
    fake.add_mailbox(NEW);
    let connectors = graph_connectors(&fake);
    let at = graph_at(NEW, FakeGraph::SECRET);
    let warned = |log: &Log| log.text().matches("graph:test-folder-left").count();

    for (fault, times) in [
        (Fault::ApplyThenDrop, 1),
        (Fault::ApplyThenStatus(504, String::new()), 1),
        (Fault::Status(403), 0),
        (Fault::Status(429), 0),
    ] {
        let (log, _guard) = Log::start();
        fake.fault("POST /mailFolders", 1, fault.clone());
        assert!(connectors.probe(Side::To, &at).await.is_err(), "{fault:?}");
        assert_eq!(warned(&log), times, "{fault:?}");
    }

    // The throttle of the last one holds the next requests back for a while.
    let connectors = graph_connectors(&fake);
    let (log, _guard) = Log::start();
    fake.fault("POST /mailFolders", 1, Fault::Delay(HOUR));
    let posts = || made(&fake);
    let before = posts();
    let (probe, _) = timed(&connectors, Side::To, at, || posts() > before).await;
    check(&probe.unwrap_err(), "graph:timeout", TRANSIENT);
    assert_eq!(warned(&log), 1, "{}", log.text());
}

/// How often the write check was sent.
fn made(fake: &FakeGraph) -> usize {
    let requests = fake.requests();
    let sent = |line: &&String| line.starts_with("POST ") && line.ends_with("/mailFolders");
    requests.iter().filter(sent).count()
}

/// The folders with a fixed name are seven requests before the first list.
#[tokio::test]
async fn a_slow_microsoft_365_still_passes_the_test() {
    let fake = FakeGraph::start().await;
    fake.add_mailbox(NEW);
    fake.fault("*", usize::MAX, Fault::Delay(Duration::from_secs(9)));
    let connectors = graph_connectors(&fake);
    let asked = || !fake.requests().is_empty();
    let at = graph_at(NEW, FakeGraph::SECRET);
    let (probe, _) = timed(&connectors, Side::To, at, asked).await;
    assert_eq!(probe.unwrap().messages, None);
    assert_eq!(made(&fake), 1);
}

/// Graph needs a request for each folder that has folders, so these do not fit into a test. Such a
/// mailbox passes all the same, or its owner could never start.
#[tokio::test]
async fn a_mailbox_with_very_many_folders_passes_the_test() {
    for (parents, delay) in [(1_100, 0), (700, 100)] {
        let fake = FakeGraph::start().await;
        fake.add_mailbox(NEW);
        for number in 0..parents {
            fake.add_folder(NEW, &[&format!("p{number}"), "c"]);
        }
        if delay > 0 {
            fake.fault("*", usize::MAX, Fault::Delay(Duration::from_millis(delay)));
        }
        let connectors = graph_connectors(&fake);
        let at = graph_at(NEW, FakeGraph::SECRET);
        let asked = || !fake.requests().is_empty();
        let (probe, took) = timed(&connectors, Side::To, at.clone(), asked).await;
        let probe = probe.unwrap();
        assert!(probe.folders >= 500, "{}", probe.folders);
        assert_eq!(probe.messages, None);
        assert!((40..=60).contains(&took), "{took}");
        assert_eq!(made(&fake), 1);
        assert!(!fake.requests().iter().any(|l| l.starts_with("DELETE ")));

        // A run reads them all, however long that takes. Shown once: it is the slower half.
        if delay > 0 {
            let run = connectors.destination(&at).await.unwrap();
            let ticks = pause();
            let start = Instant::now();
            let folders = run.list_folders().await.unwrap();
            assert!(start.elapsed() > Duration::from_secs(60));
            ticks.abort();
            tokio::time::resume();
            assert!(folders.len() > 2 * parents, "{}", folders.len());
        }
    }
}

/// Stops the real clock, so that a wait of minutes costs nothing. A paused clock jumps to the next
/// timer while a request is on the wire: the ticks keep that next timer close. Abort them to end.
fn pause() -> JoinHandle<()> {
    tokio::time::pause();
    tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
}

/// Waits until the server has the request, then stops the real clock.
async fn until(seen: impl Fn() -> bool) -> JoinHandle<()> {
    while !seen() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    pause()
}

/// Runs a test of the connection against a server that stops answering at the request that `seen`
/// waits for.
async fn timed(
    connectors: &Arc<Connectors>,
    side: Side,
    at: Endpoint,
    seen: impl Fn() -> bool,
) -> (Result<Probe, MailError>, u64) {
    let connectors = Arc::clone(connectors);
    let start = Instant::now();
    let probe = tokio::spawn(async move { connectors.probe(side, &at).await });
    let ticks = until(seen).await;
    let probe = probe.await.unwrap();
    let took = start.elapsed().as_secs();
    ticks.abort();
    tokio::time::resume();
    (probe, took)
}

const TRANSIENT: ErrorClass = ErrorClass::Transient { retry_after: None };
const HOUR: Duration = Duration::from_secs(3600);

#[tokio::test]
async fn an_imap_test_ends_in_time_and_frees_its_slot() {
    let fake = FakeImap::start('/').await;
    fake.add_user(OLD, PASSWORD);
    fake.add_folder(OLD, "a", "");
    let limits = LimitSettings {
        imap_connections: 1,
        ..LimitSettings::default()
    };
    let connectors = connectors(imap_settings(&fake), limits, BaseUrls::default());
    let asked = |name: &str| fake.commands().iter().any(|line| line.starts_with(name));

    // A count that never comes is no reason to refuse the mailbox.
    fake.fault("STATUS", 1, Fault::Delay(HOUR));
    let (probe, took) = timed(&connectors, Side::From, imap_at(&fake, OLD), || {
        asked("STATUS")
    })
    .await;
    let expected = Probe {
        folders: 2,
        messages: None,
    };
    assert_eq!(probe, Ok(expected));
    assert!((19..=21).contains(&took), "{took}");

    let lists = || {
        fake.commands()
            .iter()
            .filter(|l| l.starts_with("LIST"))
            .count()
    };
    let before = lists();
    fake.fault("LIST", 1, Fault::Delay(HOUR));
    let (probe, took) = timed(&connectors, Side::From, imap_at(&fake, OLD), || {
        lists() > before
    })
    .await;
    check(&probe.unwrap_err(), "imap:timeout", TRANSIENT);
    assert!((59..=61).contains(&took), "{took}");

    let at = imap_at(&fake, OLD);
    let next = timeout(Duration::from_secs(10), connectors.probe(Side::From, &at)).await;
    assert!(next.expect("the slot is still taken").is_ok());
}

#[tokio::test]
async fn a_graph_test_ends_in_time() {
    let fake = FakeGraph::start().await;
    fake.add_mailbox(NEW);
    let connectors = graph_connectors(&fake);
    let at = graph_at(NEW, FakeGraph::SECRET);
    let inbox = || {
        fake.requests()
            .iter()
            .any(|line| line.contains("/mailFolders/inbox"))
    };

    fake.fault("GET /mailFolders/inbox", 1, Fault::Delay(HOUR));
    let (probe, took) = timed(&connectors, Side::To, at.clone(), inbox).await;
    check(&probe.unwrap_err(), "graph:timeout", TRANSIENT);
    assert!((59..=61).contains(&took), "{took}");
    assert!(connectors.probe(Side::To, &at).await.is_ok());

    // Microsoft asks for an hour. The next test must not sit that hour out.
    let after = Fault::StatusWithRetryAfter(429, "3600".into());
    fake.fault("GET /mailFolders/inbox", 1, after);
    let error = connectors.probe(Side::To, &at).await.unwrap_err();
    assert_eq!(error.code.as_str(), "graph:429:throttled");
    tokio::time::pause();
    let start = Instant::now();
    let error = connectors.probe(Side::To, &at).await.unwrap_err();
    check(&error, "graph:timeout", TRANSIENT);
    assert_eq!(start.elapsed().as_secs(), 60);
}

/// The same address at another server is another mailbox.
#[tokio::test]
async fn the_same_address_at_another_server_waits_for_nobody() {
    let (one, other) = (FakeImap::start('/').await, FakeImap::start('/').await);
    one.add_user(OLD, PASSWORD);
    other.add_user(OLD, PASSWORD);
    // One file with the authorities of both servers.
    let both = std::env::temp_dir().join(format!("emaigrator-both-{}.pem", one.port()));
    let authorities = [one.ca_file(), other.ca_file()].map(|file| std::fs::read(file).unwrap());
    std::fs::write(&both, authorities.concat()).unwrap();
    let settings = ImapSettings {
        allowed_private_hosts: vec!["localhost".into()],
        allowed_ports: vec![one.port(), other.port()],
        extra_ca_file: Some(both.clone()),
    };
    let limits = LimitSettings {
        imap_connections: 1,
        ..LimitSettings::default()
    };
    let connectors = connectors(settings, limits, BaseUrls::default());
    let _held = connectors.source(&imap_at(&one, OLD)).await.unwrap();
    let at = imap_at(&other, OLD);
    let second = timeout(Duration::from_secs(10), connectors.source(&at)).await;
    std::fs::remove_file(both).unwrap();
    assert!(second.expect("it waited for another server").is_ok());
}

#[tokio::test]
async fn probe_reads_an_imap_mailbox() {
    let fake = FakeImap::start('/').await;
    fake.add_user(OLD, PASSWORD);
    let mail = message(None, "s", "hello", &[]);
    for number in 0..12 {
        let folder = if number == 0 {
            "INBOX".to_owned()
        } else {
            format!("f{number}")
        };
        fake.add_folder(OLD, &folder, "");
        // 11 folders with 200 each, and 1,200 in the inbox.
        for _ in 0..if number == 0 { 1200 } else { 200 } {
            fake.append(OLD, &folder, "", DATE, &mail);
        }
    }
    // Nothing is copied from there, so nobody may count it.
    fake.add_folder(OLD, "user/ann", "");
    fake.append(OLD, "user/ann", "", DATE, &mail);
    let connectors = connectors(
        imap_settings(&fake),
        LimitSettings::default(),
        BaseUrls::default(),
    );
    let probe = connectors.probe(Side::From, &imap_at(&fake, OLD)).await;
    let expected = Probe {
        folders: 12,
        messages: Some(3400),
    };
    assert_eq!(probe, Ok(expected));
    for line in fake.commands() {
        let word = line.split(' ').next().unwrap_or_default();
        let reads = ["AUTHENTICATE", "CAPABILITY", "NAMESPACE", "LIST", "STATUS"];
        assert!(reads.contains(&word), "{line}");
    }

    // A folder that gives no count makes the total unknown, not smaller.
    fake.answer("STATUS", 1, "NO not allowed");
    let probe = connectors.probe(Side::From, &imap_at(&fake, OLD)).await;
    let expected = Probe {
        folders: 12,
        messages: None,
    };
    assert_eq!(probe, Ok(expected));
    // A folder that holds no mail has none to count.
    fake.add_folder(OLD, "f1", "\\Noselect");
    let probe = connectors.probe(Side::From, &imap_at(&fake, OLD)).await;
    assert_eq!(probe.unwrap().messages, Some(3200));
}

#[tokio::test]
async fn a_side_the_provider_cannot_serve_is_refused() {
    let connectors = connectors(
        ImapSettings::default(),
        LimitSettings::default(),
        BaseUrls::default(),
    );
    let graph = graph_at(NEW, FakeGraph::SECRET);
    // With a way to sign in that IMAP does not have, so nothing is asked.
    let mut imap = graph.clone();
    imap.spec = custom("mail.example.org", 993, ImapTls::Implicit);
    let mut gmail = graph.clone();
    gmail.spec = ConnectionSpec::Gmail { account: None };
    gmail.credential.auth = AuthMethod::GmailServiceAccountDwd;
    for (at, code) in [(&imap, "imap:config"), (&gmail, "gmail:config")] {
        let error = connectors.probe(Side::To, at).await.unwrap_err();
        check(&error, code, ErrorClass::Fatal);
        let error = connectors.destination(at).await.map(drop);
        check(&error.unwrap_err(), code, ErrorClass::Fatal);
    }
    assert!(emaigrator_core::explain(&emaigrator_core::ErrorCode::new("gmail:config")).is_some());
}

struct Journal;

#[async_trait]
impl WriteJournal for Journal {
    async fn draft_created(&self, _id: &DestId) -> Result<(), MailError> {
        Ok(())
    }
}

/// Writes 10 messages at the same time.
async fn write_ten(connectors: &Connectors, mailbox: &str, first: u8) {
    let at = graph_at(mailbox, FakeGraph::SECRET);
    let destination = connectors.destination(&at).await.unwrap();
    let inbox = FolderPath(vec!["Inbox".into()]);
    let to = destination.ensure_folder(&inbox).await.unwrap();
    let writes = (first..first + 10).map(|number| {
        let (destination, to) = (&destination, &to);
        async move {
            let id = format!("<m{number}@example.com>");
            let meta = MessageMeta {
                at: SourceRef(format!("1:{number}")),
                identity: IdentityKey::from_message_id(&id).unwrap(),
                message_id: Some(id.clone()),
                received_at: None,
                subject: None,
                flags: Flags::default(),
                labels: Vec::new(),
                size: None,
                attachments: Attachments::Unknown,
                kind: ItemKind::Mail,
            };
            let request = WriteRequest {
                meta: &meta,
                raw: RawMessage(Bytes::from(message(Some(&id), "s", "hello", &[]))),
                key: MigrationKey([number; 32]),
                attempt: Attempt::First,
                taken: &[],
            };
            destination.write(to, request, &Journal).await.unwrap();
        }
    });
    futures_util::future::join_all(writes).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn two_writers_for_one_mailbox_share_the_four_slots() {
    for (other, shared) in [
        ("USER@New.Example.com", true),
        ("other@new.example.com", false),
    ] {
        let fake = FakeGraph::start().await;
        fake.add_mailbox(NEW);
        fake.add_mailbox(other);
        fake.fault("*", 10_000, Fault::Delay(Duration::from_millis(20)));
        let connectors = graph_connectors(&fake);
        tokio::join!(
            write_ten(&connectors, NEW, 0),
            write_ten(&connectors, other, 10)
        );
        let most = fake.most_open_requests();
        if shared {
            assert!(most <= 4, "{most}");
        } else {
            assert!(most > 4, "{most}");
        }
    }
}

#[tokio::test]
async fn a_scan_and_a_copy_share_the_imap_limit() {
    let other_case = "User@OLD.example.com";
    let fake = FakeImap::start('/').await;
    fake.add_user(OLD, PASSWORD);
    fake.add_user(other_case, PASSWORD);
    let limits = LimitSettings {
        imap_connections: 1,
        ..LimitSettings::default()
    };
    let connectors = connectors(imap_settings(&fake), limits, BaseUrls::default());
    let scan = connectors.source(&imap_at(&fake, OLD)).await.unwrap();
    let at = imap_at(&fake, other_case);
    let mut copy = Box::pin(connectors.source(&at));
    let early = timeout(Duration::from_millis(300), &mut copy).await;
    assert!(early.is_err(), "the second source did not wait");
    assert_eq!(fake.commands().len(), 1, "{:?}", fake.commands());
    drop(scan);
    let late = timeout(Duration::from_secs(10), copy).await;
    assert!(late.unwrap().is_ok());
    assert_eq!(fake.commands().len(), 2);
}

#[test]
fn beta_import_stops_the_start() {
    let start = |imap: ImapSettings, import_mode| {
        let graph = GraphSettings { import_mode };
        let limits = LimitSettings::default();
        Connectors::new(imap, graph, limits, BaseUrls::default())
            .err()
            .map(|error| error.to_string())
    };
    assert_eq!(start(ImapSettings::default(), GraphImport::Standard), None);
    let error = start(ImapSettings::default(), GraphImport::BetaImportMime).unwrap();
    assert!(error.contains("graph.import_mode"), "{error}");

    let missing = ImapSettings {
        extra_ca_file: Some("/no/such/file.pem".into()),
        ..ImapSettings::default()
    };
    let error = start(missing, GraphImport::Standard).unwrap();
    assert!(error.contains("imap.extra_ca_file"), "{error}");
}

#[test]
fn providers_offer_only_the_lead_path() {
    let [imap, graph] = providers() else {
        panic!("{:?}", providers())
    };
    assert_eq!(imap.id, ProviderId::Imap);
    assert!(imap.can_be_source && !imap.can_be_destination && !imap.can_batch);
    assert_eq!(imap.supported_auth, [AuthMethod::ImapBasic]);
    assert_eq!(graph.id, ProviderId::Graph);
    assert!(!graph.can_be_source && graph.can_be_destination && graph.can_batch);
    assert_eq!(graph.supported_auth, [AuthMethod::GraphAppOAuth]);
}
