//! A Microsoft 365 mailbox read through the shipped factory, against the fake Microsoft 365 and a
//! small scripted server.
#![allow(clippy::unwrap_used, clippy::panic)]

mod log;

use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    http::{Method, StatusCode, Uri},
    serve::ListenerExt as _,
};
use emaigrator_connectors::{
    BaseUrls, ConnectionSpec, ConnectorFactory as _, Connectors, Credential, Endpoint, ImapTls,
};
use emaigrator_core::{
    Account, Attachments, AuthMethod, ErrorClass, ErrorCode, Flags, Folder, FolderPath, FolderRole,
    GraphSettings, IdentityFields, IdentityKey, ImapSettings, ItemKind, LimitSettings, ListItem,
    ListQuery, MailError, MailSource, MessageMeta, Probe, Side, SourceRef, Window, explain,
};
use emaigrator_testkit::{FakeGraph, FakeImap, Fault, message};
use futures_util::{StreamExt as _, future::join_all, stream};
use log::Log;
use serde_json::{Value, json};
use time::macros::datetime;
use tokio::{
    net::TcpListener,
    task::spawn_blocking,
    time::{Instant, sleep},
};

const USER: &str = "user@old.example.com";
const INBOX: [&str; 1] = ["Inbox"];
const RECEIVED: &str = "2026-05-01T09:30:00Z";
/// The pages of a listing, and the ids that it compares them with.
const LIST: &str = "GET /mailFolders/*/messages";
const FILES: &str = "GET /messages/*/attachments";
const VALUE: &str = "GET /messages/*/$value";
const TRANSIENT: ErrorClass = ErrorClass::Transient { retry_after: None };

/// For a test with a paused clock, which jumps over the time limits while a request is on the wire.
/// It moves at most `ms` at a time.
fn tick(ms: u64) {
    tokio::spawn(async move {
        loop {
            for _ in 0..1000 / ms {
                sleep(Duration::from_millis(ms)).await;
            }
            // It stands still while this runs, so a minute takes at least 60 ms of real time.
            let held = spawn_blocking(|| std::thread::sleep(Duration::from_millis(1)));
            held.await.unwrap();
        }
    });
}

/// No test waits for the budget of requests.
fn connectors(urls: BaseUrls) -> Arc<Connectors> {
    let limits = LimitSettings {
        graph_requests_per_10_min: 100_000_000,
        ..LimitSettings::default()
    };
    let (imap, graph) = (ImapSettings::default(), GraphSettings::default());
    Connectors::new(imap, graph, limits, urls).unwrap()
}

fn endpoint() -> Endpoint {
    Endpoint {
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
    }
}

async fn start() -> FakeGraph {
    let fake = FakeGraph::start().await;
    fake.add_mailbox(USER);
    fake
}

async fn open(urls: BaseUrls) -> Box<dyn MailSource> {
    connectors(urls).source(&endpoint()).await.unwrap()
}

fn mail(id: &str) -> Vec<u8> {
    message(Some(&format!("<{id}@example.com>")), "s", "text", &[])
}

fn add(fake: &FakeGraph, folder: &[&str], raw: &[u8]) -> String {
    fake.add_message(USER, folder, raw, RECEIVED, 9)
}

/// `n` messages, one each second.
fn fill(fake: &FakeGraph, folder: &[&str], n: usize) -> Vec<String> {
    let one = |n: usize| {
        let at = format!("2026-05-01T09:{:02}:{:02}Z", n / 60, n % 60);
        fake.add_message(USER, folder, &mail(&format!("m{n}")), &at, 9)
    };
    (0..n).map(one).collect()
}

async fn folder(source: &dyn MailSource, path: &[&str]) -> Folder {
    let folders = source.list_folders().await.unwrap();
    let found = folders.into_iter().find(|f| f.path.segments() == path);
    found.unwrap()
}

async fn list(
    source: &dyn MailSource,
    folder: &Folder,
    query: ListQuery,
) -> Vec<Result<ListItem, MailError>> {
    source.list_messages(folder, query).collect().await
}

fn meta(item: Result<ListItem, MailError>) -> MessageMeta {
    match item.unwrap() {
        ListItem::Message(meta) => *meta,
        ListItem::Unreadable { error, .. } => panic!("{error:?}"),
    }
}

async fn metas(source: &dyn MailSource, folder: &Folder) -> Vec<MessageMeta> {
    let items = list(source, folder, ListQuery::default()).await;
    items.into_iter().map(meta).collect()
}

async fn refs(source: &dyn MailSource, folder: &Folder) -> Vec<String> {
    let refs = source.list_refs(folder).map(|at| at.unwrap().0);
    refs.collect().await
}

/// Message-ID and folder of each message of the mailbox.
async fn whole(source: &dyn MailSource) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for folder in source.list_folders().await.unwrap() {
        for meta in metas(source, &folder).await {
            found.push((meta.message_id.unwrap(), folder.path.to_string()));
        }
    }
    found
}

const WITH_FILES: ListQuery = ListQuery {
    window: Window {
        since: None,
        before: None,
    },
    attachments: true,
};

fn at(id: &str) -> SourceRef {
    SourceRef(id.to_owned())
}

#[track_caller]
fn check(error: &MailError, code: &str, class: ErrorClass) {
    assert_eq!((error.code.as_str(), error.class), (code, class));
    assert!(explain(&error.code).is_some(), "{code} has no rule");
}

fn count(fake: &FakeGraph, part: &str) -> usize {
    let requests = fake.requests();
    requests.iter().filter(|line| line.contains(part)).count()
}

/// The right to read is enough.
#[track_caller]
fn only_reads(fake: &FakeGraph) {
    let mut requests = fake.requests();
    requests.retain(|line| !line.starts_with("GET ") && !line.ends_with("/oauth2/v2.0/token"));
    assert_eq!(requests, [""; 0]);
}

#[tokio::test]
async fn g13_nested_folders_are_listed_as_a_source() {
    let fake = start().await;
    add(&fake, &["Inbox", "Projects", "2026"], &mail("m1"));
    let source = open(fake.urls()).await;
    let folders = source.list_folders().await.unwrap();
    let nested = FolderPath(["Inbox", "Projects", "2026"].map(str::to_owned).into());
    let found = folders.iter().find(|folder| folder.path == nested).unwrap();
    assert_eq!((found.selectable, found.count), (true, Some(1)));
    let roles = folders
        .iter()
        .map(|f| f.role)
        .filter(|role| *role != FolderRole::None);
    assert_eq!(roles.count(), 6);
    let expected = (
        "m1@example.com".to_owned(),
        "Inbox/Projects/2026".to_owned(),
    );
    assert_eq!(whole(&*source).await, [expected]);
    only_reads(&fake);
}

/// The same person at an IMAP server, with the password `pw`.
async fn open_imap(imap: &FakeImap) -> Box<dyn MailSource> {
    let settings = ImapSettings {
        allowed_private_hosts: vec!["localhost".into()],
        allowed_ports: vec![imap.port()],
        extra_ca_file: Some(imap.ca_file()),
    };
    let (graph, limits) = (GraphSettings::default(), LimitSettings::default());
    let connectors = Connectors::new(settings, graph, limits, BaseUrls::default()).unwrap();
    let at = Endpoint {
        spec: ConnectionSpec::Imap {
            host: "localhost".into(),
            port: imap.port(),
            tls: ImapTls::Implicit,
            account: None,
        },
        credential: Credential {
            auth: AuthMethod::ImapBasic,
            secret: "pw".into(),
        },
        mailbox: Account::parse(USER).unwrap(),
    };
    connectors.source(&at).await.unwrap()
}

#[tokio::test]
async fn g40_same_subject_and_second_give_two_keys() {
    let (fake, imap) = (start().await, FakeImap::start('/').await);
    imap.add_user(USER, "pw");
    let mut expected = Vec::new();
    for body in ["one", "two"] {
        let raw = format!(
            "From: Ann <ann@example.com>\r\nTo: bob@example.com\r\nSubject: Report\r\n\r\n{body}\r\n"
        );
        add(&fake, &INBOX, raw.as_bytes());
        imap.append(
            USER,
            "INBOX",
            "",
            "01-May-2026 09:30:00 +0000",
            raw.as_bytes(),
        );
        let key = IdentityKey::from_fields(&IdentityFields {
            from: "\"Ann\" <ann@example.com>",
            to: "bob@example.com",
            subject: "Report",
            date: Some(datetime!(2026-05-01 09:30 UTC)),
            body,
        });
        assert!(key.as_str().starts_with("h2:"));
        expected.push((key, None));
    }
    assert_ne!(expected[0], expected[1]);
    let source = open(fake.urls()).await;
    let found = metas(&*source, &folder(&*source, &INBOX).await).await;
    let keys: Vec<_> = found
        .into_iter()
        .map(|m| (m.identity, m.message_id))
        .collect();
    assert_eq!(keys, expected);
    let source = open_imap(&imap).await;
    let inbox = source.list_folders().await.unwrap().remove(0);
    let found = metas(&*source, &inbox).await;
    let keys: Vec<_> = found
        .into_iter()
        .map(|m| (m.identity, m.message_id))
        .collect();
    assert_eq!(keys, expected);
}

/// Each server gives the header in a form of its own. A key of its own would be a second copy.
#[tokio::test]
async fn a_message_id_in_any_form_gives_the_key_of_the_imap_source() {
    let (fake, imap) = (start().await, FakeImap::start('/').await);
    imap.add_user(USER, "pw");
    for id in [
        "<a@x.example>",
        "<A@X.example>",
        "<a\r\n b@x.example>",
        "<a\r\n\tb@x.example>",
        "<a\tb@x.example>",
        "\r\n <a@x.example>",
        "a b",
        "<a@x.example> (comment)",
        "<>",
        "<a\0b@x.example>",
    ] {
        let raw = format!("Message-ID: {id}\r\nSubject: s\r\n\r\ntext");
        add(&fake, &INBOX, raw.as_bytes());
        imap.append(
            USER,
            "INBOX",
            "",
            "01-May-2026 09:30:00 +0000",
            raw.as_bytes(),
        );
    }
    let mut keys = Vec::new();
    for source in [open(fake.urls()).await, open_imap(&imap).await] {
        let folders = source.list_folders().await.unwrap();
        let inbox = folders.iter().find(|f| f.role == FolderRole::Inbox);
        let found = metas(&*source, inbox.unwrap()).await;
        let found = found.into_iter().map(|m| (m.identity, m.message_id));
        keys.push(found.collect::<Vec<_>>());
    }
    assert_eq!(keys[0].len(), 10);
    assert_eq!(keys[0], keys[1]);
    // Only the one without an id is read whole.
    assert_eq!(count(&fake, "/$value"), 1);
}

#[tokio::test]
async fn graph_new_14_search_folder_mail_is_listed_once() {
    let fake = start().await;
    let id = add(&fake, &INBOX, &mail("m1"));
    fake.add_search_folder(USER, "Unread", &[&id]);
    let source = open(fake.urls()).await;
    let folders = source.list_folders().await.unwrap();
    assert!(folders.iter().all(|folder| folder.path.name() != "Unread"));
    let expected = ("m1@example.com".to_owned(), "Inbox".to_owned());
    assert_eq!(whole(&*source).await, [expected]);
}

#[tokio::test]
async fn graph_new_15_listing_asks_for_no_body() {
    let fake = start().await;
    let raw = message(Some("<m1@example.com>"), "Hello", "twelve chars", &[]);
    let id = fake.add_message(USER, &INBOX, &raw, RECEIVED, 5_242_880);
    // The server reports no size.
    fake.add_message(USER, &INBOX, &mail("m2"), RECEIVED, -1);
    let source = open(fake.urls()).await;
    let found = metas(&*source, &folder(&*source, &INBOX).await).await;
    let expected = MessageMeta {
        at: SourceRef(id),
        identity: IdentityKey::from_message_id("m1@example.com").unwrap(),
        message_id: Some("m1@example.com".into()),
        received_at: Some(datetime!(2026-05-01 09:30 UTC)),
        subject: Some("Hello".into()),
        flags: Flags::default(),
        labels: Vec::new(),
        size: Some(5_242_880),
        attachments: Attachments::Unknown,
        kind: ItemKind::Mail,
    };
    assert!(found[0] == expected, "{:?}", found[0]);
    assert_eq!((found.len(), found[1].size), (2, None));

    let requests = fake.requests();
    let mut lists: Vec<_> = requests
        .iter()
        .filter(|l| l.contains("/messages?"))
        .collect();
    assert_eq!(
        lists.remove(0).split_once('?').unwrap().1,
        "$select=id,internetMessageId,subject,receivedDateTime,sentDateTime,isRead,isDraft,flag,categories&$expand=singleValueExtendedProperties%28%24filter%3Did%20eq%20%27Integer%200x0E08%27%29&$orderby=receivedDateTime%20asc&$top=100"
    );
    for line in lists {
        assert!(line.contains("$select=id&"), "{line}");
    }
    assert_eq!(count(&fake, "/$value"), 0);
    only_reads(&fake);
}

#[tokio::test]
async fn graph_source_window_is_exact() {
    let fake = start().await;
    let ids = [
        "2026-01-09T23:59:59Z",
        "2026-01-10T00:00:00Z",
        "2026-01-11T23:59:59Z",
        "2026-01-12T00:00:00Z",
    ]
    .map(|date| fake.add_message(USER, &INBOX, &mail(date), date, 9));
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    let (since, before) = (
        datetime!(2026-01-10 0:00 UTC),
        datetime!(2026-01-12 0:00 UTC),
    );
    let half = Duration::from_millis(500);
    for (since, before, expected) in [
        (Some(since), Some(before), &ids[1..3]),
        (Some(since), None, &ids[1..]),
        (None, Some(before), &ids[..3]),
        // The same moments at another place on earth.
        (
            Some(datetime!(2026-01-10 5:30 +5:30)),
            Some(datetime!(2026-01-11 19:00 -5)),
            &ids[1..3],
        ),
        // The server counts whole seconds.
        (Some(since + half), Some(before + half), &ids[2..]),
        (Some(since - half), Some(before - half), &ids[1..3]),
    ] {
        let query = ListQuery {
            window: Window { since, before },
            attachments: false,
        };
        let found = list(&*source, &inbox, query).await;
        let found: Vec<_> = found.into_iter().map(|item| meta(item).at.0).collect();
        assert_eq!(found, expected, "{since:?} {before:?}");
    }
    let filter = "&$filter=receivedDateTime%20ge%202026-01-10T00%3A00%3A00Z%20and%20receivedDateTime%20lt%202026-01-12T00%3A00%3A00Z";
    assert!(count(&fake, filter) >= 2);
}

/// As a person changes it in Outlook.
async fn patch(fake: &FakeGraph, id: &str, body: Value) {
    let client = reqwest::Client::new();
    let base = fake.urls().graph;
    let form = format!(
        "grant_type=client_credentials&scope=https%3A%2F%2Fgraph.microsoft.com%2F.default&client_id={}&client_secret=fake~client%2Bsecret%261%3D",
        FakeGraph::CLIENT
    );
    let token = client
        .post(format!("{base}/{}/oauth2/v2.0/token", FakeGraph::TENANT))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form);
    let token = token.send().await.unwrap().bytes().await.unwrap();
    let token: Value = serde_json::from_slice(&token).unwrap();
    let answer = client
        .patch(format!("{base}/v1.0/users/{USER}/messages/{id}"))
        .bearer_auth(token["access_token"].as_str().unwrap())
        .header("prefer", "IdType=\"ImmutableId\"")
        .header("content-type", "application/json")
        .body(body.to_string());
    assert_eq!(answer.send().await.unwrap().status(), 200);
}

#[tokio::test]
async fn graph_source_reads_flags_categories_and_bytes() {
    let fake = start().await;
    let raw = mail("m1");
    let id = add(&fake, &INBOX, &raw);
    let draft = add(&fake, &["Drafts"], &mail("d"));
    patch(
        &fake,
        &id,
        json!({ "isRead": true, "flag": { "flagStatus": "flagged" }, "categories": ["Red"] }),
    )
    .await;
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    let flags = Flags {
        seen: true,
        flagged: true,
        ..Flags::default()
    };
    let found = metas(&*source, &inbox).await.remove(0);
    assert_eq!(
        (found.flags, &found.labels[..]),
        (flags, &["Red".to_owned()][..])
    );

    let opened = source.open(&inbox, &at(&id)).await.unwrap();
    assert_eq!((opened.flags, opened.labels), (flags, found.labels));
    assert_eq!(opened.raw.0, raw);
    // The user moved it since: the id stays.
    fake.move_message(USER, &id, &["Sent Items"]);
    assert_eq!(source.open(&inbox, &at(&id)).await.unwrap().raw.0, raw);

    let drafts = folder(&*source, &["Drafts"]).await;
    let found = metas(&*source, &drafts).await.remove(0);
    assert!(found.at.0 == draft && found.flags.draft);

    let gone = source.open(&inbox, &at("AAMkNobody=")).await.unwrap_err();
    check(&gone, "graph:404:ErrorItemNotFound", ErrorClass::Gone);
    // It goes between the two requests.
    let there = at(&id);
    fake.before(VALUE, 0, move |fake| {
        fake.remove(USER, &["Sent Items"], &id);
    });
    let gone = source.open(&inbox, &there).await.unwrap_err();
    check(&gone, "graph:404:ErrorItemNotFound", ErrorClass::Gone);
}

/// One part more in a message of `message`.
fn with_part(raw: Vec<u8>, head: &str, body: &str) -> Vec<u8> {
    let text = String::from_utf8(raw).unwrap();
    let (rest, boundary) = text.trim_end().rsplit_once("\r\n--").unwrap();
    let boundary = boundary.strip_suffix("--").unwrap();
    let rest = rest.replace("multipart/mixed", "multipart/related");
    format!("{rest}\r\n--{boundary}\r\n{head}\r\n\r\n{body}\r\n--{boundary}--\r\n").into_bytes()
}

#[tokio::test]
async fn graph_source_lists_inline_attachments() {
    let fake = start().await;
    let picture = with_part(
        message(Some("<1@example.com>"), "s", "hello", &[]),
        "Content-Type: image/png; name=\"logo.png\"\r\nContent-ID: <logo@example.com>\r\nContent-Disposition: inline",
        "x",
    );
    let names: Vec<_> = (1..=12).map(|n| format!("{n}.bin")).collect();
    let files: Vec<_> = names.iter().map(|name| (name.as_str(), 100)).collect();
    add(&fake, &INBOX, &picture);
    add(
        &fake,
        &INBOX,
        &message(Some("<2@example.com>"), "s", "hello", &files),
    );
    add(&fake, &INBOX, &mail("3"));
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    for found in metas(&*source, &inbox).await {
        assert_eq!(found.attachments, Attachments::Unknown);
    }
    assert_eq!(count(&fake, "/attachments"), 0);
    let mut listed = Vec::new();
    for item in list(&*source, &inbox, WITH_FILES).await {
        let Attachments::Known(files) = meta(item).attachments else {
            panic!("the files are not known");
        };
        let name = |file: emaigrator_core::AttachmentMeta| file.name.unwrap();
        listed.push(files.into_iter().map(name).collect::<Vec<_>>());
    }
    assert_eq!(listed, [vec!["logo.png".to_owned()], names, vec![]]);
}

#[test]
fn the_text_of_a_403_names_both_permissions() {
    let rule = explain(&ErrorCode::new("graph:403:ErrorAccessDenied")).unwrap();
    let text = rule.suggestion;
    assert!(
        text.contains("Application Mail.Read for a source mailbox"),
        "{text}"
    );
    assert!(
        text.contains("Application Mail.ReadWrite for a destination mailbox"),
        "{text}"
    );
    assert!(!text.contains("Mail-Advanced"), "{text}");
}

#[tokio::test]
async fn a_throttle_in_a_long_listing_repeats_only_its_own_page() {
    let fake = start().await;
    let ids = fill(&fake, &INBOX, 1_000);
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    fake.before(LIST, 6, |fake| {
        // More often than a fault may come: a throttle passes for certain.
        fake.fault(LIST, 6, Fault::StatusWithRetryAfter(429, "0".into()));
    });
    let found = metas(&*source, &inbox).await;
    let found: Vec<_> = found.into_iter().map(|m| m.at.0).collect();
    assert_eq!(found, ids);
    // Each of the ten once, and the one that was throttled six times more.
    assert_eq!(count(&fake, "&$orderby="), 16);
}

/// The pages of Microsoft 365 are counted from the start, so mail that leaves the folder moves the
/// rest to a page that has been read. What is there from before to after is listed once.
#[tokio::test]
async fn a_change_at_any_moment_loses_no_message_and_doubles_none() {
    let run = |event: usize, moment: usize| async move {
        let fake = start().await;
        let mut ids = fill(&fake, &INBOX, 250);
        let other = fake.add_message(USER, &["Other"], &mail("old"), "2026-01-01T00:00:00Z", 9);
        let act = {
            let ids = ids.clone();
            move |fake: &FakeGraph| match event {
                0 => fake.remove(USER, &INBOX, &ids[0]),
                1 => ids[..3]
                    .iter()
                    .for_each(|id| fake.move_message(USER, id, &["Other"])),
                2 => fake.remove(USER, &INBOX, &ids[249]),
                // It stands before all the others.
                3 => fake.move_message(USER, &other, &INBOX),
                _ => drop(add(fake, &INBOX, &mail("new"))),
            }
        };
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        fake.before(LIST, moment, act);
        let requests = fake.requests().len();
        let listed = metas(&*source, &inbox).await;
        let listed: Vec<_> = listed.into_iter().map(|m| m.at.0).collect();
        let after_list = fake.requests().len();
        let refs = refs(&*source, &inbox).await;
        let after_refs = fake.requests().len();
        // These may go.
        match event {
            0 => drop(ids.drain(..1)),
            1 => drop(ids.drain(..3)),
            2 => ids.truncate(249),
            _ => {}
        }
        for (found, name) in [(listed, "list"), (refs, "refs")] {
            for id in &ids {
                let times = found.iter().filter(|at| *at == id).count();
                let place = ids.iter().position(|other| other == id);
                assert_eq!(times, 1, "{name}, event {event} at {moment}: {place:?}");
            }
            let once: BTreeSet<_> = found.iter().collect();
            assert_eq!(once.len(), found.len(), "{name}, event {event} at {moment}");
        }
        (after_list - requests, after_refs - after_list)
    };
    let (list, refs) = run(4, 1_000).await;
    assert!(list > 3, "{list}");
    let moments = list + refs + 2;
    let all = (0..5).flat_map(|event| (0..moments).map(move |moment| run(event, moment)));
    join_all(all).await;
}

/// The check at the end asks for 1,000 ids at a time. One that it does not see is mail that nobody
/// hears of.
#[tokio::test]
async fn a_deletion_between_two_pages_of_ids_hides_none() {
    let fake = start().await;
    let ids = fill(&fake, &INBOX, 1_001);
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    let first = ids[0].clone();
    fake.before(LIST, 1, move |fake| fake.remove(USER, &INBOX, &first));
    let found: BTreeSet<_> = refs(&*source, &inbox).await.into_iter().collect();
    assert!(ids[1..].iter().all(|id| found.contains(id)));
}

/// One fault at each request of a listing in turn: the result is the same as without.
#[tokio::test(start_paused = true)]
async fn a_fault_at_any_request_changes_nothing_in_the_listing() {
    tick(10);
    let run = |fault: Option<Fault>, moment: usize| async move {
        let fake = start().await;
        fill(&fake, &INBOX, 101);
        // Without an id it is read whole.
        add(&fake, &INBOX, &message(None, "s", "no id", &[("a.pdf", 5)]));
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        let before = fake.requests().len();
        if let Some(fault) = fault {
            fake.before("*", moment, move |fake| fake.fault("*", 1, fault));
        }
        let found = list(&*source, &inbox, WITH_FILES).await;
        let found: Vec<_> = found.into_iter().map(meta).collect();
        let shown = |m: MessageMeta| (m.identity, m.received_at, m.size, m.attachments);
        let found: Vec<_> = found.into_iter().map(shown).collect();
        (
            found,
            refs(&*source, &inbox).await.len(),
            fake.requests().len() - before,
        )
    };
    let (expected, refs, requests) = run(None, 0).await;
    assert_eq!((expected.len(), refs), (102, 102));
    let faults = [
        Fault::StatusWithRetryAfter(429, "0".into()),
        Fault::StatusWithRetryAfter(503, "0".into()),
        Fault::Status(500),
        Fault::Status(504),
        Fault::Status(401),
        Fault::DropConnection,
    ];
    // All pages, the message that is read whole, and some of the others.
    let moments = (0..requests)
        .filter(|n| *n < 4 || *n > 98)
        .collect::<Vec<_>>();
    for fault in faults {
        let runs = moments.iter().map(|&moment| {
            let fault = fault.clone();
            async move {
                (
                    run(Some(fault.clone()), moment).await,
                    format!("{fault:?} at {moment}"),
                )
            }
        });
        for ((found, many, _), what) in join_all(runs).await {
            assert!(found == expected && many == 102, "{what}: {found:?}");
        }
    }
}

/// `r` for a message that was read, `u` for one that cannot be.
async fn pattern(
    source: &dyn MailSource,
    folder: &Folder,
    query: ListQuery,
) -> BTreeMap<String, char> {
    let items = list(source, folder, query).await;
    let shown = items.into_iter().map(|item| match item.unwrap() {
        ListItem::Message(meta) => (meta.at.0, 'r'),
        ListItem::Unreadable { at, error } => {
            assert!(explain(&error.code).is_some(), "{error:?}");
            (at.0, 'u')
        }
    });
    let (many, shown) = shown.fold((0, BTreeMap::new()), |(n, mut all), (id, sign)| {
        all.insert(id, sign);
        (n + 1, all)
    });
    assert_eq!(many, shown.len(), "a message came twice");
    shown
}

fn signs(ids: &[String], shown: &BTreeMap<String, char>) -> String {
    assert_eq!(ids.len(), shown.len());
    ids.iter().map(|id| shown[id]).collect()
}

#[tokio::test(start_paused = true)]
async fn one_bad_message_does_not_hold_back_the_others() {
    tick(10);
    for status in [500, 400] {
        // In this place and in every other one, also the last.
        for bad in 0..3 {
            let fake = start().await;
            let ids = fill(&fake, &INBOX, 3);
            fake.fault(
                &format!("GET /messages/{}/attachments", ids[bad]),
                1_000,
                Fault::Status(status),
            );
            let source = open(fake.urls()).await;
            let inbox = folder(&*source, &INBOX).await;
            let shown = pattern(&*source, &inbox, WITH_FILES).await;
            let expected: String = (0..3).map(|n| if n == bad { 'u' } else { 'r' }).collect();
            assert_eq!(signs(&ids, &shown), expected, "{status}");
            // Nothing is asked of it when nobody wants its files.
            assert_eq!(metas(&*source, &inbox).await.len(), 3);
        }
    }
}

/// All of them fail, and the mailbox still answers: they are to blame, and the listing goes on.
#[tokio::test(start_paused = true)]
async fn many_bad_messages_do_not_end_the_listing() {
    tick(10);
    let fake = start().await;
    let ids = fill(&fake, &INBOX, 9);
    for id in &ids[1..8] {
        fake.fault(
            &format!("GET /messages/{id}/attachments"),
            1_000,
            Fault::Status(500),
        );
    }
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    let shown = pattern(&*source, &inbox, WITH_FILES).await;
    assert_eq!(signs(&ids, &shown), "ruuuuuuur");
}

/// A break that is longer than the waits of one message blames none of the good ones. The listing
/// ends with an error, or it gives them all.
#[tokio::test(start_paused = true)]
async fn a_break_of_minutes_makes_no_good_message_unreadable() {
    tick(50);
    // Everything is away, or only what belongs to one message.
    let run = |away: &'static str, minutes: u64, good_before: usize| async move {
        let fake = start().await;
        // Five that fail and ten others: with fewer nobody can tell a break from bad messages.
        let ids = fill(&fake, &INBOX, 15);
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        let mut items = source.list_messages(&inbox, WITH_FILES);
        for _ in 0..good_before {
            meta(items.next().await.unwrap());
        }
        fake.fault(away, 1_000_000, Fault::Status(500));
        let healed = fake.clone();
        tokio::spawn(async move {
            sleep(Duration::from_mins(minutes)).await;
            healed.heal();
        });
        let rest: Vec<_> = items.collect().await;
        let what = format!("{away}: {minutes} minutes after {good_before}");
        let mut read = good_before;
        for item in rest {
            match item {
                Ok(ListItem::Message(_)) => read += 1,
                Ok(ListItem::Unreadable { .. }) => panic!("{what}: a good message is blamed"),
                Err(error) => {
                    let class = error.class;
                    let ends = matches!(
                        class,
                        ErrorClass::Transient { .. } | ErrorClass::Unavailable
                    );
                    assert!(ends, "{what}: {error:?}");
                    read = ids.len();
                }
            }
        }
        assert_eq!(read, ids.len(), "{what}");
    };
    let mut cases = Vec::new();
    for away in ["*", FILES] {
        for minutes in [1, 2, 3, 5, 8, 13, 20, 40] {
            cases.extend([0, 1, 3].map(|good| run(away, minutes, good)));
        }
    }
    join_all(cases).await;
}

/// A right that is missing is the fault of no message. One that was left out for it would be lost.
#[tokio::test]
async fn a_refusal_at_one_message_ends_the_listing() {
    let fake = start().await;
    fill(&fake, &INBOX, 3);
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    fake.before(FILES, 1, |fake| fake.fault(FILES, 1, Fault::Status(403)));
    let mut items = list(&*source, &inbox, WITH_FILES).await;
    let error = items.pop().unwrap().unwrap_err();
    check(&error, "graph:403:ErrorAccessDenied", ErrorClass::Fatal);
    assert_eq!(items.len(), 1);
}

/// The list and the folder answer, but nothing about any message. The listing ends after five of
/// them, and does not wait minutes for each one of a large folder.
#[tokio::test(start_paused = true)]
async fn a_listing_ends_when_no_message_is_given_any_more() {
    tick(50);
    for good_before in [0, 2] {
        let fake = start().await;
        fill(&fake, &INBOX, 50);
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        let mut items = source.list_messages(&inbox, WITH_FILES);
        for _ in 0..good_before {
            meta(items.next().await.unwrap());
        }
        fake.fault(FILES, 1_000_000, Fault::Status(500));
        let start = Instant::now();
        let mut rest: Vec<_> = items.collect().await;
        let error = rest.pop().unwrap().unwrap_err();
        let code = "graph:500:InternalServerError";
        check(&error, code, ErrorClass::Unavailable);
        assert!(rest.is_empty(), "{good_before}: {}", rest.len());
        // 155 seconds for each.
        let minutes = start.elapsed().as_secs() / 60;
        assert!((12..15).contains(&minutes), "{good_before}: {minutes}");
    }
}

/// Folders of four messages: the fifth failure never comes, and the end of a folder is no reason to
/// blame them while another folder shows that no message is given.
#[tokio::test(start_paused = true)]
async fn small_folders_blame_no_message_during_a_break() {
    tick(50);
    let fake = start().await;
    fill(&fake, &INBOX, 1);
    fill(&fake, &["Small"], 4);
    let source = open(fake.urls()).await;
    let (inbox, small) = (
        folder(&*source, &INBOX).await,
        folder(&*source, &["Small"]).await,
    );
    let read = list(&*source, &inbox, WITH_FILES).await;
    assert_eq!(read.into_iter().map(meta).count(), 1);
    fake.fault(FILES, 1_000_000, Fault::Status(500));
    let mut items = list(&*source, &small, WITH_FILES).await;
    let error = items.pop().unwrap().unwrap_err();
    let code = "graph:500:InternalServerError";
    check(&error, code, ErrorClass::Unavailable);
    assert_eq!(items.len(), 0);
}

/// Only a message without an id needs a request here. The others come with the page, so they say
/// nothing about the server that gives no message now.
#[tokio::test(start_paused = true)]
async fn a_message_that_the_page_gives_is_no_answer() {
    tick(50);
    let fake = start().await;
    let no_id = |n: usize| message(None, &format!("s{n}"), "text", &[]);
    for n in 0..2 {
        add(&fake, &INBOX, &no_id(n));
        add(&fake, &INBOX, &mail(&format!("m{n}")));
    }
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    fake.before(VALUE, 1, |fake| {
        fake.fault(VALUE, 1_000_000, Fault::Status(500));
    });
    let mut items = list(&*source, &inbox, ListQuery::default()).await;
    let error = items.pop().unwrap().unwrap_err();
    let code = "graph:500:InternalServerError";
    check(&error, code, ErrorClass::Unavailable);
    assert_eq!(items.into_iter().map(meta).count(), 3);
}

/// The check after the run lists a folder once more. The message that it read well the first time can
/// be one of those that fail now, and then another one is asked.
#[tokio::test(start_paused = true)]
async fn a_message_that_fails_is_not_asked_whether_anybody_is_there() {
    tick(50);
    let fake = start().await;
    let ids = fill(&fake, &INBOX, 6);
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    let mut items = source.list_messages(&inbox, WITH_FILES);
    for _ in 0..5 {
        meta(items.next().await.unwrap());
    }
    drop(items);
    for id in &ids[..5] {
        let files = format!("GET /messages/{id}/attachments");
        fake.fault(&files, 1_000, Fault::Status(500));
    }
    let shown = pattern(&*source, &inbox, WITH_FILES).await;
    assert_eq!(signs(&ids, &shown), "uuuuur");
}

/// `n` messages that need `/$value`, because they have no Message-ID. Older than those of `fill`.
fn fill_without_id(fake: &FakeGraph, folder: &[&str], n: usize) -> Vec<String> {
    let one = |n: usize| {
        let at = format!("2026-05-01T08:{:02}:{:02}Z", n / 60, n % 60);
        let raw = message(None, &format!("s{n}"), "text", &[]);
        fake.add_message(USER, folder, &raw, &at, 9)
    };
    (0..n).map(one).collect()
}

/// The two requests that a listing makes for one message, the messages that need them, and the
/// question of the listing.
const REQUESTS: [(&str, ListQuery); 2] = [
    ("attachments", WITH_FILES),
    (
        "$value",
        ListQuery {
            window: Window {
                since: None,
                before: None,
            },
            attachments: false,
        },
    ),
];

/// Bad messages at the beginning of the first folder of a session: nothing was read well before.
/// The other ones are read, however the bad ones lie.
#[tokio::test(start_paused = true)]
async fn bad_messages_at_the_beginning_stop_nothing() {
    tick(50);
    // Bad ones first, then good ones, then bad ones, and how many are in another folder.
    let run = |bad: usize, good: usize, last: usize, other: usize, what: usize, status: u16| async move {
        let (request, query) = REQUESTS[what];
        let fake = start().await;
        let mut ids = fill_without_id(&fake, &INBOX, bad);
        ids.extend(fill(&fake, &INBOX, good + last));
        fill(&fake, &["Other"], other);
        for id in ids[..bad].iter().chain(&ids[bad + good..]) {
            let request = format!("GET /messages/{id}/{request}");
            fake.fault(&request, 1_000_000, Fault::Status(status));
        }
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        let shown = pattern(&*source, &inbox, query).await;
        let expected = ["u".repeat(bad), "r".repeat(good), "u".repeat(last)].concat();
        let case = format!("{bad} {good} {last} {other} {request} {status}");
        assert_eq!(signs(&ids, &shown), expected, "{case}");
    };
    let mut cases = Vec::new();
    for (bad, good, last, other) in [
        (6, 100, 0, 0),
        (20, 80, 0, 0),
        (5, 40, 1, 0),
        // The whole folder is bad, and another one is not.
        (6, 0, 0, 1),
        (20, 0, 0, 1),
        // There is no other message to ask, or not enough, and the folder answers.
        (3, 0, 0, 0),
        (10, 0, 0, 0),
    ] {
        // Those of `fill` need no `/$value`, so the last one cannot be bad then.
        for what in 0..if last > 0 { 1 } else { 2 } {
            cases.extend([500, 400].map(|status| run(bad, good, last, other, what, status)));
        }
    }
    join_all(cases).await;
}

/// Good ones stand behind more bad ones than are asked: in the same folder, and in each other one.
#[tokio::test(start_paused = true)]
async fn good_messages_behind_bad_ones_are_found() {
    tick(50);
    // Bad ones and good ones of the inbox, and other folders with 50 good messages between two bad ones.
    let run = |bad: usize, good: usize, others: usize| async move {
        let fake = start().await;
        let mut ids = fill_without_id(&fake, &INBOX, bad);
        let mut all_bad = ids.clone();
        ids.extend(fill(&fake, &INBOX, good));
        for n in 0..others {
            let name = format!("Folder {n}");
            let last = mail("last");
            all_bad.extend(fill_without_id(&fake, &[&name], 1));
            fill(&fake, &[&name], 50);
            all_bad.push(fake.add_message(USER, &[&name], &last, "2026-06-01T09:00:00Z", 9));
        }
        for id in all_bad {
            let files = format!("GET /messages/{id}/attachments");
            fake.fault(&files, 1_000_000, Fault::Status(500));
        }
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        let shown = pattern(&*source, &inbox, WITH_FILES).await;
        let expected = ["u".repeat(bad), "r".repeat(good)].concat();
        assert_eq!(signs(&ids, &shown), expected, "{bad} {good} {others}");
    };
    join_all([(100, 300, 0), (150, 100, 3), (1, 0, 20), (5, 0, 10)].map(|(a, b, c)| run(a, b, c)))
        .await;
}

/// As after a day on which something was broken: the newest messages of every folder are bad, or the oldest ones.
#[tokio::test(start_paused = true)]
async fn good_messages_behind_the_bad_end_of_every_folder_are_found() {
    tick(50);
    // Bad ones of the inbox, other folders, and in each of them so many old and so many new messages.
    let run = |(here, others, old, new, is_newest): (usize, usize, usize, usize, bool)| async move {
        let fake = start().await;
        let ids = fill(&fake, &INBOX, here);
        let mut bad = ids.clone();
        for n in 0..others {
            // Of 8 and of 9 o'clock.
            let name = format!("Folder {n}");
            let old = fill_without_id(&fake, &[&name], old);
            let new = fill(&fake, &[&name], new);
            bad.extend(if is_newest { new } else { old });
        }
        for id in bad {
            let files = format!("GET /messages/{id}/attachments");
            fake.fault(&files, 1_000_000, Fault::Status(500));
        }
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        let shown = pattern(&*source, &inbox, WITH_FILES).await;
        let what = format!("{here} {others} {old} {new} {is_newest}");
        assert_eq!(signs(&ids, &shown), "u".repeat(here), "{what}");
    };
    let mut cases = Vec::new();
    for others in [1, 2, 12] {
        cases.extend([(1, others, 30, 30, true), (1, others, 30, 30, false)]);
    }
    // The only good ones are the oldest or the newest quarter of the only other folder.
    cases.extend([(12, 1, 15, 45, true), (12, 1, 45, 15, false)]);
    join_all(cases.into_iter().map(run)).await;
}

/// Only the files are away, and all the other messages of the mailbox are outside the dates.
#[tokio::test(start_paused = true)]
async fn a_message_outside_the_dates_can_be_asked_too() {
    tick(50);
    for is_newer in [true, false] {
        let fake = start().await;
        // Those without an id are of 8 o'clock, and the others of 9 o'clock.
        let (old, new) = if is_newer { (6, 30) } else { (30, 6) };
        fill_without_id(&fake, &INBOX, old);
        fill(&fake, &INBOX, new);
        let between = datetime!(2026-05-01 8:30 UTC);
        let (since, before) = if is_newer {
            (None, Some(between))
        } else {
            (Some(between), None)
        };
        let query = ListQuery {
            window: Window { since, before },
            attachments: true,
        };
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        fake.fault(FILES, 1_000_000, Fault::Status(500));
        let mut items = list(&*source, &inbox, query).await;
        let error = items.pop().unwrap().unwrap_err();
        let code = "graph:500:InternalServerError";
        check(&error, code, ErrorClass::Unavailable);
        assert!(items.is_empty(), "{is_newer}: {items:?}");
    }
}

/// The next messages wait for seconds only after five proven bad ones. A short break ends no
/// listing for that, and a long one blames nobody.
#[tokio::test(start_paused = true)]
async fn a_break_of_a_minute_after_five_bad_messages_ends_nothing() {
    tick(50);
    let run = |seconds: u64, expected: &'static str| async move {
        let fake = start().await;
        let ids = fill(&fake, &INBOX, 40);
        for id in &ids[..5] {
            let files = format!("GET /messages/{id}/attachments");
            fake.fault(&files, 1_000_000, Fault::Status(500));
        }
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        let mut items = source.list_messages(&inbox, WITH_FILES);
        for _ in 0..10 {
            items.next().await.unwrap().unwrap();
        }
        fake.fault("*", 1_000_000, Fault::Status(500));
        let healed = fake.clone();
        tokio::spawn(async move {
            sleep(Duration::from_secs(seconds)).await;
            healed.heal();
        });
        let start = Instant::now();
        let rest: Vec<_> = items.collect().await;
        assert!(start.elapsed() < Duration::from_mins(6), "{seconds}");
        let sign = |item: &Result<_, MailError>| match item {
            Ok(ListItem::Message(_)) => 'r',
            Ok(ListItem::Unreadable { .. }) => 'u',
            Err(error) => {
                check(
                    error,
                    "graph:500:InternalServerError",
                    ErrorClass::Unavailable,
                );
                'e'
            }
        };
        let rest: String = rest.iter().map(sign).collect();
        assert_eq!(rest, expected, "{seconds}");
    };
    let all = &*"r".repeat(30).leak();
    let cases = [(10, all), (30, all), (60, all), (120, all), (3_600, "e")];
    join_all(cases.map(|(seconds, expected)| run(seconds, expected))).await;
}

/// The list and the folder answer, and one kind of request fails for every message: that is an
/// outage. A message that needs only another request is no proof of the opposite.
#[tokio::test(start_paused = true)]
async fn only_the_request_that_failed_shows_that_somebody_is_there() {
    tick(50);
    for (query, second_look) in [
        (WITH_FILES, false),
        (ListQuery::default(), false),
        (ListQuery::default(), true),
    ] {
        let fake = start().await;
        let ids = fill(&fake, &INBOX, 101);
        fill_without_id(&fake, &["Small"], 3);
        let source = open(fake.urls()).await;
        let (inbox, small) = (
            folder(&*source, &INBOX).await,
            folder(&*source, &["Small"]).await,
        );
        if second_look {
            // One message is then read by its id alone.
            let first = ids[0].clone();
            fake.before(LIST, 1, move |fake| fake.remove(USER, &INBOX, &first));
        }
        assert!(list(&*source, &inbox, query).await.len() > 99);
        fake.fault(VALUE, 1_000_000, Fault::Status(500));
        let requests = fake.requests().len();
        let mut items = list(&*source, &small, query).await;
        let error = items.pop().unwrap().unwrap_err();
        let code = "graph:500:InternalServerError";
        check(&error, code, ErrorClass::Unavailable);
        assert!(items.is_empty(), "{items:?}");
        // Four for each of the three, ten other messages, and the lists of some folders.
        let requests = fake.requests().len() - requests;
        assert!(requests < 40, "{requests}");
    }
}

/// The third request for one message, that only the second look finds: its fields. Whoever is asked
/// for another one must be asked by it, and by the next request that fails.
#[tokio::test(start_paused = true)]
async fn each_request_that_failed_is_asked_for_another_message() {
    tick(50);
    for (has_id, fields_fail, away) in [
        // Nobody gives the fields.
        (true, 1_000_000, "GET /messages/*"),
        // It has its fields at the last look, and then nobody gives the bytes.
        (false, 4, VALUE),
    ] {
        let fake = start().await;
        let ids = fill(&fake, &INBOX, 100);
        let id = has_id.then_some("<late@example.com>");
        let late = message(id, "s", "text", &[]);
        let late = fake.add_message(USER, &INBOX, &late, "2026-06-01T09:00:00Z", 9);
        let first = ids[0].clone();
        fake.before(LIST, 1, move |fake| fake.remove(USER, &INBOX, &first));
        let one = format!("GET /messages/{late}");
        fake.fault(&one, fields_fail, Fault::Status(500));
        fake.fault(away, 1_000_000, Fault::Status(500));
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        let mut items = list(&*source, &inbox, ListQuery::default()).await;
        let error = items.pop().unwrap().unwrap_err();
        let code = "graph:500:InternalServerError";
        check(&error, code, ErrorClass::Unavailable);
        assert_eq!(items.into_iter().map(meta).count(), 100, "{away}");
        assert!(count(&fake, &late) > 3, "{away}");
    }
}

/// A gate in front of Microsoft 365 that refuses everything for a while. No message is to blame, and
/// the class is not the one with which the runner would leave the whole folder out.
#[tokio::test(start_paused = true)]
async fn a_refusal_of_every_message_blames_none() {
    tick(50);
    for (status, code) in [
        (400, "graph:400:ErrorInvalidRequest"),
        (410, "graph:410:UnknownError"),
    ] {
        for good_before in [0, 3] {
            let fake = start().await;
            fill(&fake, &INBOX, 20);
            let source = open(fake.urls()).await;
            let inbox = folder(&*source, &INBOX).await;
            let mut items = source.list_messages(&inbox, WITH_FILES);
            for _ in 0..good_before {
                meta(items.next().await.unwrap());
            }
            fake.fault(FILES, 1_000_000, Fault::Status(status));
            let mut rest: Vec<_> = items.collect().await;
            let error = rest.pop().unwrap().unwrap_err();
            check(&error, code, ErrorClass::Unavailable);
            assert!(rest.is_empty(), "{status} after {good_before}: {rest:?}");
        }
    }
}

/// The same in a mailbox that is too small for the question to other messages. The folder itself is refused too.
#[tokio::test(start_paused = true)]
async fn a_refusal_of_everything_blames_no_message_of_a_small_mailbox() {
    tick(10);
    for (status, code) in [
        (400, "graph:400:ErrorInvalidRequest"),
        (410, "graph:410:UnknownError"),
    ] {
        let fake = start().await;
        fill(&fake, &INBOX, 7);
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        fake.before(FILES, 0, move |fake| {
            fake.fault("*", 1_000_000, Fault::Status(status));
        });
        let found = list(&*source, &inbox, WITH_FILES).await;
        let Some((Err(error), good)) = found.split_last() else {
            panic!("{found:?}");
        };
        check(error, code, ErrorClass::Unavailable);
        let is_read = |item: &Result<_, _>| matches!(item, Ok(ListItem::Message(_)));
        assert!(good.iter().all(is_read), "{found:?}");
    }
}

/// Half a minute is enough: a refusal that passes names no message of a mailbox in which nobody else can be asked.
#[tokio::test(start_paused = true)]
async fn a_short_refusal_blames_no_message_of_a_small_mailbox() {
    tick(10);
    for n in [12, 1] {
        let fake = start().await;
        fill(&fake, &INBOX, n);
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        fake.fault(FILES, 1_000_000, Fault::Status(400));
        let healed = fake.clone();
        tokio::spawn(async move {
            sleep(Duration::from_secs(25)).await;
            healed.heal();
        });
        let shown = pattern(&*source, &inbox, WITH_FILES).await;
        assert!(shown.values().all(|sign| *sign == 'r'), "{shown:?}");
        assert_eq!(shown.len(), n);
    }
}

/// A server that fails now and then must not make a good message unreadable.
#[tokio::test(start_paused = true)]
async fn a_held_message_is_read_again_with_patience() {
    tick(50);
    let fake = start().await;
    let ids = fill(&fake, &INBOX, 3);
    // Four times at first, and twice more after another message was read well.
    let files = format!("GET /messages/{}/attachments", ids[1]);
    fake.fault(&files, 4 + 2, Fault::Status(500));
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    let shown = pattern(&*source, &inbox, WITH_FILES).await;
    assert_eq!(signs(&ids, &shown), "rrr");
}

/// 155 seconds for each of 50 would be more than two hours.
#[tokio::test(start_paused = true)]
async fn after_five_bad_messages_the_next_ones_cost_less() {
    tick(50);
    let fake = start().await;
    let ids = fill(&fake, &INBOX, 200);
    for id in &ids[..50] {
        let files = format!("GET /messages/{id}/attachments");
        fake.fault(&files, 1_000_000, Fault::Status(500));
    }
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    let start = Instant::now();
    let shown = pattern(&*source, &inbox, WITH_FILES).await;
    let expected = ["u".repeat(50), "r".repeat(150)].concat();
    assert_eq!(signs(&ids, &shown), expected);
    let minutes = start.elapsed().as_secs() / 60;
    assert!((12..40).contains(&minutes), "{minutes}");
}

/// It is deleted after the page and before its files are read.
#[tokio::test]
async fn a_message_that_is_deleted_before_its_files_are_read_is_no_bad_one() {
    let fake = start().await;
    let ids = fill(&fake, &INBOX, 3);
    let gone = ids[1].clone();
    let files = format!("GET /messages/{gone}/attachments");
    fake.before(&files, 0, move |fake| fake.remove(USER, &INBOX, &gone));
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    let shown = pattern(&*source, &inbox, WITH_FILES).await;
    let expected = [&ids[0], &ids[2]].map(|id| (id.clone(), 'r'));
    assert_eq!(shown, BTreeMap::from(expected));
}

/// The folder goes on showing it, and each request for it says that it is not there. Without a word the old mailbox
/// would be deleted with it.
#[tokio::test(start_paused = true)]
async fn a_message_that_the_folder_shows_and_nobody_finds_is_named() {
    tick(10);
    for bad in 0..3 {
        // By its files, and by its bytes: one without an id is read whole.
        for query in [WITH_FILES, ListQuery::default()] {
            let fake = start().await;
            let raw = |n: usize| {
                let id = format!("<m{n}@example.com>");
                let id = (n != bad).then_some(&*id);
                message(id, "s", "text", &[])
            };
            let ids = [0, 1, 2].map(|n| add(&fake, &INBOX, &raw(n)));
            let each = format!("GET /messages/{}/*", ids[bad]);
            fake.fault(&each, 1_000, Fault::Status(404));
            let source = open(fake.urls()).await;
            let inbox = folder(&*source, &INBOX).await;
            let items = list(&*source, &inbox, query).await;
            let named: Vec<_> = items
                .into_iter()
                .filter_map(|item| match item.unwrap() {
                    ListItem::Message(_) => None,
                    ListItem::Unreadable { at, error } => Some((at.0, error)),
                })
                .collect();
            let [(id, error)] = &named[..] else {
                panic!("{bad}: {named:?}");
            };
            assert_eq!(*id, ids[bad]);
            check(error, "graph:404:ErrorItemNotFound", ErrorClass::Gone);
            // Once more after the ids, and no more.
            assert_eq!(count(&fake, &format!("/{}/", ids[bad])), 2);
        }
    }
}

/// The second answer counts, whatever it is.
#[tokio::test(start_paused = true)]
async fn one_wrong_404_hides_no_message() {
    tick(10);
    for (then, expected) in [(None, "rrr"), (Some(500), "rur"), (Some(400), "rur")] {
        let fake = start().await;
        let ids = fill(&fake, &INBOX, 3);
        let files = format!("GET /messages/{}/attachments", ids[1]);
        fake.fault(&files, 1, Fault::Status(404));
        if let Some(status) = then {
            fake.fault(&files, 1_000, Fault::Status(status));
        }
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        let shown = pattern(&*source, &inbox, WITH_FILES).await;
        assert_eq!(signs(&ids, &shown), expected, "{then:?}");
    }
    // Held back at first, because the server failed, and not found at the last look.
    let fake = start().await;
    let ids = fill(&fake, &INBOX, 3);
    let files = format!("GET /messages/{}/attachments", ids[1]);
    fake.fault(&files, 4, Fault::Status(500));
    fake.fault(&files, 1_000, Fault::Status(404));
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    let shown = pattern(&*source, &inbox, WITH_FILES).await;
    assert_eq!(signs(&ids, &shown), "rur");
}

/// Every message answers so for a while, or for good.
#[tokio::test(start_paused = true)]
async fn a_wave_of_404_hides_no_message() {
    tick(10);
    for (times, expected) in [(120, "r"), (1_000, "u")] {
        let fake = start().await;
        let ids = fill(&fake, &INBOX, 120);
        fake.fault(FILES, times, Fault::Status(404));
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        let shown = pattern(&*source, &inbox, WITH_FILES).await;
        assert_eq!(signs(&ids, &shown), expected.repeat(120));
    }
}

/// The ids are read once more to tell a deleted message from one that is there. A list that fails, and one that a
/// deletion shortens between two pages, must not say "deleted".
#[tokio::test(start_paused = true)]
async fn the_look_for_a_message_that_is_not_found_misses_none() {
    tick(10);
    let run = |moment: usize, is_away: bool| async move {
        let fake = start().await;
        let ids = fill(&fake, &INBOX, 1_000);
        let bad = message(None, "s", "no id", &[]);
        let bad = fake.add_message(USER, &INBOX, &bad, "2026-05-02T09:00:00Z", 9);
        fake.fault(&format!("GET /messages/{bad}/*"), 1_000, Fault::Status(404));
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        fake.before(LIST, moment, move |fake| {
            if is_away {
                fake.fault(LIST, 1_000, Fault::Status(500));
            } else {
                fake.remove(USER, &INBOX, &ids[0]);
            }
        });
        let before = count(&fake, "$top=1");
        let items = list(&*source, &inbox, ListQuery::default()).await;
        let is_named = |item: &Result<ListItem, _>| match item {
            Ok(ListItem::Unreadable { at, .. }) => at.0 == bad,
            Ok(ListItem::Message(_)) => false,
            Err(_) => true,
        };
        let named = items.iter().filter(|item| is_named(item)).count();
        assert_eq!(named, 1, "away {is_away}, at {moment}");
        count(&fake, "$top=1") - before
    };
    let lists = run(1_000, false).await;
    assert!(lists > 14, "{lists}");
    let cases = (0..=lists).flat_map(|moment| [false, true].map(|away| run(moment, away)));
    let cases = stream::iter(cases.collect::<Vec<_>>());
    cases.buffer_unordered(8).collect::<Vec<_>>().await;
}

/// A server that says how long it needs is not asked before.
#[tokio::test(start_paused = true)]
async fn the_wait_that_a_fault_names_is_kept() {
    tick(10);
    let fake = start().await;
    fill(&fake, &INBOX, 1);
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    fake.fault(LIST, 1, Fault::StatusWithRetryAfter(500, "60".into()));
    let start = Instant::now();
    assert_eq!(metas(&*source, &inbox).await.len(), 1);
    let seconds = start.elapsed().as_secs();
    assert!((60..65).contains(&seconds), "{seconds}");
}

/// Two clean-ups by the person during one listing: the second look misses a message as the first did.
#[tokio::test]
async fn two_changes_during_a_listing_hide_no_message() {
    let fake = start().await;
    let ids = fill(&fake, &INBOX, 1_201);
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    // Before the twelfth page, and between the two pages of ids.
    let (many, one) = (ids[..100].to_vec(), ids[100].clone());
    fake.before(LIST, 11, move |fake| {
        for id in &many {
            fake.remove(USER, &INBOX, id);
        }
    });
    fake.before(LIST, 13, move |fake| fake.remove(USER, &INBOX, &one));
    let found = metas(&*source, &inbox).await.into_iter();
    let found: BTreeSet<_> = found.map(|meta| meta.at.0).collect();
    let missing = (101..1_201).filter(|n| !found.contains(&ids[*n]));
    assert_eq!(missing.collect::<Vec<_>>(), [0; 0]);
}

/// The same for the ids that the check at the end asks for.
#[tokio::test]
async fn three_changes_between_the_pages_of_ids_hide_none() {
    let fake = start().await;
    let early = add(&fake, &["Other"], &mail("early"));
    let ids = fill(&fake, &INBOX, 1_001);
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    // The last one stands at the end of the first page whenever the second page is asked for.
    let [first, second] = [0, 1].map(|n| ids[n].clone());
    fake.before(LIST, 1, move |fake| fake.remove(USER, &INBOX, &first));
    fake.before(LIST, 2, move |fake| fake.move_message(USER, &early, &INBOX));
    fake.before(LIST, 3, move |fake| fake.remove(USER, &INBOX, &second));
    assert!(refs(&*source, &inbox).await.contains(&ids[1_000]));
}

/// Mail that arrives without an end is left for the next run, and no listing goes on for ever.
#[tokio::test]
async fn a_folder_that_never_rests_is_looked_at_six_times() {
    for refs_only in [false, true] {
        let looks = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&looks);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let link = format!("http://{}/v1.0/second", listener.local_addr().unwrap());
        let urls = scripted_at(listener, move |line| {
            let one =
                |id: &str| json!({ "id": id, "internetMessageId": format!("<{id}@x.example>") });
            if line.contains("/messages/") {
                let id = line.split(['/', '?']).find(|part| part.starts_with("new"));
                return (200, one(id.unwrap()).to_string());
            }
            if line.contains("/second") {
                return (200, json!({ "value": [one("old")] }).to_string());
            }
            // A new message at each look.
            let look = counted.fetch_add(1, Ordering::Relaxed);
            let page = json!({ "value": [one(&format!("new{look}"))], "@odata.nextLink": link });
            (200, page.to_string())
        });
        let (source, folder) = (open(urls).await, stored("F"));
        let found = if refs_only {
            refs(&*source, &folder).await.len()
        } else {
            metas(&*source, &folder).await.len()
        };
        assert_eq!(
            (found, looks.load(Ordering::Relaxed)),
            (7, 6),
            "{refs_only}"
        );
    }
}

/// The second look brings no message that is outside the dates, and asks nothing about one.
#[tokio::test]
async fn the_second_look_keeps_to_the_dates() {
    let fake = start().await;
    let old = fake.add_message(USER, &INBOX, &mail("old"), "2020-01-01T00:00:00Z", 9);
    fill(&fake, &INBOX, 3);
    let source = open(fake.urls()).await;
    let inbox = folder(&*source, &INBOX).await;
    let query = ListQuery {
        window: Window {
            since: Some(datetime!(2026-01-01 0:00 UTC)),
            before: None,
        },
        attachments: false,
    };
    assert_eq!(list(&*source, &inbox, query).await.len(), 3);
    assert_eq!(count(&fake, &old), 0);
}

/// The documentation shows `$expand` for one message only. Without it the sizes are missing, and
/// with a refusal every folder would be.
#[tokio::test]
async fn a_refused_question_for_the_size_costs_only_the_size() {
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&asked);
    let urls = scripted(move |line| {
        if line.contains("$expand") {
            counted.fetch_add(1, Ordering::Relaxed);
            let refusal = r#"{"error":{"code":"ErrorInvalidRequest","message":"x"}}"#;
            return (400, refusal);
        }
        let page = r#"{"value":[{"id":"A","internetMessageId":"<a@x.example>"}]}"#;
        (200, page)
    })
    .await;
    let source = open(urls).await;
    for _ in 0..3 {
        let found = metas(&*source, &stored("F")).await;
        assert_eq!((found.len(), found[0].size), (1, None));
    }
    // Kept for the session.
    assert_eq!(asked.load(Ordering::Relaxed), 1);
}

/// One message with something that nobody expects, in the middle of a page.
#[tokio::test(start_paused = true)]
async fn one_odd_message_does_not_hide_its_page() {
    tick(50);
    let good = r#"{"id":"B","internetMessageId":"<b@x.example>"}"#;
    // `true`: the page alone is enough. `alone`: what the message says when it is asked for alone.
    let run = |odd: &'static str, alone: Option<&'static str>, sign: char| async move {
        let asked = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&asked);
        let urls = scripted(move |line| {
            if line.contains("/messages/B?") {
                counted.fetch_add(1, Ordering::Relaxed);
                return (200, alone.unwrap_or(odd).to_owned());
            }
            let [a, c] = ["A", "C"].map(|id| {
                json!({ "id": id, "internetMessageId": format!("<{id}@x.example>") }).to_string()
            });
            if line.contains("/messages/A?") || line.contains("/messages/C?") {
                return (200, a);
            }
            (200, format!(r#"{{"value":[{a},{odd},{c}]}}"#))
        });
        let source = open(urls.await).await;
        let shown = pattern(&*source, &stored("F"), ListQuery::default()).await;
        let expected = [("A", 'r'), ("B", sign), ("C", 'r')];
        let expected = BTreeMap::from(expected.map(|(id, sign)| (id.to_owned(), sign)));
        assert_eq!(shown, expected, "{odd}");
        asked.load(Ordering::Relaxed)
    };
    let cut = r#"{"id":"B","internetMessageId":"<b@x.example>","subject":"cut \ud83d"}"#;
    // Read once more by its id: well this time, or it is named.
    assert_eq!(run(cut, Some(good), 'r').await, 1);
    for odd in [
        cut,
        r#"{"id":"B","internetMessageId":"<b@x.example>","categories":["\ud83d"]}"#,
        r#"{"id":"B","internetMessageId":"<b@x.example>","categories":[null]}"#,
        r#"{"id":"B","internetMessageId":"<b@x.example>","isRead":"yes"}"#,
    ] {
        assert!(run(odd, None, 'u').await > 0);
    }
    // A size that is missing in another way is no fault.
    let no_size = r#"{"id":"B","internetMessageId":"<b@x.example>","singleValueExtendedProperties":[{"id":"Integer 0xe08","value":null}]}"#;
    assert_eq!(run(no_size, None, 'r').await, 0);
}

/// A subject can hold a byte that is no UTF-8. All the messages of the page are read, also this one.
#[tokio::test]
async fn one_broken_byte_does_not_cost_the_page() {
    let urls = scripted(|_| {
        let one = |id: &str, subject: &[u8]| {
            let head =
                format!(r#"{{"id":"{id}","internetMessageId":"<{id}@x.example>","subject":""#);
            [head.as_bytes(), subject, b"\"}"].concat()
        };
        let all = [one("A", b"a"), one("B", b"caf\xe9"), one("C", b"c")];
        (200, [b"{\"value\":[", &*all.join(&b','), b"]}"].concat())
    });
    let source = open(urls.await).await;
    let found = metas(&*source, &stored("F")).await;
    let subjects = found.iter().map(|meta| meta.subject.as_deref().unwrap());
    assert_eq!(subjects.collect::<Vec<_>>(), ["a", "caf\u{fffd}", "c"]);
}

/// Bytes that are no mail would arrive in the new mailbox as the message.
#[tokio::test]
async fn an_answer_that_is_no_mail_is_never_a_message() {
    let error = r#"{"error":{"code":"InternalServerError","message":"x"}}"#;
    let texts = [
        (
            "upstream connect error or disconnect/reset before headers",
            false,
        ),
        ("Access denied by your company. Category: malware", false),
        ("\u{feff}  {\"a\":1}", false),
        ("\u{a0}<html>", false),
        ("\0<html>", false),
        ("[{\"error\":1}]", false),
        ("\"error\":1", false),
        ("null", false),
        ("<soap:Envelope>x</soap:Envelope>", false),
        (": x", false),
        ("--boundary\r\nContent-Type: text/plain\r\n\r\nx", false),
        ("<x@y>\r\nFrom: a@b.example\r\n\r\nx", false),
        // Without any header.
        ("\r\n\r\n<html>only a text</html>", false),
        ("\r\n{ a note", false),
        ("Fromage is served", false),
        ("Access denied : x", false),
        // A header has its colon in its first line.
        ("Denied\r\n: x", false),
        ("\r\nFrom: a@b.example\r\n\r\nx", true),
        // Old mail has blanks there (RFC 5322, 4.5).
        ("Subject : x\r\n\r\nx", true),
        ("Subject \t: x\r\n\r\nx", true),
        ("\u{feff}From: a@b.example\r\n\r\nx", true),
        ("From MAILER Mon Jan 1\r\nFrom: a@b.example\r\n\r\nx", true),
        // It has the form of a header.
        ("error: too many requests", true),
    ];
    let texts = texts.map(|(text, is_mail)| (200, text.to_owned(), is_mail));
    let (lost, no_mail) = ("graph:connection-lost", "graph:not-a-message");
    for (status, body, is_mail) in [
        (200, MIME.to_owned(), true),
        // A part of the message.
        (206, MIME.to_owned(), false),
        (203, MIME.to_owned(), false),
        (200, error.to_owned(), false),
        (200, format!("\r\n {error}"), false),
        (
            200,
            "<!DOCTYPE html><html>Access denied</html>".to_owned(),
            false,
        ),
        (200, "\u{feff}<html>".to_owned(), false),
        (200, " \r\n".to_owned(), false),
    ]
    .into_iter()
    .chain(texts)
    {
        let shown = format!("{status} {body}");
        let bytes = body.clone();
        let urls = scripted(move |line| {
            if line.contains("/$value") {
                return (status, body.clone());
            }
            (200, "{}".to_owned())
        });
        let opened = open(urls.await).await.open(&stored("F"), &at("A")).await;
        match opened {
            Ok(opened) => assert!(is_mail && opened.raw.0 == bytes.as_bytes(), "{shown}"),
            Err(error) => {
                assert!(!is_mail, "{shown}");
                let code = if status == 200 { no_mail } else { lost };
                check(&error, code, TRANSIENT);
            }
        }
    }
}

/// A proxy sends its page for every message. That is about the server, and no text about one message fits.
#[tokio::test(start_paused = true)]
async fn a_page_in_place_of_every_message_is_an_outage() {
    tick(50);
    let urls = scripted(|line| {
        // Without an id each one needs its bytes.
        let all: Vec<_> = (0..20).map(|n| json!({ "id": format!("m{n}") })).collect();
        let page = json!({ "id": "F", "value": all }).to_string();
        let is_message = line.contains("/$value");
        (
            200,
            if is_message {
                "Access denied".to_owned()
            } else {
                page
            },
        )
    });
    let source = open(urls.await).await;
    let found = list(&*source, &stored("F"), ListQuery::default()).await;
    let [Err(error)] = &found[..] else {
        panic!("{found:?}");
    };
    check(error, "graph:connection-lost", ErrorClass::Unavailable);
}

/// Microsoft 365 hides it, and puts mail there that a person has not seen yet.
#[tokio::test]
async fn clutter_is_read_like_a_visible_folder() {
    let fake = start().await;
    add(&fake, &INBOX, &mail("m1"));
    add(&fake, &["Clutter"], &mail("m2"));
    fake.hide(USER, &["Clutter"]);
    // Its name in the language of the person.
    fake.rename(USER, "clutter", "Unwichtig");
    let source = open(fake.urls()).await;
    let expected = [("m1", "Inbox"), ("m2", "Unwichtig")]
        .map(|(id, folder)| (format!("{id}@example.com"), folder.to_owned()));
    let mut found = whole(&*source).await;
    found.sort();
    assert_eq!(found, expected);
    let clutter = folder(&*source, &["Unwichtig"]).await;
    assert_eq!((clutter.role, clutter.hidden), (FolderRole::None, false));
    let probe = connectors(fake.urls()).probe(Side::From, &endpoint()).await;
    assert_eq!(probe.unwrap().messages, Some(2));
}

/// Microsoft 365 offers `clutter` no longer. However it says so, all the other folders are read.
#[tokio::test]
async fn a_refusal_of_clutter_hides_no_other_folder() {
    for status in [400, 404, 410] {
        let fake = start().await;
        add(&fake, &INBOX, &mail("m1"));
        add(&fake, &["Work"], &mail("m2"));
        let clutter = "GET /mailFolders/clutter";
        fake.fault(clutter, 1_000, Fault::Status(status));
        let source = open(fake.urls()).await;
        let mut found = whole(&*source).await;
        found.sort();
        let expected = [("m1", "Inbox"), ("m2", "Work")]
            .map(|(id, folder)| (format!("{id}@example.com"), folder.to_owned()));
        assert_eq!(found, expected, "{status}");
        assert_eq!(count(&fake, "/mailFolders/clutter"), 1);
    }
}

/// The runner waits then, and no folder needs a wait of its own.
#[tokio::test(start_paused = true)]
async fn a_listing_ends_at_once_when_nobody_is_there() {
    tick(10);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let urls = BaseUrls {
        graph: base,
        ..scripted(|_| (200, "{}")).await
    };
    let (source, start) = (open(urls).await, Instant::now());
    let folder = stored("F");
    let mut items = list(&*source, &folder, ListQuery::default()).await;
    let error = items.pop().unwrap().unwrap_err();
    check(&error, "graph:connect-failed", ErrorClass::Unavailable);
    assert!(items.is_empty() && start.elapsed() < Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn a_listing_ends_with_its_error() {
    tick(10);
    for (fault, code, class) in [
        (403, "graph:403:ErrorAccessDenied", ErrorClass::Fatal),
        (400, "graph:400:ErrorInvalidRequest", ErrorClass::Rejected),
        // The folder is gone, and with it what it held.
        (404, "graph:404:ErrorItemNotFound", ErrorClass::Gone),
        (500, "graph:500:InternalServerError", TRANSIENT),
    ] {
        let fake = start().await;
        fill(&fake, &INBOX, 101);
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        for page in 0..3 {
            fake.before(LIST, page, move |fake| {
                fake.fault(LIST, 4, Fault::Status(fault));
            });
            let start = Instant::now();
            let mut items = list(&*source, &inbox, ListQuery::default()).await;
            let error = items.pop().unwrap().unwrap_err();
            check(&error, code, class);
            assert_eq!(items.len(), [0, 100, 101][page], "{code}");
            // 5 s, 30 s and 2 min, as the contract says.
            let waited = start.elapsed().as_secs();
            assert_eq!(waited / 10, if fault == 500 { 15 } else { 0 }, "{code}");
            fake.heal();
        }
    }
}

#[tokio::test]
async fn hidden_folders_come_last_and_with_their_mark() {
    let fake = start().await;
    add(&fake, &INBOX, &mail("m1"));
    add(&fake, &["Files"], &mail("m2"));
    add(&fake, &["PersonMetadata"], &mail("m3"));
    add(&fake, &["Outbox"], &mail("m4"));
    fake.hide(USER, &["PersonMetadata"]);
    // A hidden folder takes no name from one that people see.
    fake.hide(USER, &["Outbox"]);
    fake.rename(USER, "outbox", "Files");
    let source = open(fake.urls()).await;
    let folders = source.list_folders().await.unwrap();
    let folders = folders.iter().filter(|folder| folder.count != Some(0));
    let folders = folders.map(|folder| (folder.path.to_string(), folder.hidden));
    let mut folders: Vec<_> = folders.collect();
    folders[..2].sort();
    folders[2..].sort();
    let expected = [
        ("Files", false),
        ("Inbox", false),
        ("Files", true),
        ("PersonMetadata", true),
    ];
    assert_eq!(
        folders,
        expected.map(|(name, hidden)| (name.to_owned(), hidden))
    );

    // The test of a connection says what a person can count.
    let probe = connectors(fake.urls()).probe(Side::From, &endpoint()).await;
    let expected = Probe {
        folders: 6,
        messages: Some(2),
    };
    assert_eq!(probe, Ok(expected));
    only_reads(&fake);
}

/// The database has one row for each path, so the mail of the second folder would vanish. And its
/// index takes about 2,700 bytes.
#[tokio::test]
async fn every_folder_has_a_path_of_its_own_that_fits() {
    let fake = start().await;
    let long = "\u{e9}".repeat(255);
    let mut deep = vec![long.as_str(); 8];
    for last in ["a", "b"] {
        deep[7] = last;
        add(&fake, &deep, &mail(last));
    }
    fake.rename(USER, "outbox", "Inbox");
    let source = open(fake.urls()).await;
    let folders = source.list_folders().await.unwrap();
    let paths: Vec<_> = folders
        .iter()
        .map(|f| (f.path.to_string(), f.role))
        .collect();
    assert!(
        paths.contains(&("Inbox".into(), FolderRole::Inbox)),
        "{paths:?}"
    );
    let own: BTreeSet<_> = folders.iter().map(|f| f.path.segments()).collect();
    assert_eq!((own.len(), folders.len()), (15, 15));
    let weight = |path: &&[String]| path.iter().map(|name| name.len() + 8).sum::<usize>();
    assert!(own.iter().map(weight).max().unwrap() <= 2_000);
    assert_eq!(whole(&*source).await.len(), 2);
    assert!(
        paths.contains(&("Inbox (2)".into(), FolderRole::Outbox)),
        "{paths:?}"
    );
}

/// The check at the end asks for the folders once more: it must see one that is new.
#[tokio::test]
async fn every_list_of_folders_is_a_new_one() {
    let fake = start().await;
    let source = open(fake.urls()).await;
    let before = source.list_folders().await.unwrap().len();
    add(&fake, &["New"], &mail("m1"));
    let folders = source.list_folders().await.unwrap();
    assert_eq!(folders.len(), before + 1);
    let new = folders.iter().find(|f| f.path.name() == "New").unwrap();
    assert_eq!(new.count, Some(1));
}

/// Answers what `answer` says to a line `GET /path?query`. It gives a token by itself.
async fn scripted<B>(answer: impl Fn(&str) -> (u16, B) + Send + Sync + 'static) -> BaseUrls
where
    B: Into<Body> + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    scripted_at(listener, answer)
}

fn scripted_at<B>(
    listener: TcpListener,
    answer: impl Fn(&str) -> (u16, B) + Send + Sync + 'static,
) -> BaseUrls
where
    B: Into<Body> + 'static,
{
    let answer = Arc::new(answer);
    let app = Router::new().fallback(async move |method: Method, uri: Uri| {
        if uri.path().ends_with("/token") {
            let token = r#"{"access_token":"t","expires_in":3599}"#;
            return (StatusCode::OK, Body::from(token));
        }
        let (status, body) = answer(&format!("{method} {uri}"));
        (StatusCode::from_u16(status).unwrap(), body.into())
    });
    let base = format!("http://{}", listener.local_addr().unwrap());
    // Else a small piece waits in real time until the one before it is acknowledged.
    let listener = listener.tap_io(|tcp| tcp.set_nodelay(true).unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    BaseUrls {
        graph: base.clone(),
        graph_login: base,
        ..BaseUrls::default()
    }
}

/// A folder as the ledger keeps it.
fn stored(native: &str) -> Folder {
    Folder {
        path: FolderPath(vec!["Work".into()]),
        native: native.into(),
        role: FolderRole::None,
        selectable: true,
        hidden: false,
        count: None,
    }
}

const MIME: &str = "From: a@b.example\r\nSubject: s\r\n\r\ntext";

#[tokio::test]
async fn a_message_with_missing_fields_is_listed() {
    // Microsoft 365 writes MIME anew each time, and can put an id into it that it made up.
    let urls = scripted(|line| {
        if line.contains("/$value") {
            return (200, format!("Message-ID: <{line:p}@invented.example>\r\n{MIME}"));
        }
        let nothing = json!({ "id": "A", "internetMessageId": null, "subject": null, "receivedDateTime": null, "flag": null, "categories": null });
        let sent = json!({ "id": "B", "internetMessageId": "<b@x.example>", "sentDateTime": "2026-05-01T09:30:00Z", "singleValueExtendedProperties": [{ "id": "Integer 0xe08", "value": "no number" }] });
        (200, json!({ "value": [nothing, sent] }).to_string())
    })
    .await;
    let source = open(urls).await;
    let found = metas(&*source, &stored("F")).await;
    let key = IdentityKey::from_fields(&IdentityFields {
        from: "a@b.example",
        to: "",
        subject: "s",
        date: None,
        body: "text",
    });
    assert_eq!((&found[0].identity, &found[0].message_id), (&key, &None));
    assert_eq!((found[0].received_at, found[0].size), (None, None));
    assert_eq!(
        (found[0].flags, found[0].labels.len()),
        (Flags::default(), 0)
    );
    let sent = Some(datetime!(2026-05-01 09:30 UTC));
    assert_eq!((found[1].received_at, found[1].size), (sent, None));
}

/// An answer that does not fit the question is a lost one, and never an empty folder or message.
#[tokio::test(start_paused = true)]
async fn an_answer_that_does_not_fit_is_not_believed() {
    tick(50);
    let (lost, refused) = ("graph:connection-lost", "graph:host-refused");
    let cases = [
        (200, "", lost, TRANSIENT),
        (200, "<html>", lost, TRANSIENT),
        (200, "{}", lost, TRANSIENT),
        (200, r#"{"value":[{"id":""}]}"#, lost, TRANSIENT),
        (200, r#"{"value":[{"subject":"s"}]}"#, lost, TRANSIENT),
        // A proxy says so, and not Microsoft 365.
        (404, "not found", lost, TRANSIENT),
        (302, "", refused, ErrorClass::Fatal),
        (
            200,
            r#"{"value":[],"@odata.nextLink":"https://example.org/v1.0/x"}"#,
            refused,
            ErrorClass::Fatal,
        ),
    ];
    let run = |(status, body, code, class)| async move {
        let source = open(scripted(move |_| (status, body)).await).await;
        let folder = stored("F");
        let mut items = list(&*source, &folder, ListQuery::default()).await;
        check(&items.pop().unwrap().unwrap_err(), code, class);
        assert_eq!(items.len(), 0, "{body}");
        let refs: Vec<_> = source.list_refs(&folder).collect().await;
        check(refs.last().unwrap().as_ref().unwrap_err(), code, class);
    };
    join_all(cases.map(run)).await;
    // An empty message would be copied as one.
    let source =
        open(scripted(|line| (200, if line.contains("$value") { "" } else { "{}" })).await);
    let error = source.await.open(&stored("F"), &at("A")).await.unwrap_err();
    check(&error, "graph:not-a-message", TRANSIENT);
}

#[tokio::test]
async fn a_page_that_points_to_itself_ends_the_listing_with_an_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let link = format!("http://{}/again", listener.local_addr().unwrap());
    let urls = scripted_at(listener, move |_| {
        let one = json!({ "id": "A", "internetMessageId": "a" });
        let page = json!({ "value": [one], "@odata.nextLink": link });
        (200, page.to_string())
    });
    let source = open(urls).await;
    let folder = stored("F");
    let mut items = list(&*source, &folder, ListQuery::default()).await;
    let error = items.pop().unwrap().unwrap_err();
    check(&error, "graph:connection-lost", TRANSIENT);
    assert_eq!(items.len(), 1);
    let refs: Vec<_> = source.list_refs(&folder).collect().await;
    assert!(refs.len() == 1 && refs[0].is_err());
}

/// 150 MB on a slow line take longer than two minutes. Two minutes without a byte are the end, and
/// half an hour in all.
#[tokio::test(start_paused = true)]
async fn a_large_message_may_come_slowly_but_steadily() {
    tick(50);
    let run = |(pieces, ends, is_read, took): (u64, bool, bool, Range<u64>)| async move {
        let urls = scripted(move |line| {
            if !line.contains("/$value") {
                return (200, Body::from("{}"));
            }
            let pieces = stream::iter(0..pieces).then(|_| async {
                sleep(Duration::from_mins(1)).await;
                Ok::<_, Infallible>("a: b\r\n")
            });
            let rest = stream::once(async move {
                if !ends {
                    std::future::pending::<()>().await;
                }
                Ok("\r\ntext")
            });
            (200, Body::from_stream(pieces.chain(rest)))
        });
        let (source, start) = (open(urls.await).await, Instant::now());
        let opened = source.open(&stored("F"), &at("A")).await;
        let minutes = start.elapsed().as_secs() / 60;
        assert!(took.contains(&minutes), "{pieces}: {minutes}");
        match opened {
            Ok(opened) => assert!(is_read && opened.raw.0.ends_with(b"\r\ntext")),
            Err(error) => {
                assert!(!is_read, "{pieces}: {error:?}");
                check(&error, "graph:timeout", TRANSIENT);
            }
        }
    };
    let cases = [
        (20, true, true, 20..21),
        (2, false, false, 4..5),
        (100, true, false, 30..31),
    ];
    join_all(cases.map(run)).await;
}

/// One line for each long wait, or an operator cannot tell a throttle from a program that hangs.
#[tokio::test(start_paused = true)]
async fn a_long_throttle_stands_in_the_log_once() {
    tick(10);
    for (after, times) in [("300", 1), ("20", 9)] {
        let fake = start().await;
        fill(&fake, &INBOX, 2);
        let source = open(fake.urls()).await;
        let inbox = folder(&*source, &INBOX).await;
        fake.fault(LIST, times, Fault::StatusWithRetryAfter(429, after.into()));
        let (log, _guard) = Log::start();
        assert_eq!(metas(&*source, &inbox).await.len(), 2);
        let text = log.text();
        let warned = text.lines().filter(|line| line.contains(" WARN ")).count();
        assert_eq!(warned, 1, "{after}: {text}");
    }
}

/// No address, name or token, whatever happens.
#[tokio::test]
async fn nothing_secret_reaches_the_log() {
    let fake = start().await;
    let raw = message(None, "Salary", "private", &[("contract.pdf", 5)]);
    let id = add(&fake, &["Doctor"], &raw);
    add(&fake, &["Doctor"], &mail("m1"));
    fake.fault(FILES, 1, Fault::Status(400));
    fake.hide(USER, &["Outbox"]);
    let (log, _guard) = Log::start();
    let source = open(fake.urls()).await;
    let doctor = folder(&*source, &["Doctor"]).await;
    let items = list(&*source, &doctor, WITH_FILES).await;
    assert_eq!(items.len(), 2);
    source.open(&doctor, &at("AAMkNobody=")).await.unwrap_err();
    let text = log.text();
    assert!(text.contains("graph:404:ErrorItemNotFound"), "{text}");
    for secret in [
        "Salary",
        "private",
        "contract",
        "Doctor",
        "example.com",
        "Bearer",
        "hunter2",
        &id,
    ] {
        assert!(!text.contains(secret), "{secret}: {text}");
    }
}
