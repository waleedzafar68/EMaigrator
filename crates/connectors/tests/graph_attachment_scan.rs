//! The attachments of mail that is already in Microsoft 365, as a check and repair reads them.

#![expect(
    clippy::unwrap_used,
    reason = "test helpers, not reached by allow-unwrap-in-tests"
)]

use std::time::Duration;

use emaigrator_connectors::{ConnectionSpec, ConnectorFactory, Connectors, Credential, Endpoint};
use emaigrator_core::{
    Account, Attachments, AuthMethod, DestId, ErrorClass, Folder, FolderPath, GraphSettings,
    ImapSettings, LimitSettings, MailDestination, Part,
};
use emaigrator_testkit::{FakeGraph, Fault, message};
use futures_util::TryStreamExt as _;

const USER: &str = "user@new.example.com";
const INBOX: [&str; 1] = ["Inbox"];
const RECEIVED: &str = "2026-05-01T09:30:00Z";
const FILE: &str = "POST /attachments";

/// The fake, its mailbox as the program opens it, and the Inbox.
async fn open() -> (FakeGraph, Box<dyn MailDestination>, Folder) {
    let fake = FakeGraph::start().await;
    fake.add_mailbox(USER);
    let connectors = Connectors::new(
        ImapSettings::default(),
        GraphSettings::default(),
        LimitSettings::default(),
        fake.urls(),
    );
    let at = Endpoint {
        spec: ConnectionSpec::Graph {
            tenant_id: FakeGraph::TENANT.into(),
            client_id: FakeGraph::CLIENT.into(),
            account: None,
        },
        credential: Credential {
            auth: AuthMethod::GraphAppOAuth,
            secret: FakeGraph::SECRET.into(),
        },
        mailbox: Account::parse(USER).unwrap(),
    };
    let to = connectors.unwrap().destination(&at).await.unwrap();
    let inbox = to.ensure_folder(&FolderPath(vec!["Inbox".into()])).await;
    (fake, to, inbox.unwrap())
}

/// One part more in a message of `message`.
fn with_part(raw: Vec<u8>, head: &str, body: &str) -> Vec<u8> {
    let text = String::from_utf8(raw).unwrap();
    let (rest, boundary) = text.trim_end().rsplit_once("\r\n--").unwrap();
    let boundary = boundary.strip_suffix("--").unwrap();
    let rest = rest.replace("multipart/mixed", "multipart/related");
    format!("{rest}\r\n--{boundary}\r\n{head}\r\n\r\n{body}\r\n--{boundary}--\r\n").into_bytes()
}

/// Name and type of each attachment.
fn shown(files: &Attachments) -> Vec<(String, String)> {
    let Attachments::Known(files) = files else {
        return vec![("unknown".into(), String::new())];
    };
    let text = |text: &Option<String>| text.clone().unwrap_or_default();
    let shown = files.iter().map(|f| (text(&f.name), text(&f.content_type)));
    shown.collect()
}

#[tokio::test]
async fn graph_new_5_inline_and_second_page_are_listed() {
    let (fake, to, inbox) = open().await;
    let picture = with_part(
        message(Some("<1@example.com>"), "s", "hello", &[]),
        "Content-Type: image/png; name=\"logo.png\"\r\nContent-ID: <logo@example.com>\r\nContent-Disposition: inline",
        "x",
    );
    let names: Vec<_> = (1..=12).map(|n| format!("{n}.bin")).collect();
    let files: Vec<_> = names.iter().map(|name| (name.as_str(), 100)).collect();
    let many = message(Some("<2@example.com>"), "s", "hello", &files);
    // Microsoft 365 shows it as an item, without a type.
    let forwarded = with_part(
        message(Some("<3@example.com>"), "s", "hello", &[]),
        "Content-Type: message/rfc822",
        "Subject: Offer\r\n\r\nx",
    );
    let plain = message(Some("<4@example.com>"), "s", "hello", &[]);
    for raw in [picture, many, forwarded, plain] {
        fake.add_message(USER, &INBOX, &raw, RECEIVED, 9);
    }
    let file = |name: &str, kind: &str| (name.to_owned(), kind.to_owned());
    let expected = [
        vec![file("logo.png", "image/png")],
        names
            .iter()
            .map(|name| file(name, "application/octet-stream"))
            .collect(),
        vec![file("Offer", "message/rfc822")],
        vec![],
    ];

    let entries: Vec<_> = to.list_entries(&inbox, true).try_collect().await.unwrap();
    let listed: Vec<_> = entries.iter().map(|e| shown(&e.attachments)).collect();
    assert_eq!(listed, expected);
    for (entry, expected) in entries.iter().zip(expected) {
        let files = to.attachments_of(&inbox, &entry.id).await.unwrap();
        assert_eq!(files, entry.attachments);
        assert_eq!(shown(&files), expected);
    }
    // Graph answers 400 to it (GRAPH-39).
    let requests = fake.requests();
    assert!(!requests.iter().any(|line| line.contains("contentId")));
}

#[tokio::test]
async fn attachments_of_shows_what_a_lost_answer_left() {
    let lost = [(1, Fault::ApplyThenDrop)];
    let refused = [(1, Fault::Delay(Duration::ZERO)), (1, Fault::Status(502))];
    for faults in [&lost[..], &refused] {
        let (fake, to, inbox) = open().await;
        let raw = message(Some("<1@example.com>"), "s", "hello", &[]);
        let id = DestId(fake.add_message(USER, &INBOX, &raw, RECEIVED, 9));
        for (times, fault) in faults {
            fake.fault(FILE, *times, fault.clone());
        }
        let parts = ["a.pdf", "b.pdf", "c.pdf"].map(|name| Part {
            name: name.into(),
            content_type: "application/pdf".into(),
            content_id: None,
            inline: false,
            bytes: vec![b'x'; 1_000].into(),
        });
        let error = to.add_attachments(&inbox, &id, parts.into()).await;
        let class = error.unwrap_err().class;
        assert!(matches!(class, ErrorClass::Transient { .. }), "{faults:?}");
        let files = to.attachments_of(&inbox, &id).await.unwrap();
        let first = ("a.pdf".to_owned(), "application/pdf".to_owned());
        assert_eq!(shown(&files), [first], "{faults:?}");
        // Without a size nobody can tell two files with one name apart.
        let Attachments::Known(files) = files else {
            unreachable!("shown")
        };
        assert!(files[0].size.is_some_and(|size| size >= 1_000));
    }
}
