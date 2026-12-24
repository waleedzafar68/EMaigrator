//! The settings parser, the factory and the connection test.
#![allow(clippy::unwrap_used, clippy::panic)]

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
use secrecy::SecretString;
use tokio::{net::TcpListener, time::timeout};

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
    // Only the whole name of one of the three regions.
    for host in [
        "imap.mail.mars-east-9.awsapps.com",
        "imap.mail.us-east-1.awsapps.com.example.org",
    ] {
        let spec = imap_spec(&[("host", host)]);
        assert_eq!(spec, Ok(custom(host, 993, ImapTls::Implicit)));
    }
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
        let spec = graph_spec(&[("tenantId", tenant), ("clientId", "c")]);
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
    for bad in ["imap.zoho.com/evil", "a b", "[mail.example.org]", "a..b"] {
        assert_eq!(wrong(imap_spec(&[("host", bad)])), ["host"], "{bad}");
    }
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

/// Graph refuses a folder without a name. A server that makes one all the same gets it removed.
#[tokio::test]
async fn a_folder_that_the_test_made_is_removed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let server = Router::new().fallback(move |method: Method, uri: Uri| async move {
        let path = uri.path().to_owned();
        log.lock().unwrap().push(format!("{method} {path}"));
        let (status, body) = if path.ends_with("/token") {
            (200, r#"{"access_token":"t","expires_in":3599}"#)
        } else if method == Method::POST {
            (201, r#"{"id":"made/1="}"#)
        } else if method == Method::DELETE {
            (204, "")
        } else if path.ends_with("/mailFolders") {
            (200, r#"{"value":[]}"#)
        } else {
            // A folder that every mailbox has, asked for by its fixed name.
            (200, r#"{"id":"standard","childFolderCount":0}"#)
        };
        (axum::http::StatusCode::from_u16(status).unwrap(), body)
    });
    tokio::spawn(async move { axum::serve(listener, server).await });
    let urls = BaseUrls {
        graph: base.clone(),
        graph_login: base.clone(),
        google: base.clone(),
        google_token: base,
    };
    let connectors = connectors(ImapSettings::default(), LimitSettings::default(), urls);
    let at = graph_at(NEW, "any");
    connectors.probe(Side::To, &at).await.unwrap();
    let last = seen.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        last,
        format!(
            "DELETE /v1.0/users/{}/mailFolders/made%2F1%3D",
            "user%40new.example.com"
        )
    );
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
        assert!(["AUTHENTICATE", "LIST", "STATUS"].contains(&word), "{line}");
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
    let mut imap = graph.clone();
    imap.spec = custom("mail.example.org", 993, ImapTls::Implicit);
    imap.credential.auth = AuthMethod::ImapBasic;
    let mut gmail = graph.clone();
    gmail.spec = ConnectionSpec::Gmail { account: None };
    gmail.credential.auth = AuthMethod::GmailServiceAccountDwd;
    for (side, at, code) in [
        (Side::From, &graph, "graph:config"),
        (Side::From, &gmail, "gmail:config"),
        (Side::To, &imap, "imap:config"),
        (Side::To, &gmail, "gmail:config"),
    ] {
        let error = connectors.probe(side, at).await.unwrap_err();
        check(&error, code, ErrorClass::Fatal);
        let error = match side {
            Side::From => connectors.source(at).await.map(drop),
            Side::To => connectors.destination(at).await.map(drop),
        };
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
