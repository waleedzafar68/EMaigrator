//! The IMAP source against the fake server, over real TLS.
#![allow(clippy::unwrap_used, clippy::panic)]

mod log;

use std::{fmt::Write as _, sync::Arc, time::Duration};

use emaigrator_connectors::{ConnectionSpec, Credential, Endpoint, ImapTls, Pacer, Rates, imap};
use emaigrator_core::{
    Account, AttachmentMeta, Attachments, AuthMethod, ErrorClass, Flags, Folder, FolderRole,
    IdentityFields, IdentityKey, ImapSettings, LimitSettings, ListItem, ListQuery, MailError,
    MailSource, MessageMeta, SourceRef, Window,
};
use emaigrator_testkit::{FakeImap, Fault, message};
use futures_util::StreamExt as _;
use log::Log;
use secrecy::SecretString;
use sha2::{Digest as _, Sha256};
use time::{OffsetDateTime, macros::datetime};

const USER: &str = "user@old.example.com";
const PASSWORD: &str = "app-pass \"1\"";
const DATE: &str = "05-Jan-2026 10:00:00 +0000";
const ALL: ListQuery = ListQuery {
    window: Window {
        since: None,
        before: None,
    },
    attachments: false,
};

struct Mailbox {
    fake: FakeImap,
    settings: ImapSettings,
}

/// Nothing that a test of this file does may change a mailbox.
impl Drop for Mailbox {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        for line in self.fake.commands() {
            let line = line.to_uppercase();
            for word in [
                "SELECT ", "STORE", "EXPUNGE", "COPY", "APPEND", "ENABLE", "MOVE",
            ] {
                assert!(!line.contains(word), "{line}");
            }
        }
    }
}

async fn start() -> Mailbox {
    start_with('/').await
}

async fn start_with(separator: char) -> Mailbox {
    let fake = FakeImap::start(separator).await;
    fake.add_user(USER, PASSWORD);
    let settings = ImapSettings {
        allowed_private_hosts: vec!["localhost".into()],
        allowed_ports: vec![fake.port(), fake.starttls_port()],
        extra_ca_file: Some(fake.ca_file()),
    };
    Mailbox { fake, settings }
}

fn pacer(connections: u32) -> Arc<Pacer> {
    Pacer::new(Rates::imap(&LimitSettings {
        imap_connections: connections,
        ..LimitSettings::default()
    }))
}

impl Mailbox {
    fn endpoint(&self) -> Endpoint {
        Endpoint {
            spec: ConnectionSpec::Imap {
                host: "localhost".into(),
                port: self.fake.port(),
                tls: ImapTls::Implicit,
                account: None,
            },
            credential: Credential {
                auth: AuthMethod::ImapBasic,
                secret: SecretString::from(PASSWORD),
            },
            mailbox: Account::parse(USER).unwrap(),
        }
    }

    async fn open(&self) -> Box<dyn MailSource> {
        imap::open(&self.endpoint(), &self.settings, pacer(2))
            .await
            .unwrap()
    }

    fn add(&self, folder: &str, flags: &str, date: &str, id: &str) {
        let mime = message(Some(&format!("<{id}>")), "s", "marker", &[]);
        self.fake.append(USER, folder, flags, date, &mime);
    }

    fn sent(&self, start: &str) -> Vec<String> {
        let mut commands = self.fake.commands();
        commands.retain(|line| line.starts_with(start));
        commands
    }
}

async fn folder(source: &dyn MailSource, native: &str) -> Folder {
    let folders = source.list_folders().await.unwrap();
    folders.into_iter().find(|f| f.native == native).unwrap()
}

async fn items(
    source: &dyn MailSource,
    folder: &Folder,
    query: ListQuery,
) -> Vec<Result<ListItem, MailError>> {
    source.list_messages(folder, query).collect().await
}

async fn list(source: &dyn MailSource, folder: &Folder, query: ListQuery) -> Vec<MessageMeta> {
    let found = items(source, folder, query).await;
    found
        .into_iter()
        .map(|item| match item.unwrap() {
            ListItem::Message(meta) => *meta,
            ListItem::Unreadable { at, error } => panic!("{at:?}: {error}"),
        })
        .collect()
}

fn ids(found: &[MessageMeta]) -> Vec<&str> {
    found
        .iter()
        .map(|m| m.message_id.as_deref().unwrap())
        .collect()
}

fn error(code: &str, class: ErrorClass) -> (String, ErrorClass) {
    (code.to_owned(), class)
}

fn parts(error: &MailError) -> (String, ErrorClass) {
    (error.code.as_str().to_owned(), error.class)
}

#[tokio::test]
async fn g20_only_mail_inside_the_window_is_listed() {
    let mailbox = start().await;
    mailbox.add("INBOX", "", "09-Jan-2026 23:59:59 +0000", "w1@example.com");
    mailbox.add("INBOX", "", "09-Jan-2026 23:30:00 -0800", "w2@example.com");
    mailbox.add("INBOX", "", "11-Jan-2026 23:59:59 +0000", "w3@example.com");
    mailbox.add("INBOX", "", "11-Jan-2026 23:30:00 -0800", "w4@example.com");
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;
    let window = |since, before| ListQuery {
        window: Window { since, before },
        attachments: false,
    };
    let since: OffsetDateTime = datetime!(2026-01-10 00:00 UTC);
    let before: OffsetDateTime = datetime!(2026-01-12 00:00 UTC);

    let found = list(&*source, &inbox, window(Some(since), Some(before))).await;
    assert_eq!(ids(&found), ["w2@example.com", "w3@example.com"]);
    // The offset of the server stays.
    assert_eq!(
        found[0].received_at.unwrap().to_string(),
        "2026-01-09 23:30:00.0 -08:00:00"
    );
    let searches = mailbox.sent("UID SEARCH");
    assert_eq!(searches.len(), 1);
    assert!(
        searches[0].contains("SINCE \"09-Jan-2026\" BEFORE \"14-Jan-2026\""),
        "{searches:?}"
    );

    // Each end alone. `since` is inside the window, `before` is not.
    let edge = datetime!(2026-01-09 23:59:59 UTC);
    let found = list(&*source, &inbox, window(Some(edge), None)).await;
    assert_eq!(found.len(), 4);
    let found = list(&*source, &inbox, window(None, Some(edge))).await;
    assert_eq!(found.len(), 0);
    // The same moment, written with another offset.
    let far = before.to_offset(time::macros::offset!(-10));
    let found = list(&*source, &inbox, window(None, Some(far))).await;
    assert_eq!(
        ids(&found),
        ["w1@example.com", "w2@example.com", "w3@example.com"]
    );
}

fn with_two_files() -> Vec<u8> {
    let mut mime = String::from(
        "Message-ID: <files@example.com>\r\nContent-Type: multipart/mixed; boundary=b1\r\n\r\n\
         --b1\r\nContent-Type: text/plain\r\n\r\nhello\r\n",
    );
    for (kind, name) in [
        (
            "application/pdf",
            "filename=\"=?utf-8?Q?Gr=C3=BC=C3=9Fe.pdf?=\"",
        ),
        ("application/x-word", "filename*=utf-8''Bericht%202026.docx"),
    ] {
        let _ = write!(
            mime,
            "--b1\r\nContent-Type: {kind}\r\nContent-Transfer-Encoding: base64\r\n\
             Content-Disposition: attachment; {name}\r\n\r\nSGVsbG8=\r\n"
        );
    }
    mime.push_str("--b1--\r\n");
    mime.into_bytes()
}

fn known(attachments: &Attachments) -> &[AttachmentMeta] {
    let Attachments::Known(files) = attachments else {
        panic!("the attachments are not known")
    };
    files
}

fn names(attachments: &Attachments) -> Vec<&str> {
    let files = known(attachments).iter();
    files.map(|file| file.name.as_deref().unwrap()).collect()
}

const WITH_FILES: ListQuery = ListQuery {
    attachments: true,
    ..ALL
};

#[tokio::test]
async fn g26_attachment_names_come_with_the_listing() {
    let mailbox = start().await;
    let fake = &mailbox.fake;
    fake.append(USER, "INBOX", "", DATE, &with_two_files());
    mailbox.add("INBOX", "", DATE, "none@example.com");
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;

    let found = list(&*source, &inbox, WITH_FILES).await;
    let files = known(&found[0].attachments);
    assert_eq!(
        names(&found[0].attachments),
        ["Grüße.pdf", "Bericht 2026.docx"]
    );
    assert_eq!(files[0].content_type.as_deref(), Some("application/pdf"));
    assert_eq!(files[0].size, Some(6));
    assert_eq!(found[1].attachments, Attachments::Known(Vec::new()));
    // No body was needed for that.
    assert!(
        !fake
            .commands()
            .iter()
            .any(|line| line.contains("BODY.PEEK"))
    );

    let found = list(&*source, &inbox, ALL).await;
    assert!(
        found
            .iter()
            .all(|meta| meta.attachments == Attachments::Unknown)
    );
}

/// What the listing says and what the core reads in the body itself must be one list. Otherwise a
/// complete message looks incomplete for ever.
#[tokio::test]
async fn the_listing_names_files_as_the_body_does() {
    let mailbox = start().await;
    let part = |head: &str, body: &str| format!("--b1\r\n{head}\r\n\r\n{body}\r\n");
    let parts = [
        part("Content-Type: text/html", "<p>"),
        part(
            "Content-Type: text/plain; name=\"notes; a \\\"b\\\".txt\"\r\nContent-Disposition: ATTACHMENT",
            "x",
        ),
        part("Content-Type: image/png\r\nContent-ID: <img1>", "x"),
        part("Content-Type: text/calendar", "x"),
        part(
            "Content-Type: application/x\r\nContent-Disposition: attachment; filename*0=\"long \"; filename*1=\"name.bin\"",
            "x",
        ),
        part(
            "Content-Type: message/rfc822",
            "Subject: =?utf-8?Q?Gr=C3=BC=C3=9Fe?=\r\nContent-Type: image/gif\r\n\r\nx",
        ),
        part("Content-Type: message/rfc822", "To: x\r\n\r\nx"),
        part("Content-Type: application/octet-stream", "x"),
        part("Content-Disposition: inline; filename=in.txt", "x"),
    ]
    .concat();
    let mime = format!(
        "Message-ID: <m@example.com>\r\nContent-Type: multipart/mixed; boundary=b1\r\n\r\n{parts}--b1--\r\n"
    );
    mailbox
        .fake
        .append(USER, "INBOX", "", DATE, mime.as_bytes());
    // One file and no multipart around it.
    let single =
        "Message-ID: <s@example.com>\r\nContent-Type: application/pdf; name=a.pdf\r\n\r\nx";
    mailbox
        .fake
        .append(USER, "INBOX", "", DATE, single.as_bytes());
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;
    let found = list(&*source, &inbox, WITH_FILES).await;
    assert_eq!(
        names(&found[0].attachments),
        [
            "notes; a \"b\".txt",
            "img1",
            "long name.bin",
            "Grüße",
            "attachment",
            "attachment"
        ]
    );
    for meta in &found {
        let raw = source.open(&inbox, &meta.at).await.unwrap().raw;
        let of_the_body = emaigrator_core::mime::attachments(&raw);
        let of_the_listing = known(&meta.attachments);
        let known_by = |files: &[AttachmentMeta]| -> Vec<_> {
            let of = |file: &AttachmentMeta| (file.name.clone(), file.content_type.clone());
            files.iter().map(of).collect()
        };
        assert_eq!(known_by(of_the_listing), known_by(&of_the_body));
    }
}

#[tokio::test]
async fn g32_a_thousand_messages_cost_a_thousand_body_reads() {
    let mailbox = start().await;
    for n in 0..1_000 {
        mailbox.add("INBOX", "", DATE, &format!("{n}@example.com"));
    }
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;
    let found = list(&*source, &inbox, ALL).await;
    assert_eq!(found.len(), 1_000);
    for (n, meta) in found.iter().enumerate() {
        let id = format!("{n}@example.com");
        assert_eq!(meta.message_id.as_ref(), Some(&id));
        let raw = source.open(&inbox, &meta.at).await.unwrap().raw;
        let raw = String::from_utf8(raw.0.to_vec()).unwrap();
        assert!(raw.contains(&format!("<{id}>")));
    }
    let commands = mailbox.fake.commands();
    let count = |wanted: &str| commands.iter().filter(|l| l.contains(wanted)).count();
    assert_eq!(count("BODY.PEEK[]"), 1_000);
    assert_eq!(count("ENVELOPE"), 5);
    assert_eq!(count("UID FETCH"), 1_005);
    assert_eq!(count("UID SEARCH"), 1);
    assert_eq!(count("EXAMINE"), 1);
    assert_eq!(count("AUTHENTICATE") + count("LOGIN"), 1);
}

#[tokio::test]
async fn g38_open_sources_never_exceed_the_connection_limit() {
    let mailbox = start().await;
    let pacer = pacer(1);
    let endpoint = mailbox.endpoint();
    let first = imap::open(&endpoint, &mailbox.settings, pacer.clone())
        .await
        .unwrap();
    let second = {
        let settings = mailbox.settings.clone();
        tokio::spawn(async move { imap::open(&endpoint, &settings, pacer).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!second.is_finished());
    assert_eq!(mailbox.sent("AUTHENTICATE").len(), 1);
    drop(first);
    second.await.unwrap().unwrap();
    assert_eq!(mailbox.sent("AUTHENTICATE").len(), 2);
}

#[tokio::test]
async fn mail_new_1_an_unselectable_folder_does_not_stop_the_listing() {
    let mailbox = start().await;
    let fake = &mailbox.fake;
    fake.add_folder(USER, "Projects", "\\Noselect");
    fake.add_folder(USER, "Projects/2026", "");
    fake.add_folder(USER, "Broken", "");
    for n in 0..3 {
        mailbox.add("Projects/2026", "", DATE, &format!("{n}@example.com"));
    }
    fake.answer("STATUS Broken", 1, "NO not now");
    let source = mailbox.open().await;
    let folders = source.list_folders().await.unwrap();
    let seen: Vec<_> = folders
        .iter()
        .map(|f| (f.path.to_string(), f.selectable, f.count))
        .collect();
    assert_eq!(
        seen,
        [
            ("INBOX".to_owned(), true, Some(0)),
            ("Projects".to_owned(), false, None),
            ("Projects/2026".to_owned(), true, Some(3)),
            ("Broken".to_owned(), true, None),
        ]
    );
    assert_eq!(folders[2].path.segments(), ["Projects", "2026"]);
    assert_eq!(mailbox.sent("STATUS").len(), 3);
    assert_eq!(mailbox.sent("STATUS Projects "), [""; 0]);

    fake.answer("EXAMINE", 1, "NO not allowed");
    let broken = items(&*source, &folders[3], ALL).await;
    assert_eq!(broken.len(), 1);
    let refused = broken[0].as_ref().unwrap_err();
    assert_eq!(
        parts(refused),
        error("imap:command-no", ErrorClass::Rejected)
    );
    assert_eq!(list(&*source, &folders[2], ALL).await.len(), 3);
    assert_eq!(mailbox.sent("AUTHENTICATE").len(), 1);
}

#[tokio::test]
async fn mail_new_4_the_bytes_arrive_unchanged() {
    let mailbox = start().await;
    let long = "x".repeat(1_200);
    let mut mime =
        format!("Message-ID: <a@example.com>\r\nSubject: s\r\n\r\n{long}\r\nspaces   \r\n")
            .into_bytes();
    mime.extend(b"\xc3\xbc and a lone \n and \xff\r\n\r\n");
    let mut with_nul = mime.clone();
    with_nul.extend(b"a \0 b\r\n");
    for bytes in [&mime, &with_nul] {
        mailbox.fake.append(USER, "INBOX", "\\Seen", DATE, bytes);
    }
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;
    let found = list(&*source, &inbox, ALL).await;
    for (meta, sent) in found.iter().zip([&mime, &with_nul]) {
        let opened = source.open(&inbox, &meta.at).await.unwrap();
        assert_eq!(opened.raw.0.len(), sent.len());
        assert_eq!(Sha256::digest(&opened.raw.0), Sha256::digest(sent));
        assert!(opened.flags.seen);
    }
}

#[tokio::test]
async fn flags_come_with_the_body() {
    let mailbox = start().await;
    mailbox.add("INBOX", "\\Seen \\Flagged $Label1", DATE, "a@example.com");
    mailbox.add(
        "INBOX",
        "\\Answered \\Draft \\Deleted",
        DATE,
        "b@example.com",
    );
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;
    let found = list(&*source, &inbox, ALL).await;
    let before = mailbox.fake.commands().len();
    let opened = source.open(&inbox, &found[0].at).await.unwrap();
    let first = Flags {
        seen: true,
        flagged: true,
        ..Flags::default()
    };
    assert_eq!(opened.flags, first);
    assert_eq!(found[0].flags, first);
    assert_eq!(opened.labels, Vec::<String>::new());
    let uid = found[0].at.0.split_once(':').unwrap().1;
    assert_eq!(
        mailbox.fake.commands()[before..],
        [format!("UID FETCH {uid} (UID FLAGS BODY.PEEK[])")]
    );
    let second = Flags {
        answered: true,
        draft: true,
        deleted: true,
        ..Flags::default()
    };
    assert_eq!(found[1].flags, second);
}

#[tokio::test]
async fn mail_new_12_an_imap_token_sign_in_is_refused() {
    assert!(serde_json::from_str::<AuthMethod>("\"ImapOAuthXoauth2\"").is_err());
    let mailbox = start().await;
    let refused = async |endpoint: Endpoint| {
        let result = imap::open(&endpoint, &mailbox.settings, pacer(2)).await;
        let refused = result.err().unwrap();
        assert_eq!(parts(&refused), error("imap:config", ErrorClass::Fatal));
    };
    let mut endpoint = mailbox.endpoint();
    endpoint.credential.auth = AuthMethod::GraphAppOAuth;
    refused(endpoint).await;
    let mut endpoint = mailbox.endpoint();
    endpoint.spec = ConnectionSpec::Gmail { account: None };
    refused(endpoint).await;
    assert_eq!(mailbox.fake.commands(), [""; 0]);
}

#[tokio::test]
async fn a_changed_uidvalidity_is_never_read() {
    let mailbox = start().await;
    mailbox.add("INBOX", "", DATE, "a@example.com");
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;
    let at = list(&*source, &inbox, ALL).await[0].at.clone();
    mailbox.fake.set_uidvalidity(USER, "INBOX", 9);
    let source = mailbox.open().await;
    let refused = source.open(&inbox, &at).await.unwrap_err();
    assert_eq!(
        parts(&refused),
        error("imap:uidvalidity-changed", ErrorClass::Rejected)
    );
    assert!(
        !mailbox
            .fake
            .commands()
            .iter()
            .any(|line| line.contains("BODY.PEEK[]"))
    );
}

#[tokio::test]
async fn a_message_that_is_gone_is_gone_and_nothing_else_is() {
    let mailbox = start().await;
    mailbox.add("INBOX", "", DATE, "a@example.com");
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;
    let at = list(&*source, &inbox, ALL).await[0].at.clone();
    let (validity, _) = at.0.split_once(':').unwrap();
    let nobody = SourceRef(format!("{validity}:4711"));
    let gone = source.open(&inbox, &nobody).await.unwrap_err();
    assert_eq!(parts(&gone), error("imap:message-gone", ErrorClass::Gone));
    // Not a reference of this source: an error, and no command.
    for odd in ["", "7", "x:1", "1:0", "1:2:3", "1:-1"] {
        let before = mailbox.fake.commands().len();
        let bad = source.open(&inbox, &SourceRef(odd.into())).await;
        assert_eq!(bad.unwrap_err().class, ErrorClass::Rejected, "{odd}");
        assert_eq!(mailbox.fake.commands().len(), before);
    }
    source.open(&inbox, &at).await.unwrap();
}

#[tokio::test]
async fn one_wrong_password_is_one_sign_in() {
    let mailbox = start().await;
    let mut endpoint = mailbox.endpoint();
    endpoint.credential.secret = SecretString::from("Sup3rSecretAppPassw0rd!");
    let refused = imap::open(&endpoint, &mailbox.settings, pacer(1)).await;
    let refused = refused.err().unwrap();
    assert_eq!(
        parts(&refused),
        error("imap:auth-failed", ErrorClass::Fatal)
    );
    assert_eq!(mailbox.fake.commands(), ["AUTHENTICATE PLAIN"]);
}

#[tokio::test]
async fn the_log_has_every_sign_in_and_nothing_of_the_mailbox() {
    let (log, _guard) = Log::start();

    let mailbox = start().await;
    mailbox.add("INBOX", "", DATE, "in@example.com");
    mailbox.fake.add_folder(USER, "Payroll", "");
    mailbox
        .fake
        .answer("AUTHENTICATE", 1, "NO [AUTHENTICATIONFAILED] hunter2");
    mailbox.fake.answer("STATUS Payroll", 1, "NO hunter2");
    let refused = imap::open(&mailbox.endpoint(), &mailbox.settings, pacer(1)).await;
    assert!(refused.is_err());
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;
    let found = list(&*source, &inbox, ALL).await;
    source.open(&inbox, &found[0].at).await.unwrap();

    let log = log.text();
    let server = format!("localhost:{} (Implicit)", mailbox.fake.port());
    let sign_ins: Vec<_> = log.lines().filter(|line| line.contains(&server)).collect();
    assert_eq!(sign_ins.len(), 2, "{log}");
    assert!(sign_ins[0].contains("DEBUG") && sign_ins[0].contains("imap:auth-failed"));
    assert!(sign_ins[1].contains("DEBUG") && sign_ins[1].contains("ok"));
    for secret in [
        USER,
        PASSWORD,
        "hunter2",
        "Payroll",
        "in@example.com",
        "marker",
    ] {
        assert!(!log.contains(secret), "{log}");
    }
}

#[tokio::test]
async fn folders_have_real_names_roles_and_the_inbox_first() {
    let mailbox = start_with('.').await;
    let fake = &mailbox.fake;
    for (name, attributes) in [
        ("Grüße & more", "\\HasNoChildren"),
        ("A/B", ""),
        ("Gesendet", "\\Sent"),
        ("Sent Items", ""),
        ("Deleted Items", ""),
        ("Clients.Trash", ""),
        ("INBOX.Drafts", ""),
        ("Ghost", "\\NonExistent"),
        ("Everything", "\\All"),
    ] {
        fake.add_folder(USER, name, attributes);
    }
    mailbox.add("Grüße & more", "", DATE, "a@example.com");
    let source = mailbox.open().await;
    let folders = source.list_folders().await.unwrap();
    let seen: Vec<_> = folders
        .iter()
        .map(|f| (f.path.0.join("|"), f.role, f.selectable))
        .collect();
    let expected = [
        ("INBOX", FolderRole::Inbox, true),
        ("Grüße & more", FolderRole::None, true),
        ("A/B", FolderRole::None, true),
        ("Gesendet", FolderRole::Sent, true),
        // The server names another folder for sent mail.
        ("Sent Items", FolderRole::None, true),
        ("Deleted Items", FolderRole::Trash, true),
        // A folder of the user that only has the same name.
        ("Clients|Trash", FolderRole::None, true),
        ("INBOX|Drafts", FolderRole::Drafts, true),
        ("Ghost", FolderRole::None, false),
        ("Everything", FolderRole::All, true),
    ];
    let expected = expected.map(|(path, role, selectable)| (path.to_owned(), role, selectable));
    assert_eq!(seen, expected);
    assert!(folders.iter().all(|f| !f.hidden));
    // The name goes back as it came.
    let found = list(&*source, &folders[1], ALL).await;
    assert_eq!(ids(&found), ["a@example.com"]);
}

/// MAIL-I30: they are listed, so that the plan can name them. Their marks take nothing from our folders. The folder above them is
/// theirs too, or the new mailbox gets an empty one.
#[tokio::test]
async fn folders_of_others_are_hidden() {
    for has_namespace in [true, false] {
        let mailbox = start().await;
        if !has_namespace {
            mailbox.fake.without("NAMESPACE");
        }
        for (name, attributes) in [
            ("user", ""),
            ("user/ann/Sent", "\\Sent"),
            ("#shared", ""),
            ("#shared/team", ""),
            ("Sent", ""),
            ("users", ""),
        ] {
            mailbox.fake.add_folder(USER, name, attributes);
            mailbox.add(name, "", DATE, "a@example.com");
        }
        let (log, _guard) = Log::start();
        let folders = mailbox.open().await.list_folders().await.unwrap();
        let log = log.text();
        let told = "folders of others are left out folders=4";
        assert_eq!(log.contains(told), has_namespace, "{log}");
        assert!(!log.contains("#shared"), "{log}");
        let seen = folders.iter().map(|f| (&*f.native, f.role, f.hidden));
        let seen: Vec<_> = seen.collect();
        let sent = |is_ours| {
            if is_ours {
                FolderRole::Sent
            } else {
                FolderRole::None
            }
        };
        let mut expected = vec![
            ("INBOX", FolderRole::Inbox, false),
            ("Sent", sent(has_namespace), false),
            ("users", FolderRole::None, false),
            ("user", FolderRole::None, has_namespace),
            ("user/ann/Sent", FolderRole::Sent, has_namespace),
            ("#shared", FolderRole::None, has_namespace),
            ("#shared/team", FolderRole::None, has_namespace),
        ];
        if !has_namespace {
            // In the order of the server.
            expected[1..].rotate_left(2);
        }
        assert_eq!(seen, expected);
        assert!(folders[1..].iter().all(|f| f.count == Some(1)));
    }
}

#[tokio::test]
async fn a_message_without_an_id_gets_the_key_of_its_content() {
    let mailbox = start().await;
    let mime = "From: \"A B\" <a@example.com>\r\nTo: b@example.com, C <c@example.com>\r\n\
                Subject: =?utf-8?Q?Gr=C3=BC=C3=9Fe?=\r\n\
                Content-Type: text/plain; charset=utf-8\r\n\
                Content-Transfer-Encoding: base64\r\n\r\nSGVsbG8=\r\n";
    mailbox
        .fake
        .append(USER, "INBOX", "", DATE, mime.as_bytes());
    mailbox.add("INBOX", "", DATE, "a@example.com");
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;
    let found = list(&*source, &inbox, ALL).await;
    let key = IdentityKey::from_fields(&IdentityFields {
        from: "\"A B\" <a@example.com>",
        to: "b@example.com, \"C\" <c@example.com>",
        subject: "Grüße",
        date: Some(datetime!(2026-01-05 10:00 UTC)),
        body: "Hello",
    });
    assert_eq!(found[0].identity, key);
    assert_eq!(found[0].message_id, None);
    assert_eq!(found[0].subject.as_deref(), Some("Grüße"));
    assert_eq!(found[1].identity.as_str(), "mid:a@example.com");
    // One body, for the one message that needs it.
    let bodies = mailbox.fake.commands();
    let bodies = bodies.iter().filter(|line| line.contains("BODY.PEEK[]"));
    assert_eq!(bodies.count(), 1);
}

#[tokio::test]
async fn starttls_and_workmail_use_the_same_checks() {
    let mailbox = start().await;
    let mut endpoint = mailbox.endpoint();
    endpoint.spec = ConnectionSpec::Imap {
        host: "localhost".into(),
        port: mailbox.fake.starttls_port(),
        tls: ImapTls::StartTls,
        account: None,
    };
    let source = imap::open(&endpoint, &mailbox.settings, pacer(1))
        .await
        .unwrap();
    assert_eq!(source.list_folders().await.unwrap().len(), 1);
    assert_eq!(
        mailbox.fake.commands()[..3],
        ["STARTTLS", "CAPABILITY", "AUTHENTICATE PLAIN"]
    );

    // A private address without the setting is refused, and so is a file that is no certificate.
    for settings in [
        ImapSettings {
            allowed_private_hosts: Vec::new(),
            ..mailbox.settings.clone()
        },
        ImapSettings {
            extra_ca_file: Some("/does/not/exist.pem".into()),
            ..mailbox.settings.clone()
        },
    ] {
        let refused = imap::open(&endpoint, &settings, pacer(1)).await;
        assert_eq!(refused.err().unwrap().class, ErrorClass::Fatal);
    }
    assert_eq!(mailbox.sent("STARTTLS").len(), 1);
}

/// A call that is given up leaves half an answer in the socket. The next one must not read it.
#[tokio::test]
async fn a_session_that_was_given_up_is_not_used_again() {
    let mailbox = start().await;
    mailbox.add("INBOX", "", DATE, "a@example.com");
    mailbox.add("INBOX", "", DATE, "b@example.com");
    // One connection: the one that was given up must give its place back.
    let source = imap::open(&mailbox.endpoint(), &mailbox.settings, pacer(1))
        .await
        .unwrap();
    let inbox = folder(&*source, "INBOX").await;
    let found = list(&*source, &inbox, ALL).await;
    let slow = Fault::Delay(Duration::from_millis(200));
    mailbox.fake.fault("UID FETCH", 1, slow);
    let given_up = source.open(&inbox, &found[0].at);
    let given_up = tokio::time::timeout(Duration::from_millis(50), given_up).await;
    assert!(given_up.is_err());
    tokio::time::sleep(Duration::from_millis(250)).await;
    let opened = source.open(&inbox, &found[1].at).await.unwrap();
    let text = String::from_utf8(opened.raw.0.to_vec()).unwrap();
    assert!(text.contains("<b@example.com>"));
    assert_eq!(mailbox.sent("AUTHENTICATE").len(), 2);
}

#[tokio::test]
async fn a_listing_goes_on_while_another_folder_is_read() {
    let mailbox = start().await;
    mailbox.fake.add_folder(USER, "Other", "");
    mailbox.add("Other", "", DATE, "other@example.com");
    for n in 0..401 {
        mailbox.add("INBOX", "", DATE, &format!("{n}@example.com"));
    }
    let source = mailbox.open().await;
    let (inbox, other) = (
        folder(&*source, "INBOX").await,
        folder(&*source, "Other").await,
    );
    let at = list(&*source, &other, ALL).await[0].at.clone();
    let mut listing = source.list_messages(&inbox, ALL);
    let mut seen = Vec::new();
    while let Some(item) = listing.next().await {
        let ListItem::Message(meta) = item.unwrap() else {
            panic!()
        };
        seen.push(meta.message_id.unwrap());
        if seen.len() % 200 == 100 {
            source.open(&other, &at).await.unwrap();
        }
    }
    let expected: Vec<_> = (0..401).map(|n| format!("{n}@example.com")).collect();
    assert_eq!(seen, expected);
}

/// Plans `NO` for each set that holds the message, down to the message alone.
fn refuse(fake: &FakeImap, uid: u32, (mut from, mut to): (u32, u32)) {
    while from < to {
        fake.answer(
            &format!("UID FETCH {from}:{to}"),
            1,
            "NO [SERVERBUG] hunter2",
        );
        let middle = from + (to - from + 1).div_ceil(2);
        if uid < middle {
            to = middle - 1;
        } else {
            from = middle;
        }
    }
    fake.answer(&format!("UID FETCH {uid}"), 1, "NO [SERVERBUG] hunter2");
}

#[tokio::test]
async fn one_message_that_the_server_refuses_costs_only_itself() {
    let mailbox = start().await;
    for n in 101..=300 {
        mailbox.add("INBOX", "", DATE, &format!("{n}@example.com"));
    }
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;
    for bad in [101, 187, 300] {
        refuse(&mailbox.fake, bad, (101, 300));
        let before = mailbox.fake.commands().len();
        let found = items(&*source, &inbox, ALL).await;
        assert!(mailbox.fake.commands().len() - before < 20);
        assert_eq!(found.len(), 200);
        for (uid, item) in (101..).zip(&found) {
            match item {
                Ok(ListItem::Message(meta)) => {
                    assert_eq!(meta.message_id, Some(format!("{uid}@example.com")));
                    assert_ne!(uid, bad);
                }
                Ok(ListItem::Unreadable { at, error }) => {
                    assert!(at.0.ends_with(&format!(":{bad}")));
                    assert_eq!(
                        parts(error),
                        self::error("imap:command-no", ErrorClass::Rejected)
                    );
                    assert_eq!(uid, bad);
                }
                other => panic!("{other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn a_folder_that_refuses_every_message_is_one_error() {
    let mailbox = start().await;
    for n in 0..450 {
        mailbox.add("INBOX", "", DATE, &format!("{n}@example.com"));
    }
    let source = mailbox.open().await;
    let inbox = folder(&*source, "INBOX").await;
    mailbox
        .fake
        .answer("UID FETCH", 10_000, "NO [NOPERM] hunter2");
    let found = items(&*source, &inbox, ALL).await;
    assert_eq!(found.len(), 1);
    assert_eq!(
        parts(found[0].as_ref().unwrap_err()),
        error("imap:command-no", ErrorClass::Rejected)
    );
    assert!(mailbox.fake.commands().len() < 450);
}
