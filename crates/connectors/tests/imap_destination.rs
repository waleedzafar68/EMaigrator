//! Writing mail to an IMAP server, against the fake one: in the right folder, once, unchanged.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use emaigrator_connectors::{
    BaseUrls, ConnectionSpec, ConnectorFactory as _, Connectors, Credential, Endpoint, ImapTls,
};
use emaigrator_core::{
    Account, Attachments, Attempt, AuthMethod, DestEntry, DestId, ErrorClass, Flags, Folder,
    FolderPath, FolderRole, GraphSettings, IdentityKey, ImapSettings, ItemKind, LimitSettings,
    ListItem, ListQuery, MailDestination, MailError, MessageMeta, MigrationKey, RawMessage, Side,
    SourceRef, WriteJournal, WriteRequest, Written, explain,
};
use emaigrator_testkit::{FakeImap, Fault, message};
use futures_util::TryStreamExt as _;
use time::{OffsetDateTime, macros::datetime};

const USER: &str = "user@new.example.com";
const PASSWORD: &str = "app-pass \"1\"";
const DATE: &str = "05-Jan-2026 10:00:00 +0000";
/// Of the messages that a test writes.
const SENT: &str = "24-Dec-2025 18:30:00 +0000";
const MID: &str = "<m1@example.com>";
const TEST_FOLDER: &str = "EMaigrator test";
const MINUTE: Duration = Duration::from_secs(60);

struct Setup {
    fake: FakeImap,
    connectors: Arc<Connectors>,
}

fn path(segments: &[&str]) -> FolderPath {
    FolderPath(segments.iter().map(|&s| s.to_owned()).collect())
}

impl Setup {
    async fn new(separator: char) -> Self {
        Self::with_connections(separator, 2).await
    }

    async fn with_connections(separator: char, imap_connections: u32) -> Self {
        let fake = FakeImap::start(separator).await;
        fake.add_user(USER, PASSWORD);
        let settings = ImapSettings {
            allowed_private_hosts: vec!["localhost".into()],
            allowed_ports: vec![fake.port()],
            extra_ca_file: Some(fake.ca_file()),
        };
        let limits = LimitSettings {
            imap_connections,
            ..LimitSettings::default()
        };
        let urls = BaseUrls::default();
        let connectors = Connectors::new(settings, GraphSettings::default(), limits, urls);
        let connectors = connectors.unwrap();
        Self { fake, connectors }
    }

    fn at(&self) -> Endpoint {
        Endpoint {
            spec: ConnectionSpec::Imap {
                host: "localhost".into(),
                port: self.fake.port(),
                tls: ImapTls::Implicit,
                account: None,
            },
            credential: Credential {
                auth: AuthMethod::ImapBasic,
                secret: PASSWORD.into(),
            },
            mailbox: Account::parse(USER).unwrap(),
        }
    }

    async fn open(&self) -> Box<dyn MailDestination> {
        self.connectors.destination(&self.at()).await.unwrap()
    }

    async fn probe(&self) -> Result<(), MailError> {
        self.connectors.probe(Side::To, &self.at()).await.map(drop)
    }

    /// The commands that begin with this word, without the length of a message.
    fn sent(&self, word: &str) -> Vec<String> {
        let commands = self.fake.commands().into_iter();
        let of_word = commands.filter(|line| line.split(' ').next() == Some(word));
        of_word
            .map(|line| match line.rsplit_once(" {") {
                Some((line, _)) => line.to_owned(),
                None => line,
            })
            .collect()
    }

    fn count(&self, folder: &str) -> usize {
        self.fake.messages(USER, folder).len()
    }
}

struct Mail {
    meta: MessageMeta,
    raw: Vec<u8>,
}

fn mail(id: Option<&str>, body: &str) -> Mail {
    let at = SourceRef("1:1".into());
    let meta = MessageMeta {
        identity: id
            .and_then(IdentityKey::from_message_id)
            .unwrap_or_else(|| IdentityKey::unreadable(&at)),
        at,
        message_id: id.map(str::to_owned),
        received_at: Some(datetime!(2025-12-24 18:30:00 UTC)),
        subject: None,
        flags: Flags::default(),
        labels: Vec::new(),
        size: None,
        attachments: Attachments::Unknown,
        kind: ItemKind::Mail,
    };
    let raw = message(id, "s", body, &[]);
    Mail { meta, raw }
}

struct NoJournal;

#[async_trait]
impl WriteJournal for NoJournal {
    async fn draft_created(&self, _id: &DestId) -> Result<(), MailError> {
        panic!("an IMAP server has no drafts of ours");
    }
}

async fn write(
    to: &dyn MailDestination,
    folder: &Folder,
    mail: &Mail,
    taken: Option<&[DestId]>,
) -> Result<Written, MailError> {
    let request = WriteRequest {
        meta: &mail.meta,
        raw: RawMessage(mail.raw.clone().into()),
        key: MigrationKey([7; 32]),
        attempt: match taken {
            None => Attempt::First,
            Some(_) => Attempt::Repeat { draft: None },
        },
        taken: taken.unwrap_or_default(),
    };
    to.write(folder, request, &NoJournal).await
}

fn id(text: &str) -> DestId {
    DestId(text.to_owned())
}

fn parts(error: &MailError) -> (&str, ErrorClass) {
    (error.code.as_str(), error.class)
}

/// Each once on a server with UIDPLUS and once on one without.
async fn on_both(separator: char) -> [Setup; 2] {
    let without = Setup::new(separator).await;
    without.fake.without("UIDPLUS");
    [Setup::new(separator).await, without]
}

#[tokio::test]
async fn mail_new_8_connection_test_leaves_nothing_behind() {
    for setup in on_both('/').await {
        let before = setup.fake.folders(USER);
        setup.probe().await.unwrap();
        assert_eq!(setup.count("INBOX"), 0);
        assert_eq!(setup.fake.folders(USER), before);
        let quoted = format!("\"{TEST_FOLDER}\"");
        assert_eq!(setup.sent("CREATE"), [format!("CREATE {quoted}")]);
        assert_eq!(setup.sent("DELETE"), [format!("DELETE {quoted}")]);
        assert_eq!(setup.sent("APPEND"), [format!("APPEND {quoted} (\\Seen)")]);
    }
}

#[tokio::test]
async fn mail_new_8_a_refused_delete_is_reported() {
    let setup = Setup::new('/').await;
    setup.fake.answer("DELETE", 1, "NO not allowed");
    let error = setup.probe().await.unwrap_err();
    assert_eq!(parts(&error), ("imap:test-folder-left", ErrorClass::Fatal));
    let text = explain(&error.code).unwrap();
    let help = format!("{text:?}");
    assert!(
        help.contains(TEST_FOLDER) && help.contains("Delete"),
        "{help}"
    );
    // The folder that is left is used, and nobody deletes what this test has not made.
    setup.probe().await.unwrap();
    assert_eq!(setup.sent("DELETE").len(), 1);
    assert_eq!(setup.fake.folders(USER), ["INBOX", TEST_FOLDER]);
}

/// Else nobody knows of it, and each later test puts one more message into it.
#[tokio::test]
async fn a_folder_that_the_connection_test_leaves_is_named() {
    let left = ("imap:test-folder-left", ErrorClass::Fatal);
    for (is_made, expected) in [
        (true, left),
        (
            false,
            (
                "imap:connection-lost",
                ErrorClass::Transient { retry_after: None },
            ),
        ),
    ] {
        let setup = Setup::new('/').await;
        let lost = if is_made {
            Fault::ApplyThenDrop
        } else {
            Fault::DropConnection
        };
        setup.fake.fault("CREATE", 1, lost);
        let error = setup.probe().await.unwrap_err();
        assert_eq!(parts(&error), expected);
        assert_eq!(setup.fake.folders(USER).len() > 1, is_made);
    }

    // The time of the test ends before it can delete the folder.
    let setup = Setup::new('/').await;
    setup.fake.fault("APPEND", 1, Fault::Delay(3 * MINUTE));
    let end = async {
        while setup.sent("APPEND").is_empty() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        tokio::time::pause();
        tokio::time::advance(MINUTE).await;
    };
    let (tested, ()) = tokio::join!(setup.probe(), end);
    assert_eq!(parts(&tested.unwrap_err()), left);
}

#[tokio::test]
async fn a_connection_test_that_may_not_write_says_so_and_leaves_no_folder() {
    let setup = Setup::new('/').await;
    setup
        .fake
        .answer("APPEND", 1, "NO [OVERQUOTA] full (hunter2)");
    let error = setup.probe().await.unwrap_err();
    assert_eq!(parts(&error), ("imap:over-quota", ErrorClass::Fatal));
    assert_eq!(setup.fake.folders(USER), ["INBOX"]);
    setup.fake.answer("CREATE", 1, "NO [NOPERM] no (hunter2)");
    let error = setup.probe().await.unwrap_err();
    let refused = ("imap:folder-not-created", ErrorClass::Rejected);
    assert_eq!(parts(&error), refused);
    assert_eq!(setup.sent("APPEND").len(), 1);
}

#[tokio::test]
async fn mail_new_9_a_substring_hit_is_not_the_same_message() {
    for setup in on_both('/').await {
        let there = message(Some("<xa1@example.com>"), "s", "other", &[]);
        setup.fake.append(USER, "INBOX", "", DATE, &there);
        let to = setup.open().await;
        let inbox = to.ensure_folder(&path(&["Inbox"])).await.unwrap();
        let ours = mail(Some("<a1@example.com>"), "ours");
        let done = write(&*to, &inbox, &ours, Some(&[])).await.unwrap();
        assert_eq!(done, Written::Created(id("1700000001:102:INBOX")));
        assert_eq!(setup.count("INBOX"), 2);
        // The server was asked, and it did find the other one.
        let asked = setup.sent("UID");
        assert!(
            asked.iter().any(|line| line.contains("a1@example.com")),
            "{asked:?}"
        );
    }
}

#[tokio::test]
async fn mail_new_9_a_copy_that_another_row_holds_is_not_ours() {
    let here = Written::AlreadyThere(id("7:101:INBOX"));
    let new = Written::Created(id("7:102:INBOX"));
    // Those that are taken, what comes back, and how many messages there are then.
    let cases: [(&[&str], &Written, usize); 6] = [
        (&[], &here, 1),
        (&["7:101:INBOX"], &new, 2),
        // A number from before the server renumbered the folder.
        (&["6:1:INBOX"], &new, 2),
        // The server never told the number of that copy.
        (&["7:0:INBOX"], &new, 2),
        // These two say nothing about this folder.
        (&["7:101:Projects"], &here, 1),
        (&["6:1:INBOX/7:101:INBOX"], &here, 1),
    ];
    for (taken, expected, messages) in cases {
        for setup in on_both('/').await {
            setup.fake.set_uidvalidity(USER, "INBOX", 7);
            let there = message(Some(MID), "s", "one", &[]);
            setup.fake.append(USER, "INBOX", "", SENT, &there);
            let to = setup.open().await;
            let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
            let taken: Vec<_> = taken.iter().map(|&text| id(text)).collect();
            let done = write(&*to, &inbox, &mail(Some(MID), "two"), Some(&taken)).await;
            assert_eq!(done.unwrap(), *expected, "{taken:?}");
            assert_eq!(setup.count("INBOX"), messages, "{taken:?}");
            assert_eq!(setup.sent("APPEND").len(), messages - 1, "{taken:?}");
        }
    }
}

/// After a lost answer the messages that came since are looked at, because the search of a server can miss a new message or this header.
#[tokio::test]
async fn a_lost_answer_is_found_without_a_search_for_the_header() {
    for (fault, is_there) in [(Fault::ApplyThenDrop, true), (Fault::DropConnection, false)] {
        for setup in on_both('/').await {
            setup.fake.find_no_headers();
            // Of the person, and older than ours.
            for body in ["x", "y"] {
                let there = message(Some(MID), "s", body, &[]);
                setup.fake.append(USER, "INBOX", "", DATE, &there);
            }
            let to = setup.open().await;
            let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
            let ours = mail(Some(MID), "ours");
            setup.fake.fault("APPEND", 1, fault.clone());
            let lost = write(&*to, &inbox, &ours, None).await.unwrap_err();
            assert!(matches!(lost.class, ErrorClass::Transient { .. }));
            // Mail that came later.
            let later = message(Some("<later@example.com>"), "s", "z", &[]);
            setup.fake.append(USER, "INBOX", "", DATE, &later);

            let taken = [id("1700000001:101:INBOX"), id("1700000001:102:INBOX")];
            let again = write(&*to, &inbox, &ours, Some(&taken)).await.unwrap();
            let expected = if is_there {
                Written::AlreadyThere(id("1700000001:103:INBOX"))
            } else {
                Written::Created(id("1700000001:104:INBOX"))
            };
            assert_eq!(again, expected);
            assert_eq!(setup.count("INBOX"), 4);
        }
    }
}

/// A server also gives the last message for `102:*` when it has a smaller number.
#[tokio::test]
async fn a_message_from_before_the_first_try_is_not_ours() {
    let setup = Setup::new('/').await;
    let to = setup.open().await;
    let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
    // Another program has put it there after our listing: no row knows it.
    let there = message(Some(MID), "s", "of the person", &[]);
    setup.fake.append(USER, "INBOX", "", SENT, &there);
    let ours = mail(Some(MID), "ours");
    setup.fake.fault("APPEND", 1, Fault::DropConnection);
    write(&*to, &inbox, &ours, None).await.unwrap_err();
    let again = write(&*to, &inbox, &ours, Some(&[])).await.unwrap();
    assert_eq!(again, Written::Created(id("1700000001:102:INBOX")));
}

/// A folder that is open may not show yet what another session has written.
#[tokio::test]
async fn each_look_after_a_lost_answer_opens_the_folder_anew() {
    let setup = Setup::new('/').await;
    let to = setup.open().await;
    let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
    let ours = mail(Some(MID), "ours");
    setup.fake.answer("APPEND", 2, "NO [UNAVAILABLE] later");
    write(&*to, &inbox, &ours, None).await.unwrap_err();
    for looks in 1..=2 {
        let _ = write(&*to, &inbox, &ours, Some(&[])).await;
        assert_eq!(setup.sent("EXAMINE").len(), looks);
    }
    assert_eq!(setup.count("INBOX"), 1);
}

/// Where the place of the first try is not known any more, the search has to do.
#[tokio::test]
async fn a_lost_answer_is_found_by_its_header_where_no_number_helps() {
    for renumbered in [true, false] {
        for setup in on_both('/').await {
            let to = setup.open().await;
            let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
            let ours = mail(Some(MID), "ours");
            // The person deletes it, so in the new numbers ours comes before the place of the first try.
            if renumbered {
                let old = message(Some("<old@example.com>"), "s", "b", &[]);
                setup.fake.append(USER, "INBOX", "", DATE, &old);
            }
            if !renumbered {
                setup.fake.answer("STATUS", 1, "NO not now (hunter2)");
            }
            setup.fake.fault("APPEND", 1, Fault::ApplyThenDrop);
            write(&*to, &inbox, &ours, None).await.unwrap_err();
            let mut validity = 1_700_000_001;
            if renumbered {
                validity += 1;
                setup.fake.remove(USER, "INBOX", 101);
                setup.fake.set_uidvalidity(USER, "INBOX", validity);
            }
            let again = write(&*to, &inbox, &ours, Some(&[])).await.unwrap();
            assert_eq!(
                again,
                Written::AlreadyThere(id(&format!("{validity}:101:INBOX")))
            );
            assert_eq!(setup.count("INBOX"), 1);
        }
    }
}

/// Our copy and that of a twin, whose row holds this id, came after our first try.
#[tokio::test]
async fn after_a_lost_answer_only_a_copy_without_a_number_can_be_the_one_of_a_twin() {
    for (held, copies, is_there) in [
        // From before: it lies in front of the first try.
        ("6:55:INBOX", 1, true),
        // The server never told its number, so it can be the one that is there.
        ("1700000001:0:INBOX", 1, false),
        ("1700000001:0:INBOX", 2, true),
    ] {
        let setup = Setup::new('/').await;
        let to = setup.open().await;
        let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
        let ours = mail(Some(MID), "ours");
        setup.fake.fault("APPEND", 1, Fault::DropConnection);
        write(&*to, &inbox, &ours, None).await.unwrap_err();
        for _ in 0..copies {
            let there = message(Some(MID), "s", "b", &[]);
            setup.fake.append(USER, "INBOX", "", SENT, &there);
        }
        let again = write(&*to, &inbox, &ours, Some(&[id(held)])).await;
        let again = again.unwrap();
        assert_eq!(
            matches!(again, Written::AlreadyThere(_)),
            is_there,
            "{held} {copies}"
        );
    }
}

/// Two copies are there and one of them is held under its old number: the other one is ours.
#[tokio::test]
async fn a_renumbered_copy_hides_only_one_message() {
    let setup = Setup::new('/').await;
    for body in ["one", "two"] {
        let there = message(Some(MID), "s", body, &[]);
        setup.fake.append(USER, "INBOX", "", SENT, &there);
    }
    let to = setup.open().await;
    let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
    let taken = [id("6:55:INBOX")];
    let done = write(&*to, &inbox, &mail(Some(MID), "two"), Some(&taken)).await;
    let last = Written::AlreadyThere(id("1700000001:102:INBOX"));
    assert_eq!(done.unwrap(), last);
}

/// The person or another program puts mail with this Message-ID into the folder between two tries. Its second says that it is not ours.
#[tokio::test]
async fn other_mail_with_this_id_is_not_ours() {
    for (fault, is_there) in [(Fault::ApplyThenDrop, true), (Fault::DropConnection, false)] {
        for setup in on_both('/').await {
            let to = setup.open().await;
            let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
            let ours = mail(Some(MID), "ours");
            let other = message(Some(MID), "s", "other", &[]);
            let put = || setup.fake.append(USER, "INBOX", "", DATE, &other);
            setup.fake.fault("APPEND", 1, fault.clone());
            write(&*to, &inbox, &ours, None).await.unwrap_err();
            put();
            if !is_there {
                put();
            }
            // In the same session, and in one that knows no place of the first try.
            let later = setup.open().await;
            let again = write(&*to, &inbox, &ours, Some(&[])).await.unwrap();
            let expected = if is_there {
                Written::AlreadyThere(id("1700000001:101:INBOX"))
            } else {
                Written::Created(id("1700000001:103:INBOX"))
            };
            assert_eq!(again, expected);
            let again = write(&*later, &inbox, &ours, Some(&[])).await.unwrap();
            let (Written::Created(ours_id) | Written::AlreadyThere(ours_id)) = expected;
            assert_eq!(again, Written::AlreadyThere(ours_id));
        }
    }
}

/// Then the header itself is read, as in a listing.
#[tokio::test]
async fn a_lost_answer_is_found_where_no_envelope_can_be_read() {
    for finds_headers in [true, false] {
        for setup in on_both('/').await {
            setup.fake.break_envelopes();
            if !finds_headers {
                setup.fake.find_no_headers();
            }
            let to = setup.open().await;
            let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
            let ours = mail(Some(MID), "ours");
            setup.fake.fault("APPEND", 1, Fault::ApplyThenDrop);
            write(&*to, &inbox, &ours, None).await.unwrap_err();
            let again = write(&*to, &inbox, &ours, Some(&[])).await.unwrap();
            assert_eq!(again, Written::AlreadyThere(id("1700000001:101:INBOX")));
            // Without `APPENDUID` the number is found in the same way.
            let next = mail(Some("<m2@example.com>"), "next");
            let next = write(&*to, &inbox, &next, None).await.unwrap();
            assert_eq!(next, Written::Created(id("1700000001:102:INBOX")));
        }
    }
}

/// The message can be there, so a refusal here is no answer about it: the runner looks again.
#[tokio::test]
async fn a_refused_look_after_a_lost_answer_is_a_passing_error() {
    for (command, answer) in [
        ("EXAMINE", "NO not now (hunter2)"),
        ("UID SEARCH", "NO not now (hunter2)"),
        ("UID SEARCH", "BAD what (hunter2)"),
        ("UID FETCH", "NO bad message (hunter2)"),
    ] {
        let setup = Setup::new('/').await;
        let to = setup.open().await;
        let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
        let ours = mail(Some(MID), "ours");
        setup.fake.fault("APPEND", 1, Fault::ApplyThenDrop);
        write(&*to, &inbox, &ours, None).await.unwrap_err();
        setup.fake.answer(command, 1, answer);
        let error = write(&*to, &inbox, &ours, Some(&[])).await.unwrap_err();
        let passing = ErrorClass::Transient { retry_after: None };
        assert_eq!(parts(&error), ("imap:protocol-error", passing), "{answer}");
        let again = write(&*to, &inbox, &ours, Some(&[])).await.unwrap();
        assert_eq!(again, Written::AlreadyThere(id("1700000001:101:INBOX")));
    }
}

/// Known limit: a server that finds no header numbers the folder anew, and then an answer is lost. The message is there twice, but not
/// once more for each answer that is lost after that.
#[tokio::test]
async fn a_folder_that_is_numbered_anew_doubles_a_message_only_once() {
    for setup in on_both('/').await {
        setup.fake.find_no_headers();
        let to = setup.open().await;
        let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
        let first = mail(Some("<first@example.com>"), "first");
        write(&*to, &inbox, &first, None).await.unwrap();
        setup.fake.set_uidvalidity(USER, "INBOX", 7);
        let ours = mail(Some(MID), "ours");
        setup.fake.fault("APPEND", 3, Fault::ApplyThenDrop);
        write(&*to, &inbox, &ours, None).await.unwrap_err();
        write(&*to, &inbox, &ours, Some(&[])).await.unwrap_err();
        let again = write(&*to, &inbox, &ours, Some(&[])).await.unwrap();
        assert_eq!(again, Written::AlreadyThere(id("7:103:INBOX")));
        assert_eq!(setup.count("INBOX"), 3);
    }
}

/// A new number of the folder is not the same as a copy that somebody deleted, and only the connector can read its ids.
#[tokio::test]
async fn an_id_from_before_a_new_uidvalidity_is_told_from_one_that_is_gone() {
    let to = Setup::new('/').await.open().await;
    let now = id("7:9:a:b");
    for (known, is_renumbered) in [
        ("6:1:a:b", true),
        // The server did not tell this number.
        ("7:0:a:b", true),
        ("0:0:a:b", true),
        ("7:1:a:b", false),
        ("7:9:a:b", false),
        // Of another folder.
        ("6:1:a", false),
        ("nonsense", false),
    ] {
        let told = to.is_renumbered(&id(known), Some(&now));
        assert_eq!(told, is_renumbered, "{known}");
        // An empty folder does not say how it is numbered.
        assert!(to.is_renumbered(&id(known), None), "{known}");
    }
}

/// A Message-ID in every shape that mail has it: it is found again, and only it.
#[tokio::test]
async fn a_message_is_found_again_by_any_id() {
    let long = format!("<{}@example.com>", "x".repeat(600));
    for odd in [
        "<Mixed.Case@Example.com>",
        "no-brackets@example.com",
        "<with space@example.com>",
        "<\"quoted\\\\part\"@example.com>",
        "<gr\u{fc}n@example.com>",
        "<\u{fc}\u{e4}>",
        long.as_str(),
    ] {
        let setup = Setup::new('/').await;
        let other = message(Some("<other@example.com>"), "s", "other", &[]);
        setup.fake.append(USER, "INBOX", "", DATE, &other);
        let to = setup.open().await;
        let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
        let ours = mail(Some(odd), "ours");
        let first = write(&*to, &inbox, &ours, None).await.unwrap();
        let ours_id = id("1700000001:102:INBOX");
        assert_eq!(first, Written::Created(ours_id.clone()), "{odd}");
        let again = write(&*to, &inbox, &ours, Some(&[])).await.unwrap();
        assert_eq!(again, Written::AlreadyThere(ours_id), "{odd}");
    }
}

#[tokio::test]
async fn without_an_id_the_new_message_is_the_one_that_was_not_there() {
    for setup in on_both('/').await {
        let old = message(None, "s", "old", &[]);
        setup.fake.append(USER, "INBOX", "", DATE, &old);
        let to = setup.open().await;
        let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
        let done = write(&*to, &inbox, &mail(None, "new"), None).await.unwrap();
        assert_eq!(done, Written::Created(id("1700000001:102:INBOX")));
        // It cannot be told from others, so a repeat writes it again (R-25).
        let again = write(&*to, &inbox, &mail(None, "new"), Some(&[])).await;
        assert_eq!(again.unwrap(), Written::Created(id("1700000001:103:INBOX")));
    }
}

/// The message is in the folder. An error now would write it a second time.
#[tokio::test]
async fn a_message_without_a_number_is_still_written() {
    let setup = Setup::new('/').await;
    setup.fake.without("UIDPLUS");
    let to = setup.open().await;
    let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
    setup.fake.answer("UID SEARCH", 1, "NO not now (hunter2)");
    let ours = mail(Some(MID), "ours");
    let done = write(&*to, &inbox, &ours, None).await.unwrap();
    assert_eq!(done, Written::Created(id("1700000001:0:INBOX")));
    setup.fake.fault("EXAMINE", 1, Fault::DropConnection);
    let done = write(&*to, &inbox, &ours, None).await.unwrap();
    assert_eq!(done, Written::Created(id("0:0:INBOX")));
    assert_eq!(setup.count("INBOX"), 2);
}

#[tokio::test]
async fn mail_new_10_the_prefix_is_used_for_create_and_append() {
    for has_namespace in [true, false] {
        for setup in on_both('.').await {
            setup.fake.set_prefix("INBOX.");
            if !has_namespace {
                setup.fake.without("NAMESPACE");
                // Then only the names of the other folders can tell.
                setup.fake.add_folder(USER, "INBOX.Old", "");
            }
            let to = setup.open().await;
            let folder = to
                .ensure_folder(&path(&["Projects", "2026"]))
                .await
                .unwrap();
            assert_eq!(folder.native, "INBOX.Projects.2026");
            assert_eq!(
                setup.sent("CREATE"),
                ["CREATE INBOX.Projects", "CREATE INBOX.Projects.2026"]
            );
            write(&*to, &folder, &mail(Some(MID), "m"), None)
                .await
                .unwrap();
            assert_eq!(setup.count("INBOX.Projects.2026"), 1);
            let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
            write(&*to, &inbox, &mail(Some(MID), "m"), None)
                .await
                .unwrap();
            assert_eq!(setup.count("INBOX"), 1);
            // Below the inbox of a server that keeps every folder there.
            let below = to
                .ensure_folder(&path(&["INBOX", "Projects"]))
                .await
                .unwrap();
            assert_eq!(below.native, "INBOX.Projects");
            // The same path again, also in another session, is the same folder.
            let again = setup.open().await;
            let same = again.ensure_folder(&path(&["Projects", "2026"])).await;
            assert_eq!(same.unwrap().native, folder.native);
            assert_eq!(setup.sent("CREATE").len(), 2);
            let folders = again.list_folders().await.unwrap();
            assert!(
                folders
                    .iter()
                    .any(|f| f.path == path(&["Projects", "2026"]))
            );
        }
    }
}

#[tokio::test]
async fn a_folder_name_goes_to_the_server_as_it_reads_names() {
    // Separator, path, and the name at the server.
    let cases: [(char, &[&str], &str); 8] = [
        ('.', &["v1.0", "a.b"], "v1_0.a_b"),
        ('/', &["v1.0", "a.b"], "v1.0/a.b"),
        ('/', &["Entw\u{fc}rfe & mehr"], "Entw\u{fc}rfe & mehr"),
        ('/', &["&AOQ-"], "&AOQ-"),
        (
            '/',
            &["\u{1f4e7} \u{65e5}\u{672c}\u{8a9e}"],
            "\u{1f4e7} \u{65e5}\u{672c}\u{8a9e}",
        ),
        ('/', &["say \"hi\" \\ bye"], "say \"hi\" \\ bye"),
        ('\0', &["Projects", "2026"], "Projects/2026"),
        // Many servers refuse these signs, and one such name would end the whole mailbox.
        ('/', &["100%", "*new*\r\n\u{85}"], "100_/_new____"),
    ];
    for (separator, asked, name) in cases {
        let setup = Setup::new(separator).await;
        let to = setup.open().await;
        let folder = to.ensure_folder(&path(asked)).await.unwrap();
        assert!(setup.fake.folders(USER).iter().any(|f| f == name), "{name}");
        write(&*to, &folder, &mail(Some(MID), "m"), None)
            .await
            .unwrap();
        assert_eq!(setup.count(name), 1, "{name}");
        // It is read back under the path that made it.
        let again = write(&*to, &folder, &mail(Some(MID), "m"), Some(&[])).await;
        assert!(matches!(again.unwrap(), Written::AlreadyThere(_)), "{name}");
        let entries: Vec<_> = to.list_entries(&folder).try_collect().await.unwrap();
        assert_eq!(entries.len(), 1, "{name}");
        let made = setup.sent("CREATE").len();
        let other = setup.open().await;
        assert_eq!(
            other.ensure_folder(&path(asked)).await.unwrap().native,
            folder.native
        );
        assert_eq!(setup.sent("CREATE").len(), made, "{name}");
    }
    // Where the server takes them, the folder is there with just this name.
    let setup = Setup::new('/').await;
    setup.fake.add_folder(USER, "100%", "");
    setup.fake.add_folder(USER, "100_", "");
    let to = setup.open().await;
    let folder = to.ensure_folder(&path(&["100%"])).await.unwrap();
    assert_eq!(folder.native, "100%");
}

#[tokio::test]
async fn imap_special_folder_is_found_in_any_language() {
    let setup = Setup::new('/').await;
    setup.fake.add_folder(USER, "Sent", "");
    setup.fake.add_folder(USER, "Gesendet", "\\Sent");
    let to = setup.open().await;
    let sent = to.ensure_folder(&path(&["Sent Items"])).await.unwrap();
    assert_eq!(
        (sent.native.as_str(), sent.role),
        ("Gesendet", FolderRole::Sent)
    );
    write(&*to, &sent, &mail(Some(MID), "m"), None)
        .await
        .unwrap();
    assert_eq!(setup.count("Gesendet"), 1);
    assert_eq!(setup.sent("CREATE"), [""; 0]);
    let below = to
        .ensure_folder(&path(&["Sent Items", "2024"]))
        .await
        .unwrap();
    assert_eq!(below.native, "Gesendet/2024");

    let setup = Setup::new('/').await;
    setup.fake.without("SPECIAL-USE");
    setup.fake.add_folder(USER, "Sent", "\\Sent");
    let to = setup.open().await;
    let sent = to.ensure_folder(&path(&["Gesendet"])).await.unwrap();
    assert_eq!(sent.native, "Sent");
    write(&*to, &sent, &mail(Some(MID), "m"), None)
        .await
        .unwrap();
    assert_eq!(setup.count("Sent"), 1);
    assert_eq!(setup.sent("CREATE"), [""; 0]);
}

/// Else the next run would write into the other one, and miss the copies there. The one with just this name goes first: we can have made it,
/// and another program the other one.
#[tokio::test]
async fn of_two_folders_for_one_standard_name_each_run_takes_the_same() {
    for names in [["Sent", "Sent Items"], ["Sent Items", "Sent"]] {
        let setup = Setup::new('/').await;
        for name in names {
            setup.fake.add_folder(USER, name, "");
        }
        for (asked, expected) in [
            ("Sent Items", "Sent Items"),
            ("Sent", "Sent"),
            ("Gesendet", "Sent"),
        ] {
            let to = setup.open().await;
            let sent = to.ensure_folder(&path(&[asked])).await.unwrap();
            assert_eq!(sent.native, expected);
        }
        // The mark of the server says more than a name.
        setup.fake.add_folder(USER, "Outbox 2", "\\Sent");
        let to = setup.open().await;
        let sent = to.ensure_folder(&path(&["Sent Items"])).await.unwrap();
        assert_eq!(sent.native, "Outbox 2");
    }
}

/// `LIST` also gives what others share with the user, and with their marks. Mail that went there
/// would lie where others read it.
#[tokio::test]
async fn mail_never_goes_into_a_folder_of_somebody_else() {
    // Our prefix, the folder of somebody else, and ours. The fake calls all below `user/`,
    // `#shared/` and `#public/` folders of others.
    for (prefix, theirs, ours) in [
        ("", "user/ann/Sent", "Sent"),
        ("", "#shared/Sent", "Sent"),
        // Of two prefixes in one another the longer one says whose folder it is.
        ("user/me/", "user/ann/Sent", "user/me/Sent"),
        ("#shared/me/", "#shared/Sent", "#shared/me/Sent"),
    ] {
        for is_there in [true, false] {
            let setup = Setup::new('/').await;
            setup.fake.set_prefix(prefix);
            setup.fake.add_folder(USER, theirs, "\\Sent");
            if is_there {
                setup.fake.add_folder(USER, ours, "");
            }
            let to = setup.open().await;
            let sent = to.ensure_folder(&path(&["Sent"])).await.unwrap();
            assert_eq!(sent.native, ours, "{theirs}");
            write(&*to, &sent, &mail(Some(MID), "private"), None)
                .await
                .unwrap();
            assert_eq!((setup.count(theirs), setup.count(ours)), (0, 1));
            let folders = to.list_folders().await.unwrap();
            assert!(folders.iter().all(|folder| folder.native != theirs));
        }
    }
    // An old folder can have such a name too.
    let setup = Setup::new('/').await;
    setup.fake.add_folder(USER, "user/ann", "");
    let to = setup.open().await;
    let refused = to.ensure_folder(&path(&["user", "ann", "Old"])).await;
    assert_eq!(
        parts(&refused.unwrap_err()),
        ("imap:folder-not-created", ErrorClass::Rejected)
    );
    assert_eq!(setup.sent("CREATE"), ["CREATE user"]);

    // The folder above them can be one of the person.
    let setup = Setup::new('/').await;
    setup.fake.add_folder(USER, "user", "");
    let user = setup.open().await.ensure_folder(&path(&["user"])).await;
    assert_eq!(user.unwrap().native, "user");
    assert_eq!(setup.sent("CREATE"), [""; 0]);
}

/// Else a second migration would not find what the first one has copied.
#[tokio::test]
async fn a_standard_folder_below_a_prefix_is_found_by_its_name() {
    for prefix in ["mail/", "INBOX/", ""] {
        let setup = Setup::new('/').await;
        setup.fake.set_prefix(prefix);
        let first = setup.open().await;
        let made = first.ensure_folder(&path(&["Sent Items"])).await.unwrap();
        assert_eq!(made.native, format!("{prefix}Sent Items"));
        let later = setup.open().await;
        for name in ["Sent", "Sent Items"] {
            let sent = later.ensure_folder(&path(&[name])).await.unwrap();
            assert_eq!((sent.native, sent.role), (made.native.clone(), made.role));
        }
    }
}

/// Many mail programs hide a folder that is not subscribed.
#[tokio::test]
async fn a_new_folder_is_subscribed() {
    let setup = Setup::new('/').await;
    setup.fake.add_folder(USER, "Clients", "");
    let to = setup.open().await;
    // A refusal is no reason to leave out the mail.
    setup.fake.answer("SUBSCRIBE", 1, "NO not here (hunter2)");
    let folder = to
        .ensure_folder(&path(&["Clients", "Gr\u{fc}n", "A"]))
        .await;
    assert_eq!(folder.unwrap().native, "Clients/Gr&APw-n/A");
    let expected = ["SUBSCRIBE Clients/Gr&APw-n", "SUBSCRIBE Clients/Gr&APw-n/A"];
    assert_eq!(setup.sent("SUBSCRIBE"), expected);
    // Neither a folder that is there nor the one of the connection test.
    to.ensure_folder(&path(&["Clients"])).await.unwrap();
    setup.probe().await.unwrap();
    assert_eq!(setup.sent("SUBSCRIBE"), expected);
}

/// The plan says that two names of one standard folder become one, so they must.
#[tokio::test]
async fn a_standard_folder_that_is_new_is_made_once() {
    let setup = Setup::new('/').await;
    let to = setup.open().await;
    let first = to.ensure_folder(&path(&["Envoy\u{e9}s"])).await.unwrap();
    assert_eq!(
        (first.path, first.count),
        (path(&["Envoy\u{e9}s"]), Some(0))
    );
    let gmail = to
        .ensure_folder(&path(&["[Gmail]", "Sent Mail"]))
        .await
        .unwrap();
    assert_eq!(gmail.native, first.native);
    // It may hold mail by now.
    assert_eq!(gmail.count, None);
    let later = setup
        .open()
        .await
        .ensure_folder(&path(&["Sent"]))
        .await
        .unwrap();
    assert_eq!(later.native, first.native);
    assert_eq!(setup.sent("CREATE").len(), 1);
}

#[tokio::test]
async fn a_folder_that_somebody_else_made_is_used() {
    let setup = Setup::new('/').await;
    let to = setup.open().await;
    to.list_folders().await.unwrap();
    // Another program, after this one has read the folders.
    setup.fake.add_folder(USER, "Projects", "");
    let folder = to.ensure_folder(&path(&["Projects"])).await.unwrap();
    assert_eq!((folder.native.as_str(), folder.count), ("Projects", None));
    // A server that does not tell capitals from small letters.
    setup
        .fake
        .answer("CREATE", 1, "NO [ALREADYEXISTS] there (hunter2)");
    let folder = to.ensure_folder(&path(&["PROJECTS"])).await.unwrap();
    assert_eq!(folder.native, "Projects");
    // One that does: both are there.
    let folder = to.ensure_folder(&path(&["projects"])).await.unwrap();
    assert_eq!(folder.native, "projects");
    // Told as empty, nobody would look for the copies in it.
    let again = to.ensure_folder(&path(&["Projects"])).await.unwrap();
    assert_eq!((again.native.as_str(), again.count), ("Projects", None));
}

#[tokio::test]
async fn a_name_without_mail_becomes_a_folder() {
    let setup = Setup::new('/').await;
    setup.fake.add_folder(USER, "Clients", "\\Noselect");
    let to = setup.open().await;
    let below = to.ensure_folder(&path(&["Clients", "A"])).await.unwrap();
    assert_eq!(below.native, "Clients/A");
    assert_eq!(setup.sent("CREATE"), ["CREATE Clients/A"]);
    let itself = to.ensure_folder(&path(&["Clients"])).await.unwrap();
    assert!(itself.selectable);
    write(&*to, &itself, &mail(Some(MID), "m"), None)
        .await
        .unwrap();
    assert_eq!(setup.count("Clients"), 1);
    // Also when it is the one that the server names for sent mail.
    setup.fake.add_folder(USER, "Gesendet", "\\Noselect \\Sent");
    let to = setup.open().await;
    let sent = to.ensure_folder(&path(&["Sent"])).await.unwrap();
    assert_eq!((sent.native.as_str(), sent.selectable), ("Sent", true));
}

#[tokio::test]
async fn imap_round_trip_keeps_flags_and_date() {
    for setup in on_both('/').await {
        let mut sent = mail(Some(MID), "marker");
        sent.meta.flags = Flags {
            seen: true,
            flagged: true,
            answered: true,
            draft: true,
            // Another folder of the old server may only have hidden it.
            deleted: true,
        };
        // It goes out in UTC.
        sent.meta.received_at = Some(datetime!(2025-12-24 20:30:00 +2));
        let to = setup.open().await;
        let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
        write(&*to, &inbox, &sent, None).await.unwrap();
        let flags = "\\Seen \\Flagged \\Answered \\Draft";
        let expected = format!("APPEND INBOX ({flags}) \"{SENT}\"");
        assert_eq!(setup.sent("APPEND"), [expected]);

        let source = setup.connectors.source(&setup.at()).await.unwrap();
        let folders = source.list_folders().await.unwrap();
        let listed = source.list_messages(&folders[0], ListQuery::default());
        let listed: Vec<ListItem> = listed.try_collect().await.unwrap();
        let [ListItem::Message(meta)] = &listed[..] else {
            panic!("{listed:?}");
        };
        assert_eq!(meta.received_at, sent.meta.received_at);
        let flags = Flags {
            deleted: false,
            ..sent.meta.flags
        };
        assert_eq!(meta.flags, flags);
        let opened = source.open(&folders[0], &meta.at).await.unwrap();
        assert_eq!(opened.raw.0, sent.raw);
    }
}

/// Line ends of every kind, long lines, bytes of no alphabet: the length counts them all.
#[tokio::test]
async fn the_bytes_go_out_unchanged() {
    let setup = Setup::new('/').await;
    let to = setup.open().await;
    let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
    let mut odd = mail(Some(MID), "m");
    odd.raw.extend(b"a\nb\rc\r\n\r\n.\r\n{12}\r\nA9 LOGOUT\r\n");
    odd.raw.extend(1..=255_u8);
    odd.raw.extend(vec![b'x'; 300_000]);
    write(&*to, &inbox, &odd, None).await.unwrap();
    let there = setup.fake.messages(USER, "INBOX").remove(0);
    assert!(there.mime == odd.raw);
    assert_eq!(there.flags, [""; 0]);
    let line = setup.fake.commands().pop().unwrap();
    assert!(line.ends_with(&format!(" {{{}}}", odd.raw.len())), "{line}");
}

/// What the server says no to, and what that costs: this message, the mailbox, or a wait.
#[tokio::test]
async fn each_refusal_has_its_class() {
    use ErrorClass::{Fatal, Rejected, Throttled, Unavailable};
    let throttled = Throttled { retry_after: None };
    for (answer, code, class) in [
        ("NO [OVERQUOTA] full", "imap:over-quota", Fatal),
        ("NO [TOOBIG] big", "imap:too-big", Rejected),
        ("NO [UNAVAILABLE] down", "imap:unavailable", Unavailable),
        ("NO [THROTTLED] slow", "imap:throttled", throttled),
        ("NO no", "imap:command-no", Rejected),
        ("BAD bad", "imap:command-bad", Rejected),
    ] {
        let setup = Setup::new('/').await;
        let to = setup.open().await;
        let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
        setup.fake.answer("APPEND", 1, answer);
        let ours = mail(Some(MID), "m");
        let error = write(&*to, &inbox, &ours, None).await.unwrap_err();
        assert_eq!(parts(&error), (code, class), "{answer}");
        assert_eq!(setup.count("INBOX"), 0);
        if class == throttled {
            // The next one waits for some seconds.
            continue;
        }
        // The next one goes on, in a session that is in order.
        write(&*to, &inbox, &ours, Some(&[])).await.unwrap();
        assert_eq!(setup.count("INBOX"), 1);
    }
}

/// The server says no before it has seen the message, and then nothing of it may go out.
#[tokio::test]
async fn a_folder_that_was_deleted_is_no_fault_of_the_message() {
    let setup = Setup::new('/').await;
    let to = setup.open().await;
    let mut gone = to.ensure_folder(&path(&["Projects"])).await.unwrap();
    gone.native = "Deleted meanwhile".into();
    let ours = mail(Some(MID), "m");
    for taken in [None, Some(&[][..])] {
        let error = write(&*to, &gone, &ours, taken).await.unwrap_err();
        let expected = ("imap:folder-not-found", ErrorClass::Unavailable);
        assert_eq!(parts(&error), expected);
    }
    // The same session goes on.
    let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
    write(&*to, &inbox, &ours, None).await.unwrap();
    let sign_ins = setup.sent("AUTHENTICATE").len();
    assert_eq!(sign_ins, 1);
}

#[tokio::test]
async fn a_folder_that_the_server_refuses_has_a_code_of_its_own() {
    for answer in ["NO no", "NO [NOPERM] no", "NO [LIMIT] too many", "BAD no"] {
        let setup = Setup::new('/').await;
        let to = setup.open().await;
        setup.fake.answer("CREATE", 1, answer);
        let error = to.ensure_folder(&path(&["Projects"])).await.unwrap_err();
        let expected = ("imap:folder-not-created", ErrorClass::Rejected);
        assert_eq!(parts(&error), expected, "{answer}");
        assert!(explain(&error.code).is_some());
        // The person made it by hand.
        to.ensure_folder(&path(&["Projects"])).await.unwrap();
    }
    let setup = Setup::new('/').await;
    let to = setup.open().await;
    // A parent that is refused is no reason to stop, when its folder can be made.
    setup.fake.add_folder(USER, "Projects/2025", "");
    setup.fake.answer("CREATE", 1, "NO no");
    setup.fake.add_folder(USER, "Projects/2026", "");
    let folder = to
        .ensure_folder(&path(&["Projects", "2026"]))
        .await
        .unwrap();
    assert_eq!(folder.native, "Projects/2026");
    for (answer, code) in [
        ("NO [OVERQUOTA] full", "imap:over-quota"),
        ("NO [UNAVAILABLE] down", "imap:unavailable"),
    ] {
        setup.fake.answer("CREATE", 1, answer);
        let error = to.ensure_folder(&path(&["New"])).await.unwrap_err();
        assert_eq!(error.code.as_str(), code);
    }
}

#[tokio::test]
async fn the_entries_say_what_is_there_without_a_body() {
    let setup = Setup::new('/').await;
    setup.fake.set_uidvalidity(USER, "INBOX", 7);
    let with_file = message(Some(MID), "s", "m", &[("a.bin", 200)]);
    for mime in [&with_file, &message(None, "s", "m", &[]), &with_file] {
        setup.fake.append(USER, "INBOX", "", DATE, mime);
    }
    let to = setup.open().await;
    let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
    let received_at: Option<OffsetDateTime> = Some(datetime!(2026-01-05 10:00:00 UTC));
    let entry = |uid: u32, message_id: Option<&str>| DestEntry {
        id: id(&format!("7:{uid}:INBOX")),
        message_id: message_id.map(str::to_owned),
        key: None,
        received_at,
        attachments: Attachments::Unknown,
    };
    let found: Vec<_> = to.list_entries(&inbox).try_collect().await.unwrap();
    let mid = Some("m1@example.com");
    assert_eq!(found, [entry(101, mid), entry(102, None), entry(103, mid)]);
    let commands = setup.fake.commands();
    assert!(
        !commands.iter().any(|line| line.contains("BODY[]")),
        "{commands:?}"
    );
    // One that the server cannot give is there all the same.
    setup
        .fake
        .answer("UID FETCH", 1, "NO bad message (hunter2)");
    setup
        .fake
        .answer("UID FETCH 101 ", 1, "NO bad message (hunter2)");
    let found: Vec<_> = to.list_entries(&inbox).try_collect().await.unwrap();
    assert_eq!(found.len(), 3);

    let files = to.attachments_of(&inbox, &id("7:101:INBOX")).await.unwrap();
    let Attachments::Known(files) = files else {
        panic!("{files:?}");
    };
    assert_eq!(files[0].name.as_deref(), Some("a.bin"));
    let none = to.attachments_of(&inbox, &id("7:102:INBOX")).await.unwrap();
    assert_eq!(none, Attachments::Known(Vec::new()));
    let error = to
        .attachments_of(&inbox, &id("7:109:INBOX"))
        .await
        .unwrap_err();
    assert_eq!(parts(&error), ("imap:message-gone", ErrorClass::Gone));
    let error = to
        .add_attachments(&inbox, &id("7:102:INBOX"), Vec::new())
        .await;
    let expected = ("imap:cannot-add-attachment", ErrorClass::Rejected);
    assert_eq!(parts(&error.unwrap_err()), expected);
    assert!(!to.stores_key());
}

/// A check opens its mailbox a second time while the first one is still open.
#[tokio::test]
async fn one_allowed_connection_is_enough_for_two_destinations() {
    let setup = Setup::with_connections('/', 1).await;
    let first = setup.open().await;
    let second = setup.open().await;
    assert_eq!(first.list_folders().await.unwrap().len(), 1);
    assert_eq!(second.list_folders().await.unwrap().len(), 1);
    drop((first, second));
    // With a new password it is another sign-in.
    let mut at = setup.at();
    at.credential.secret = "wrong".into();
    let error = setup.connectors.destination(&at).await.err().unwrap();
    assert_eq!(parts(&error), ("imap:auth-failed", ErrorClass::Fatal));
}

#[tokio::test]
async fn no_command_deletes_or_changes_mail() {
    let setup = Setup::new('/').await;
    let there = message(Some(MID), "s", "m", &[]);
    setup.fake.append(USER, "INBOX", "", DATE, &there);
    let to = setup.open().await;
    let inbox = to.ensure_folder(&path(&["INBOX"])).await.unwrap();
    let ours = mail(Some(MID), "m");
    write(&*to, &inbox, &ours, None).await.unwrap();
    write(&*to, &inbox, &ours, Some(&[])).await.unwrap();
    let _: Vec<_> = to.list_entries(&inbox).try_collect().await.unwrap();
    setup.probe().await.unwrap();
    for line in setup.fake.commands() {
        let line = line.to_uppercase();
        for word in ["SELECT ", "STORE", "EXPUNGE", "MOVE", "RENAME", "CLOSE"] {
            assert!(!line.contains(word), "{line}");
        }
    }
    assert_eq!(setup.sent("DELETE").len(), 1);
    // Reading does not mark anything as read.
    let messages = setup.fake.messages(USER, "INBOX");
    assert!(messages.iter().all(|message| message.flags.is_empty()));
}
