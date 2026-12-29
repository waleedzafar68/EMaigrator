//! Writing mail to Gmail through the shipped factory, against the fake Google.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use emaigrator_connectors::{
    ConnectionSpec, ConnectorFactory as _, Connectors, Credential, Endpoint, Pacer, Rates, Waits,
    gmail::{Call, cost},
};
use emaigrator_core::{
    Account, Attachments, Attempt, AuthMethod, DestEntry, DestId, ErrorClass, ErrorCode, Flags,
    Folder, FolderPath, FolderRole, GraphSettings, IdentityKey, ImapSettings, ItemKind,
    LimitSettings, MailDestination, MailError, MessageMeta, MigrationKey, RawMessage, Side,
    SourceRef, WriteJournal, WriteRequest, Written, explain,
};
use emaigrator_testkit::{FakeGmail, Fault, message};
use futures_util::TryStreamExt as _;
use serde_json::json;
use time::{OffsetDateTime, macros::datetime};
use tokio::time::Instant;

const USER: &str = "user@new.example.com";
const MID: &str = "<m1@example.com>";
/// 1 January 2024, as `message` writes it into the `Date` header.
const DATE: OffsetDateTime = datetime!(2024-01-01 00:00 UTC);
const IMPORT: &str = "POST /messages/import";
const CREATE: &str = "POST /labels";
const MOMENT: Duration = Duration::from_millis(1);

struct Setup {
    google: FakeGmail,
    connectors: Arc<Connectors>,
}

fn path(segments: &[&str]) -> FolderPath {
    FolderPath(segments.iter().map(|&s| s.to_owned()).collect())
}

impl Setup {
    async fn new() -> Self {
        let google = FakeGmail::start(USER).await;
        Self {
            connectors: connectors(&google),
            google,
        }
    }

    fn at(&self) -> Endpoint {
        self.at_address(USER)
    }

    fn at_address(&self, address: &str) -> Endpoint {
        Endpoint {
            spec: ConnectionSpec::Gmail { account: None },
            credential: Credential {
                auth: AuthMethod::GmailServiceAccountDwd,
                secret: self.google.key_file().to_string().into(),
            },
            mailbox: Account::parse(address).unwrap(),
        }
    }

    async fn open(&self) -> Box<dyn MailDestination> {
        self.connectors.destination(&self.at()).await.unwrap()
    }

    /// The requests that begin with this, without what all have in common.
    fn sent(&self, begin: &str) -> Vec<String> {
        let requests = self.google.requests().into_iter();
        let short = requests.map(|line| line.replace("/gmail/v1/users/me", ""));
        short.filter(|line| line.starts_with(begin)).collect()
    }

    fn count(&self) -> usize {
        self.google.messages().len()
    }

    /// The names of the labels that were made, in order.
    fn made(&self) -> Vec<String> {
        let labels = self.google.labels().into_iter();
        labels.map(|(_, name)| name).collect()
    }
}

fn connectors(google: &FakeGmail) -> Arc<Connectors> {
    let limits = LimitSettings {
        gmail_imports_per_second: 1_000_000,
        ..LimitSettings::default()
    };
    let waits = Waits {
        again: [MOMENT; 3],
        last: [MOMENT; 2],
        away: Duration::from_millis(200),
    };
    let (imap, graph) = (ImapSettings::default(), GraphSettings::default());
    Connectors::with_waits(imap, graph, limits, google.urls(), waits).unwrap()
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
        received_at: Some(DATE),
        subject: None,
        flags: Flags {
            seen: true,
            ..Flags::default()
        },
        labels: Vec::new(),
        size: None,
        attachments: Attachments::Unknown,
        kind: ItemKind::Mail,
    };
    let raw = message(id, "s", body, &[]);
    Mail { meta, raw }
}

fn with_labels(mut mail: Mail, labels: &[&str]) -> Mail {
    mail.meta.labels = labels.iter().map(|&label| label.to_owned()).collect();
    mail
}

/// What the ledger keeps of a write.
#[derive(Default)]
struct Journal {
    drafts: Mutex<Vec<DestId>>,
    note: Mutex<Option<String>>,
    /// The note as it was with each draft.
    saved: Mutex<Vec<Option<String>>>,
}

impl Journal {
    fn draft(&self) -> Option<DestId> {
        self.drafts.lock().unwrap().last().cloned()
    }

    fn note(&self) -> Option<String> {
        self.note.lock().unwrap().clone()
    }
}

#[async_trait]
impl WriteJournal for Journal {
    async fn draft_created(&self, id: &DestId) -> Result<(), MailError> {
        self.drafts.lock().unwrap().push(id.clone());
        self.saved.lock().unwrap().push(self.note());
        Ok(())
    }

    fn note(&self, code: ErrorCode) {
        *self.note.lock().unwrap() = Some(code.as_str().to_owned());
    }
}

async fn write(
    to: &dyn MailDestination,
    folder: &Folder,
    mail: &Mail,
    journal: &Journal,
) -> Result<Written, MailError> {
    attempt(to, folder, mail, journal, Attempt::First, &[]).await
}

/// The ledger of a message that was tried when the history of the mailbox was here.
fn tried_at(place: &str) -> Journal {
    let journal = Journal::default();
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let draft = id(&format!("history:{place}:{now}"));
    journal.drafts.lock().unwrap().push(draft);
    journal
}

/// As the runner does it: with the draft that the ledger has.
async fn repeat(
    to: &dyn MailDestination,
    folder: &Folder,
    mail: &Mail,
    journal: &Journal,
    taken: &[DestId],
) -> Result<Written, MailError> {
    let draft = journal.draft();
    attempt(to, folder, mail, journal, Attempt::Repeat { draft }, taken).await
}

async fn attempt(
    to: &dyn MailDestination,
    folder: &Folder,
    mail: &Mail,
    journal: &Journal,
    attempt: Attempt,
    taken: &[DestId],
) -> Result<Written, MailError> {
    let request = WriteRequest {
        meta: &mail.meta,
        raw: RawMessage(mail.raw.clone().into()),
        key: MigrationKey([7; 32]),
        attempt,
        taken,
    };
    to.write(folder, request, journal).await
}

fn id(text: &str) -> DestId {
    DestId(text.to_owned())
}

fn created(written: Written) -> String {
    match written {
        Written::Created(id) => id.0,
        Written::AlreadyThere(id) => panic!("{id:?} was there"),
    }
}

async fn folder(to: &dyn MailDestination, segments: &[&str]) -> Folder {
    to.ensure_folder(&path(segments)).await.unwrap()
}

async fn entries(to: &dyn MailDestination, folder: &Folder) -> Vec<DestEntry> {
    to.list_entries(folder).try_collect().await.unwrap()
}

async fn ids(to: &dyn MailDestination, folder: &Folder) -> BTreeSet<String> {
    let entries = entries(to, folder).await;
    entries.into_iter().map(|entry| entry.id.0).collect()
}

fn set(ids: &[&String]) -> BTreeSet<String> {
    ids.iter().map(|&id| id.clone()).collect()
}

fn parts(error: &MailError) -> (&str, ErrorClass) {
    (error.code.as_str(), error.class)
}

#[tokio::test]
async fn g42_inbox_in_any_letter_case_is_the_label_inbox() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let mut mail = mail(None, "one");
    for name in ["Inbox", "inbox", "INBOX"] {
        let inbox = folder(&*to, &[name]).await;
        assert_eq!((&*inbox.native, inbox.role), ("INBOX", FolderRole::Inbox));
        write(&*to, &inbox, &mail, &Journal::default())
            .await
            .unwrap();
    }
    assert_eq!(setup.google.imports(), [["INBOX"]; 3]);
    mail.meta.flags.seen = false;
    let inbox = folder(&*to, &["Inbox"]).await;
    write(&*to, &inbox, &mail, &Journal::default())
        .await
        .unwrap();
    assert_eq!(setup.google.imports()[3], ["INBOX", "UNREAD"]);
    mail.meta.flags.flagged = true;
    write(&*to, &inbox, &mail, &Journal::default())
        .await
        .unwrap();
    assert_eq!(setup.google.imports()[4], ["INBOX", "STARRED", "UNREAD"]);
    assert!(setup.made().is_empty() && setup.sent("POST /labels").is_empty());
}

#[tokio::test]
async fn g42_special_folders_use_their_own_labels() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let no_label: &[&str] = &[];
    let cases: [(&[&str], &[&str], FolderRole); 8] = [
        (&["Sent Items"], &["SENT"], FolderRole::Sent),
        (&["Deleted Items"], &["TRASH"], FolderRole::Trash),
        (&["Junk Email"], &["SPAM"], FolderRole::Junk),
        (&["Drafts"], &["DRAFT"], FolderRole::Drafts),
        (&["Archive"], no_label, FolderRole::Archive),
        // The names in a Gmail source, and at a Google server that was read by IMAP.
        (&["TRASH"], &["TRASH"], FolderRole::Trash),
        (&["[Gmail]", "Sent Mail"], &["SENT"], FolderRole::Sent),
        (&["Gesendete Elemente"], &["SENT"], FolderRole::Sent),
    ];
    for (n, (from, expected, role)) in cases.into_iter().enumerate() {
        let made = folder(&*to, from).await;
        assert_eq!(
            (made.native.as_str(), made.role),
            (expected.concat().as_str(), role)
        );
        write(&*to, &made, &mail(None, "x"), &Journal::default())
            .await
            .unwrap();
        assert_eq!(setup.google.imports()[n], expected, "{from:?}");
    }
    assert_eq!(setup.made(), [""; 0]);

    let year = folder(&*to, &["Projects", "2026"]).await;
    assert_eq!(setup.made(), ["Projects", "Projects/2026"]);
    assert_eq!(setup.sent("POST /labels").len(), 2);
    // Google shows a label and its mail only as it was told to.
    let shown = |name| json!({ "name": name, "messageListVisibility": "show", "labelListVisibility": "labelShow" });
    assert_eq!(
        setup.google.made_labels(),
        ["Projects", "Projects/2026"].map(shown)
    );
    // Empty, so nobody has to list it.
    assert_eq!(year.count, Some(0));
    let before = setup.google.requests().len();
    let again = folder(&*to, &["Projects", "2026"]).await;
    assert_eq!((again.native, again.count), (year.native.clone(), None));
    assert_eq!(setup.google.requests().len(), before);
    write(&*to, &year, &mail(None, "x"), &Journal::default())
        .await
        .unwrap();
    assert_eq!(setup.google.imports()[8], [year.native]);

    // Below a folder of Google, and two names that only look like one.
    for (from, name) in [
        (&["Inbox", "Projects"][..], "INBOX/Projects"),
        (&["Sent Items", "2024"], "SENT/2024"),
        (&["Outbox"], "Outbox"),
        (&["Work", "Inbox"], "Work/Inbox"),
    ] {
        let made = folder(&*to, from).await;
        let label = (made.native, name.to_owned());
        assert!(setup.google.labels().contains(&label), "{name}");
        assert_eq!(made.role, FolderRole::None);
    }
    assert_eq!(setup.made().len(), 7);
}

/// Google does not tell `projects` from `Projects`, and answers 409.
#[tokio::test]
async fn a_label_that_is_there_in_another_letter_case_is_used() {
    let setup = Setup::new().await;
    setup.google.add_label("Label_1", "projects");
    let to = setup.open().await;
    assert_eq!(folder(&*to, &["Projects"]).await.native, "Label_1");
    assert_eq!(setup.sent(CREATE), [""; 0]);

    // Somebody makes it at the same moment.
    setup.google.before(CREATE, 0, |google| {
        google.add_label("Label_2", "WORK");
    });
    let work = folder(&*to, &["Work"]).await;
    assert_eq!((&*work.native, work.count), ("Label_2", None));
    // The answer was lost.
    setup.google.fault(CREATE, 1, Fault::ApplyThenDrop);
    let lost = to.ensure_folder(&path(&["New"])).await.unwrap_err();
    assert!(matches!(lost.class, ErrorClass::Transient { .. }));
    let new = folder(&*to, &["New"]).await;
    assert_eq!(setup.made(), ["projects", "WORK", "New"]);
    assert_eq!(new.native, setup.google.labels()[2].0);

    setup.google.refuse(CREATE, 400, "invalidArgument");
    let refused = to.ensure_folder(&path(&["Bad"])).await.unwrap_err();
    let expected = ("gmail:400:invalidArgument", ErrorClass::Rejected);
    assert_eq!(parts(&refused), expected);
}

#[tokio::test]
async fn a_label_google_refuses_falls_back() {
    let setup = Setup::new().await;
    for (label, from, name) in [
        ("SENT", "Sent Items", "Sent Mail (imported)"),
        ("DRAFT", "Drafts", "Drafts (imported)"),
    ] {
        setup.google.refuse_label(label);
        let to = setup.open().await;
        let sent = folder(&*to, &[from]).await;
        assert_eq!(sent.native, label);
        let tried = setup.sent("POST /upload").len();
        // The refusal is known after the second message: the first one could be bad itself.
        for (id, sent_so_far) in [
            ("<a@x.example>", 2),
            ("<b@x.example>", 4),
            ("<c@x.example>", 5),
        ] {
            let journal = Journal::default();
            let done = write(&*to, &sent, &mail(Some(id), "one"), &journal).await;
            created(done.unwrap());
            assert_eq!(journal.note().as_deref(), Some("gmail:label-replaced"));
            // The last draft was saved with it, so the note survives a stop.
            assert_eq!(
                *journal.saved.lock().unwrap().last().unwrap(),
                journal.note()
            );
            let imports = setup.sent("POST /upload").len();
            assert_eq!(imports, tried + sent_so_far, "{id}");
        }
        let labels = setup.google.labels();
        let (own, _) = labels.iter().find(|(_, known)| known == name).unwrap();
        let copies = setup.google.messages().into_iter();
        let copies: Vec<_> = copies.filter(|m| m.labels == [own.clone()]).collect();
        assert_eq!(copies.len(), 3);
        // They are the mail of this folder, or a second job would copy them again.
        let copies = copies.into_iter().map(|copy| copy.id).collect();
        assert_eq!(ids(&*to, &sent).await, copies);
        assert_eq!(ids(&*setup.open().await, &sent).await, copies);
    }
}

/// Two rows could get the same copy otherwise, and one message would be missing without a word.
#[tokio::test]
async fn a_message_is_listed_once() {
    let setup = Setup::new().await;
    setup.google.add_label("Label_1", "Sent Mail (imported)");
    let one = message(Some(MID), "s", "one", &[]);
    let both = setup.google.add_message(&["SENT", "Label_1"], 0, &one);
    let to = setup.open().await;
    let sent = folder(&*to, &["Sent"]).await;
    let found = entries(&*to, &sent).await;
    assert_eq!(
        found.into_iter().map(|e| e.id.0).collect::<Vec<_>>(),
        [both]
    );

    let none = setup.google.add_message(&[], 0, &one);
    let twice = format!(r#"{{"messages":[{{"id":"{none}"}},{{"id":"{none}"}}]}}"#);
    let archive = folder(&*to, &["Archive"]).await;
    setup.google.answer("GET /messages", 200, &twice);
    let found = entries(&*to, &archive).await;
    assert_eq!(
        found.into_iter().map(|e| e.id.0).collect::<Vec<_>>(),
        [none]
    );
}

/// A message that Google refuses for itself gets no other label, and says nothing about the next one.
#[tokio::test]
async fn a_refused_message_is_no_refused_label() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let sent = folder(&*to, &["Sent"]).await;
    for _ in 0..2 {
        setup.google.refuse(IMPORT, 400, "invalidArgument");
    }
    let (journal, mail) = (Journal::default(), mail(Some(MID), "one"));
    let refused = write(&*to, &sent, &mail, &journal).await.unwrap_err();
    let expected = ("gmail:400:invalidArgument", ErrorClass::Rejected);
    assert_eq!(parts(&refused), expected);
    created(repeat(&*to, &sent, &mail, &journal, &[]).await.unwrap());
    assert_eq!(setup.google.imports(), [["SENT"]]);
    // Not even when Google takes it with the other label.
    setup.google.refuse(IMPORT, 400, "invalidArgument");
    for (id, expected) in [
        ("<a@x.example>", Some("gmail:label-replaced")),
        ("<b@x.example>", None),
    ] {
        let (mail, journal) = (self::mail(Some(id), "one"), Journal::default());
        created(write(&*to, &sent, &mail, &journal).await.unwrap());
        assert_eq!(journal.note().as_deref(), expected, "{id}");
    }
    assert_eq!(setup.google.imports()[2], ["SENT"]);

    // Anywhere else there is no second try.
    let inbox = folder(&*to, &["Inbox"]).await;
    setup.google.refuse(IMPORT, 400, "invalidArgument");
    let before = setup.sent("POST /upload").len();
    let refused = write(&*to, &inbox, &mail, &journal).await.unwrap_err();
    assert_eq!(parts(&refused), expected);
    assert_eq!(setup.sent("POST /upload").len(), before + 1);
}

/// Google may take a draft only when it has no other label.
#[tokio::test]
async fn a_draft_with_labels_arrives_with_them_beside_the_drafts() {
    let setup = Setup::new().await;
    setup.google.refuse_drafts_with_labels();
    let to = setup.open().await;
    let drafts = folder(&*to, &["Drafts"]).await;
    let labelled = with_labels(mail(Some(MID), "one"), &["blue"]);
    let plain = mail(Some("<m2@example.com>"), "two");
    let mut copies = BTreeSet::new();
    for (mail, names, expected) in [
        (
            labelled,
            &["Drafts (imported)", "blue"][..],
            Some("gmail:label-replaced"),
        ),
        (plain, &["DRAFT"], None),
    ] {
        let journal = Journal::default();
        copies.insert(created(
            write(&*to, &drafts, &mail, &journal).await.unwrap(),
        ));
        assert_eq!(journal.note().as_deref(), expected);
        let labels = setup.google.labels();
        let name = |id: &String| {
            let known = labels.iter().find(|(known, _)| known == id);
            known.map_or(id.clone(), |(_, name)| name.clone())
        };
        let imported = setup.google.imports().pop().unwrap();
        assert_eq!(imported.iter().map(name).collect::<Vec<_>>(), names);
    }
    assert_eq!(ids(&*to, &drafts).await, copies);
}

/// The answer names the labels that the message has got. Google leaves the list out when it is empty.
#[tokio::test]
async fn a_label_that_google_drops_is_noted() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let mut unread = mail(Some(MID), "one");
    unread.meta.flags.seen = false;
    let noted = Some("gmail:label-replaced");
    for (n, labels, expected) in [
        (1, r#","labelIds":["UNREAD","INBOX","IMPORTANT"]"#, None),
        (2, r#","labelIds":["UNREAD"]"#, noted),
        (3, "", noted),
    ] {
        let answer = format!(r#"{{"id":"{n}"{labels}}}"#);
        setup.google.answer(IMPORT, 200, &answer);
        let journal = Journal::default();
        created(write(&*to, &inbox, &unread, &journal).await.unwrap());
        assert_eq!(journal.note().as_deref(), expected, "{labels}");
    }
    let (archive, journal) = (folder(&*to, &["Archive"]).await, Journal::default());
    let plain = mail(Some(MID), "one");
    created(write(&*to, &archive, &plain, &journal).await.unwrap());
    assert_eq!(journal.note(), None);
}

#[tokio::test(start_paused = true)]
async fn o09_four_imports_a_second() {
    let pacer = Pacer::new(Rates::gmail(&LimitSettings::default()));
    let start = Instant::now();
    for _ in 0..240 {
        drop(pacer.acquire(cost(Call::Import), 0).await);
    }
    let took = start.elapsed();
    let expected = Duration::from_secs(58)..Duration::from_secs(61);
    assert!(expected.contains(&took), "{took:?}");
}

#[tokio::test]
async fn an_import_sends_the_bytes_that_were_read_and_keeps_the_date() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    // Bytes that are no text, lines without CR, a boundary, no line end.
    let mut odd = message(Some(MID), "s", "body", &[("a.bin", 5_000)]);
    odd.extend(b"\n.\n\r\n--x--\r\n\0\xff\xfe--");
    let mut mail = mail(Some(MID), "");
    mail.raw.clone_from(&odd);
    let journal = Journal::default();
    let copy = created(write(&*to, &inbox, &mail, &journal).await.unwrap());
    let there = setup.google.messages().remove(0);
    assert!(there.raw == odd);
    assert_eq!(there.id, copy);
    assert_eq!(there.internal_ms, 1_704_067_200_000);
    assert_eq!(journal.note(), None);
    let import = "POST /upload/messages/import?uploadType=multipart&internalDateSource=dateHeader&neverMarkSpam=true";
    assert_eq!(setup.sent("POST /upload"), [import]);
    let scopes = setup.google.scopes().concat();
    assert!(scopes.contains("gmail.insert") && !scopes.contains("gmail.modify"));
}

/// A mail can quote the request of an earlier one, and must not end there.
#[tokio::test]
async fn no_import_uses_the_boundary_of_another_one() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let first = mail(None, "one");
    write(&*to, &inbox, &first, &Journal::default())
        .await
        .unwrap();
    let boundary = setup.google.boundaries().remove(0);
    let quotes = mail(None, &format!("one\r\n--{boundary}--\r\ntwo"));
    let done = write(&*to, &inbox, &quotes, &Journal::default()).await;
    let copy = created(done.unwrap());
    let there = setup.google.messages().into_iter();
    let there = there.filter(|message| message.id == copy);
    assert_eq!(
        there.map(|message| message.raw).collect::<Vec<_>>(),
        [quotes.raw]
    );
}

/// Gmail shows the time of the `Date` header.
#[tokio::test]
async fn mail_new_16_a_date_that_changes_is_noted() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let received = Some(datetime!(2026-05-01 09:30 UTC));
    let noted = Some("gmail:date-from-header");
    for (date, received_at, expected) in [
        ("Fri, 1 May 2026 08:30:00 +0000", received, None),
        // A day apart is a slow way, one second more is not.
        ("Thu, 30 Apr 2026 09:30:00 +0000", received, None),
        ("Thu, 30 Apr 2026 09:29:59 +0000", received, noted),
        ("Sat, 2 May 2026 09:30:01 +0000", received, noted),
        ("Wed, 29 Apr 2026 08:00:00 +0000", received, noted),
        ("yesterday", received, noted),
        ("", received, noted),
        // Nobody knows another date than this one.
        ("Wed, 29 Apr 2026 08:00:00 +0000", None, None),
    ] {
        let mut mail = mail(None, "x");
        mail.meta.received_at = received_at;
        let text = String::from_utf8(mail.raw).unwrap();
        let line = "Date: Mon, 1 Jan 2024 00:00:00 +0000\r\n";
        let new = match date {
            "" => String::new(),
            date => format!("Date: {date}\r\n"),
        };
        assert!(text.contains(line));
        mail.raw = text.replace(line, &new).into_bytes();
        let journal = Journal::default();
        write(&*to, &inbox, &mail, &journal).await.unwrap();
        assert_eq!(journal.note().as_deref(), expected, "{date}");
    }
}

#[tokio::test]
async fn gmail_repeat_after_a_lost_answer_writes_once() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let (mail, journal) = (mail(Some(MID), "one"), Journal::default());
    setup.google.fault(IMPORT, 1, Fault::ApplyThenDrop);
    let lost = write(&*to, &inbox, &mail, &journal).await.unwrap_err();
    assert!(matches!(lost.class, ErrorClass::Transient { .. }));
    let there = id(&setup.google.messages()[0].id);
    let again = repeat(&*to, &inbox, &mail, &journal, &[]).await.unwrap();
    assert_eq!(again, Written::AlreadyThere(there));
    assert_eq!(setup.count(), 1);
}

/// The search of Google can miss a message for some time, so the changes since the first try are read too. Each of
/// the two ways finds the copy alone.
#[tokio::test]
async fn a_lost_answer_is_found_without_the_search_and_without_the_history() {
    // What does not work, and where the person has put the copy meanwhile.
    for (late, forgotten, moved) in [
        (false, false, None),
        (true, false, None),
        (false, true, None),
        (true, false, Some(&["Label_1"][..])),
        (false, false, Some(&["TRASH"])),
        (true, false, Some(&[])),
    ] {
        let setup = Setup::new().await;
        setup.google.add_label("Label_1", "Other");
        // Of the person, and older than ours.
        let old = setup
            .google
            .add_message(&["INBOX"], 0, &message(Some(MID), "s", "old", &[]));
        let to = setup.open().await;
        let inbox = folder(&*to, &["Inbox"]).await;
        let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
        if late {
            setup.google.delay_search();
        }
        setup.google.fault(IMPORT, 1, Fault::ApplyThenDrop);
        write(&*to, &inbox, &ours, &journal).await.unwrap_err();
        let is_ours = |m: &emaigrator_testkit::GmailMessage| m.raw == ours.raw;
        let copy = setup
            .google
            .messages()
            .into_iter()
            .find(is_ours)
            .unwrap()
            .id;
        // Mail that came later.
        setup.google.add_message(
            &["INBOX"],
            0,
            &message(Some("<z@x.example>"), "s", "z", &[]),
        );
        if let Some(labels) = moved {
            setup.google.set_labels(&copy, labels);
        }
        if forgotten {
            setup.google.forget_history();
        }
        // After a stop of the program only the ledger knows the first try.
        drop(to);
        let to = setup.open().await;
        let again = repeat(&*to, &inbox, &ours, &journal, &[id(&old)]).await;
        assert_eq!(
            again.unwrap(),
            Written::AlreadyThere(id(&copy)),
            "{late} {forgotten} {moved:?}"
        );
        assert_eq!(setup.count(), 3);
    }
}

/// An import that never reached Google is sent again, whatever the search and the history say.
#[tokio::test]
async fn what_never_arrived_is_written_again() {
    for (late, forgotten) in [(false, false), (true, false), (false, true), (true, true)] {
        let setup = Setup::new().await;
        let to = setup.open().await;
        let inbox = folder(&*to, &["Inbox"]).await;
        let old = setup
            .google
            .add_message(&["INBOX"], 0, &message(Some(MID), "s", "old", &[]));
        let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
        if late {
            setup.google.delay_search();
        }
        setup.google.fault(IMPORT, 2, Fault::DropConnection);
        write(&*to, &inbox, &ours, &journal).await.unwrap_err();
        // The copy of another message with this Message-ID, which came after our first try.
        let other = setup
            .google
            .add_message(&["INBOX"], 0, &message(Some(MID), "s", "other", &[]));
        if forgotten {
            setup.google.forget_history();
        }
        let taken = [id(&old), id(&other)];
        repeat(&*to, &inbox, &ours, &journal, &taken)
            .await
            .unwrap_err();
        let first = history_of(&journal.drafts.lock().unwrap()[0]);
        let last = history_of(&journal.draft().unwrap());
        // The first place stays, because the second try can come late too.
        assert_eq!(first == last, !forgotten);
        created(repeat(&*to, &inbox, &ours, &journal, &taken).await.unwrap());
        assert_eq!(setup.count(), 3);
    }
}

/// Google refused the last try, so nothing of ours is there, and mail of somebody else that comes later is not ours.
#[tokio::test]
async fn after_a_refusal_no_later_mail_counts_as_the_copy() {
    // Whether an earlier try got no answer. Sent mail is refused with the label of Google, and then with the one in its place.
    for (from, lost) in [("Inbox", false), ("Inbox", true), ("Sent Items", false)] {
        let setup = Setup::new().await;
        setup.google.add_label("Label_1", "Other");
        let to = setup.open().await;
        let inbox = folder(&*to, &[from]).await;
        let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
        if lost {
            setup.google.fault(IMPORT, 1, Fault::DropConnection);
            write(&*to, &inbox, &ours, &journal).await.unwrap_err();
        }
        let refusals = if from == "Inbox" { 1 } else { 2 };
        for _ in 0..refusals {
            setup.google.refuse(IMPORT, 400, "invalidArgument");
        }
        let refused = repeat(&*to, &inbox, &ours, &journal, &[]).await;
        assert_eq!(refused.unwrap_err().class, ErrorClass::Rejected);
        let theirs = message(Some(MID), "s", "theirs", &[]);
        setup.google.add_message(&["Label_1"], 0, &theirs);
        setup.google.fault(IMPORT, 1, Fault::ApplyThenDrop);
        repeat(&*to, &inbox, &ours, &journal, &[])
            .await
            .unwrap_err();
        // Nobody asks what came meanwhile. The new try has a place in the history of its own.
        assert_eq!(setup.sent("GET /history").len(), usize::from(lost));
        let copy = id(&setup.google.messages()[0].id);
        setup.google.set_labels(&copy.0, &["Label_1"]);
        let again = repeat(&*to, &inbox, &ours, &journal, &[]).await;
        assert_eq!(again.unwrap(), Written::AlreadyThere(copy), "{from} {lost}");
        assert_eq!(setup.count(), 2);
    }
}

/// Google's page about the import does not name 409. It says nothing about the message.
#[tokio::test]
async fn a_conflict_at_an_import_passes() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
    setup.google.refuse(IMPORT, 409, "aborted");
    let conflict = write(&*to, &inbox, &ours, &journal).await.unwrap_err();
    let passes = ErrorClass::Transient { retry_after: None };
    assert_eq!(parts(&conflict), ("gmail:409:aborted", passes));
    created(repeat(&*to, &inbox, &ours, &journal, &[]).await.unwrap());
}

/// A place that Google does not take, for whatever reason, must not hold back the message in each run.
#[tokio::test]
async fn a_history_that_google_refuses_is_not_known() {
    for (status, reason) in [
        (400, "invalidArgument"),
        (404, "notFound"),
        (412, "conditionNotMet"),
    ] {
        let setup = Setup::new().await;
        let to = setup.open().await;
        let inbox = folder(&*to, &["Inbox"]).await;
        let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
        setup.google.fault(IMPORT, 1, Fault::DropConnection);
        write(&*to, &inbox, &ours, &journal).await.unwrap_err();
        // A fault that passes says nothing about the place.
        setup.google.fault("GET /history", 1, Fault::Status(500));
        let lost = repeat(&*to, &inbox, &ours, &journal, &[]).await;
        assert_eq!(lost.unwrap_err().code.as_str(), "gmail:500:backendError");
        setup.google.refuse("GET /history", status, reason);
        let again = repeat(&*to, &inbox, &ours, &journal, &[]).await;
        created(again.unwrap());
        assert_eq!(setup.count(), 1);
    }
}

/// A hit that Google does not give for a moment can be the copy.
#[tokio::test]
async fn a_hit_that_cannot_be_read_ends_the_try() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
    setup.google.fault(IMPORT, 1, Fault::ApplyThenDrop);
    write(&*to, &inbox, &ours, &journal).await.unwrap_err();
    setup.google.fault("GET /messages/*", 2, Fault::Status(500));
    for _ in 0..2 {
        let lost = repeat(&*to, &inbox, &ours, &journal, &[]).await;
        assert_eq!(lost.unwrap_err().code.as_str(), "gmail:500:backendError");
    }
    let again = repeat(&*to, &inbox, &ours, &journal, &[]).await;
    let there = id(&setup.google.messages()[0].id);
    assert_eq!(again.unwrap(), Written::AlreadyThere(there));
    assert_eq!(setup.count(), 1);
}

/// The search is late for up to ten minutes. It never finds an id with a space, so there the history always counts.
#[tokio::test]
async fn the_history_is_read_for_as_long_as_the_search_can_miss_the_copy() {
    for (message_id, minutes) in [(MID, 9), ("<a b@example.com>", 11)] {
        let setup = Setup::new().await;
        let to = setup.open().await;
        let inbox = folder(&*to, &["Inbox"]).await;
        let (ours, journal) = (mail(Some(message_id), "ours"), Journal::default());
        setup.google.delay_search();
        setup.google.fault(IMPORT, 1, Fault::ApplyThenDrop);
        write(&*to, &inbox, &ours, &journal).await.unwrap_err();
        wait(&journal, minutes);
        let again = repeat(&*to, &inbox, &ours, &journal, &[]).await;
        let there = id(&setup.google.messages()[0].id);
        assert_eq!(again.unwrap(), Written::AlreadyThere(there), "{message_id}");
        assert_eq!(setup.count(), 1);
    }
}

/// The search and the message itself say where the copy is, so a list that is late makes no second one.
#[tokio::test]
async fn a_copy_that_its_folder_does_not_show_yet_is_found() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
    setup.google.delay_lists();
    let copy = created(write(&*to, &inbox, &ours, &journal).await.unwrap());
    assert_eq!(ids(&*to, &inbox).await, set(&[]));
    drop(to);
    let to = setup.open().await;
    let again = repeat(&*to, &inbox, &ours, &journal, &[]).await;
    assert_eq!(again.unwrap(), Written::AlreadyThere(id(&copy)));
    setup.google.catch_up();
    assert_eq!(ids(&*to, &inbox).await, set(&[&copy]));
}

/// The program goes on this many minutes after its last try.
fn wait(journal: &Journal, minutes: i64) {
    let place = history_of(&journal.draft().unwrap());
    let then = OffsetDateTime::now_utc().unix_timestamp() - minutes * 60;
    let draft = id(&format!("history:{place}:{then}"));
    journal.drafts.lock().unwrap().push(draft);
}

fn history_of(draft: &DestId) -> String {
    let mut parts = draft.0.split(':');
    assert_eq!(parts.next(), Some("history"));
    parts.next().unwrap().to_owned()
}

/// The two ways cost little: no message is read that the program has written itself, and after ten minutes the
/// search is not late any more.
#[tokio::test]
async fn a_repeat_reads_only_what_can_be_its_copy() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
    setup.google.fault(IMPORT, 1, Fault::DropConnection);
    write(&*to, &inbox, &ours, &journal).await.unwrap_err();
    for n in 0..5 {
        let other = mail(Some(&format!("<{n}@x.example>")), "other");
        created(
            write(&*to, &inbox, &other, &Journal::default())
                .await
                .unwrap(),
        );
    }
    setup.google.fault(IMPORT, 1, Fault::DropConnection);
    repeat(&*to, &inbox, &ours, &journal, &[])
        .await
        .unwrap_err();
    assert_eq!(setup.sent("GET /history").len(), 1);
    assert_eq!(setup.sent("GET /messages/"), [""; 0]);

    wait(&journal, 11);
    created(repeat(&*to, &inbox, &ours, &journal, &[]).await.unwrap());
    assert_eq!(setup.sent("GET /history").len(), 1);
    assert_eq!(setup.count(), 6);
}

/// Another migration can write into this mailbox at the same time. Nobody has moved the message that it put elsewhere.
#[tokio::test]
async fn a_copy_that_another_migration_writes_elsewhere_is_not_ours() {
    let setup = Setup::new().await;
    let (to, other) = (setup.open().await, setup.open().await);
    let inbox = folder(&*to, &["Inbox"]).await;
    let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
    setup.google.fault(IMPORT, 1, Fault::DropConnection);
    write(&*to, &inbox, &ours, &journal).await.unwrap_err();
    let work = folder(&*other, &["Work"]).await;
    let theirs = mail(Some(MID), "theirs");
    let theirs = write(&*other, &work, &theirs, &Journal::default()).await;
    let theirs = created(theirs.unwrap());
    let again = repeat(&*to, &inbox, &ours, &journal, &[]).await;
    assert_ne!(created(again.unwrap()), theirs);
    assert_eq!(setup.count(), 2);
}

/// The answer of the import with the other label is lost. The next run finds the copy there, and says so.
#[tokio::test]
async fn a_copy_that_is_found_under_the_other_label_has_the_note() {
    let setup = Setup::new().await;
    setup.google.refuse_label("SENT");
    let to = setup.open().await;
    let sent = folder(&*to, &["Sent"]).await;
    let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
    // The first import, with `SENT`, is refused.
    let as_ever = Fault::Delay(Duration::ZERO);
    setup.google.fault(IMPORT, 1, as_ever);
    setup.google.fault(IMPORT, 1, Fault::ApplyThenDrop);
    write(&*to, &sent, &ours, &journal).await.unwrap_err();
    let next = Journal {
        drafts: Mutex::new(vec![journal.draft().unwrap()]),
        ..Journal::default()
    };
    let again = repeat(&*to, &sent, &ours, &next, &[]).await.unwrap();
    let there = id(&setup.google.messages()[0].id);
    assert_eq!(again, Written::AlreadyThere(there));
    assert_eq!(next.note().as_deref(), Some("gmail:label-replaced"));
    assert_eq!(setup.count(), 1);
}

/// The history of a busy mailbox has more than one page.
#[tokio::test]
async fn a_moved_copy_is_found_on_a_later_page_of_the_history() {
    let setup = Setup::new().await;
    setup.google.add_label("Label_1", "Other");
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
    setup.google.fault(IMPORT, 1, Fault::DropConnection);
    write(&*to, &inbox, &ours, &journal).await.unwrap_err();
    let new = message(Some("<z@x.example>"), "s", "z", &[]);
    for _ in 0..500 {
        setup.google.add_message(&["INBOX"], 0, &new);
    }
    // The import came late, and the person has moved it.
    let copy = setup.google.add_message(&["Label_1"], 0, &ours.raw);
    wait(&journal, 11);
    let again = repeat(&*to, &inbox, &ours, &journal, &[]).await;
    assert_eq!(again.unwrap(), Written::AlreadyThere(id(&copy)));
    assert_eq!(setup.sent("GET /history").len(), 2);
}

/// A large message can be on its way for longer than the search is late, so the time counts from the end of the try.
#[tokio::test]
async fn the_time_of_a_try_is_that_of_its_end() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let (ours, journal) = (mail(Some(MID), "ours"), Journal::default());
    let slow = |_: &FakeGmail| std::thread::sleep(Duration::from_millis(1_100));
    setup.google.before(IMPORT, 0, slow);
    setup.google.fault(IMPORT, 1, Fault::ApplyThenDrop);
    write(&*to, &inbox, &ours, &journal).await.unwrap_err();
    let time = |draft: &DestId| -> i64 { draft.0.rsplit(':').next().unwrap().parse().unwrap() };
    let drafts = journal.drafts.lock().unwrap();
    let (first, last) = (drafts.first().unwrap(), drafts.last().unwrap());
    assert!(time(first) < time(last), "{first:?} {last:?}");
    assert_eq!(history_of(first), history_of(last));
}

#[tokio::test]
async fn gmail_a_copy_that_another_row_holds_is_not_ours() {
    for is_taken in [false, true] {
        let setup = Setup::new().await;
        let there = message(Some(MID), "s", "one", &[]);
        let there = id(&setup.google.add_message(&["INBOX"], 0, &there));
        let to = setup.open().await;
        let inbox = folder(&*to, &["Inbox"]).await;
        let taken = if is_taken {
            vec![there.clone()]
        } else {
            vec![]
        };
        let second = mail(Some(MID), "two");
        let done = repeat(&*to, &inbox, &second, &tried_at("1"), &taken).await;
        if is_taken {
            assert_ne!(created(done.unwrap()), there.0);
        } else {
            assert_eq!(done.unwrap(), Written::AlreadyThere(there));
        }
        let new = usize::from(is_taken);
        assert_eq!(setup.count(), 1 + new);
        assert_eq!(setup.google.imports().len(), new);
    }
}

/// The ledger counts a try from its beginning, and a place is saved right before the import. Without one nothing was sent.
#[tokio::test]
async fn a_repeat_of_what_was_never_sent_takes_no_copy() {
    let setup = Setup::new().await;
    let one = message(Some(MID), "s", "one", &[]);
    setup.google.add_message(&["INBOX"], 0, &one);
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let (two, journal) = (mail(Some(MID), "two"), Journal::default());
    setup.google.fault("GET /profile", 1, Fault::Status(503));
    write(&*to, &inbox, &two, &journal).await.unwrap_err();
    assert_eq!(journal.draft(), None);
    created(repeat(&*to, &inbox, &two, &journal, &[]).await.unwrap());
    assert_eq!(setup.count(), 2);
}

/// It can be the copy of another message for which all answers were lost.
#[tokio::test]
async fn a_copy_from_before_our_first_try_is_not_ours() {
    for has_arrived in [false, true] {
        let setup = Setup::new().await;
        let one = message(Some(MID), "s", "one", &[]);
        let one = id(&setup.google.add_message(&["INBOX"], 0, &one));
        let to = setup.open().await;
        let inbox = folder(&*to, &["Inbox"]).await;
        let (two, journal) = (mail(Some(MID), "two"), Journal::default());
        let fault = if has_arrived {
            Fault::ApplyThenDrop
        } else {
            Fault::DropConnection
        };
        setup.google.fault(IMPORT, 1, fault);
        write(&*to, &inbox, &two, &journal).await.unwrap_err();
        let done = repeat(&*to, &inbox, &two, &journal, &[]).await.unwrap();
        assert_ne!(done, Written::AlreadyThere(one));
        assert_eq!(matches!(done, Written::AlreadyThere(_)), has_arrived);
        assert_eq!(setup.count(), 2);
    }
}

/// Another folder can have another message with the same Message-ID.
#[tokio::test]
async fn a_copy_in_another_folder_is_not_ours() {
    let setup = Setup::new().await;
    setup.google.add_label("Label_1", "Work");
    let to = setup.open().await;
    let one = message(Some(MID), "s", "one", &[]);
    for (from, labels, is_there) in [
        (&["Inbox"][..], &["Label_1"][..], false),
        (&["Work"], &["Label_1"], true),
        (&["Work"], &["INBOX"], false),
        (&["Archive"], &[], true),
        (
            &["Archive"],
            &["UNREAD", "STARRED", "CATEGORY_UPDATES", "IMPORTANT"],
            true,
        ),
        (&["Archive"], &["Label_1"], false),
        (&["Archive"], &["SENT"], false),
        // The person threw it away before our first try.
        (&["Work"], &["Label_1", "TRASH"], false),
        (&["Trash"], &["Label_1", "TRASH"], true),
    ] {
        let there = setup.google.add_message(labels, 0, &one);
        let to_folder = folder(&*to, from).await;
        // Then only the folder tells whose copy it is.
        setup.google.forget_history();
        let (two, journal) = (mail(Some(MID), "two"), tried_at("1"));
        let done = repeat(&*to, &to_folder, &two, &journal, &[]).await;
        let done = done.unwrap();
        let is_found = done == Written::AlreadyThere(id(&there));
        assert_eq!(is_found, is_there, "{from:?} {labels:?}");
        for message in setup.google.messages() {
            setup.google.remove_message(&message.id);
        }
    }
}

/// Without a Message-ID nothing can be found again (R-25), so nobody asks.
#[tokio::test]
async fn a_message_without_an_id_is_written_without_a_look() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let (ours, journal) = (mail(None, "one"), Journal::default());
    let before = setup.google.requests().len();
    created(write(&*to, &inbox, &ours, &journal).await.unwrap());
    created(repeat(&*to, &inbox, &ours, &journal, &[]).await.unwrap());
    assert_eq!(setup.google.requests().len(), before + 2);
    assert_eq!(journal.draft(), None);
}

/// Of the person, or of an old conversation: `gmail:label-replaced` says that a label is missing.
#[tokio::test]
async fn the_labels_of_a_message_come_with_it() {
    let setup = Setup::new().await;
    setup.google.add_label("Label_1", "blue");
    let to = setup.open().await;
    let work = folder(&*to, &["Work"]).await;
    let names = ["Work", "Blue", "a/b", "$Forwarded", "\\Seen", " / "];
    let ours = with_labels(mail(Some(MID), "one"), &names);
    let journal = Journal::default();
    write(&*to, &work, &ours, &journal).await.unwrap();
    assert_eq!(setup.made(), ["blue", "Work", "a", "a/b"]);
    let of = |name: &str| {
        let labels = setup.google.labels();
        labels.iter().find(|(_, n)| n == name).unwrap().0.clone()
    };
    assert_eq!(
        setup.google.imports()[0],
        [of("Work"), of("blue"), of("a/b")]
    );
    assert_eq!(journal.note(), None);

    // One that Google does not take costs one request, not one for each message.
    let ours = with_labels(mail(None, "two"), &["Important", "blue"]);
    let before = setup.sent(CREATE).len();
    for _ in 0..3 {
        let journal = Journal::default();
        write(&*to, &work, &ours, &journal).await.unwrap();
        assert_eq!(journal.note().as_deref(), Some("gmail:label-replaced"));
    }
    assert_eq!(setup.sent(CREATE).len(), before + 1);
    assert_eq!(setup.google.imports()[3], [of("Work"), of("blue")]);
    // A fault that passes is no refusal.
    setup.google.fault(CREATE, 1, Fault::Status(503));
    let ours = with_labels(mail(None, "three"), &["green"]);
    let lost = write(&*to, &work, &ours, &Journal::default()).await;
    assert!(matches!(
        lost.unwrap_err().class,
        ErrorClass::Transient { .. }
    ));
    write(&*to, &work, &ours, &Journal::default())
        .await
        .unwrap();
    assert_eq!(setup.google.imports()[4], [of("Work"), of("green")]);
}

/// The person deletes a label while the program works.
#[tokio::test]
async fn a_label_that_is_deleted_meanwhile_is_made_again() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let work = folder(&*to, &["Work"]).await;
    let ours = with_labels(mail(Some(MID), "one"), &["blue"]);
    write(&*to, &work, &ours, &Journal::default())
        .await
        .unwrap();
    for (label, _) in setup.google.labels() {
        setup.google.remove_label(&label);
    }
    let journal = Journal::default();
    let ours = with_labels(mail(Some("<m2@example.com>"), "two"), &["blue"]);
    created(write(&*to, &work, &ours, &journal).await.unwrap());
    assert_eq!(setup.made(), ["Work", "blue"]);
    let made: Vec<_> = setup
        .google
        .labels()
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(setup.google.imports()[1], made);
    assert_eq!(journal.note(), None);
    // The old folder is not there any more. That is no empty folder, or all its mail would be copied again.
    let error = to
        .list_entries(&work)
        .try_collect::<Vec<_>>()
        .await
        .unwrap_err();
    let gone = ("gmail:label-not-found", ErrorClass::Unavailable);
    assert_eq!(parts(&error), gone);
}

#[tokio::test]
async fn gmail_archive_holds_what_has_no_label() {
    let setup = Setup::new().await;
    setup.google.add_label("Label_1", "blue");
    let one = |n: u8| message(Some(&format!("<{n}@x.example>")), "s", "x", &[]);
    let none = setup.google.add_message(&[], 0, &one(1));
    for (n, labels) in [(2, ["Label_1"]), (3, ["INBOX"]), (4, ["TRASH"])] {
        setup.google.add_message(&labels, 0, &one(n));
    }
    let to = setup.open().await;
    let archive = folder(&*to, &["Archive"]).await;
    assert_eq!(ids(&*to, &archive).await, set(&[&none]));
    let marks = ["UNREAD", "STARRED", "IMPORTANT", "CATEGORY_SOCIAL"];
    let marked = setup.google.add_message(&marks, 0, &one(5));
    assert_eq!(ids(&*to, &archive).await, set(&[&none, &marked]));
    // The person makes a label meanwhile.
    setup.google.add_label("Label_2", "green");
    setup.google.add_message(&["Label_2"], 0, &one(6));
    assert_eq!(ids(&*to, &archive).await, set(&[&none, &marked]));
}

/// The mail of a label that Google does not list would stand in `Archive`.
#[tokio::test]
async fn a_list_of_a_label_that_fails_is_no_empty_one() {
    let setup = Setup::new().await;
    setup.google.add_label("Label_1", "blue");
    let one = message(Some(MID), "s", "x", &[]);
    setup.google.add_message(&["Label_1"], 0, &one);
    let to = setup.open().await;
    for (status, class) in [
        (400, ErrorClass::Rejected),
        (500, ErrorClass::Transient { retry_after: None }),
    ] {
        for name in ["blue", "Archive"] {
            let of = folder(&*to, &[name]).await;
            for list in [to.list_entries(&of), to.list_ids(&of)] {
                let fault = Fault::Status(status);
                setup
                    .google
                    .fault("GET /messages?labelIds=Label_1", 100, fault);
                let listed = list.try_collect::<Vec<_>>().await;
                assert_eq!(listed.unwrap_err().class, class, "{name}");
                setup.google.heal();
            }
        }
    }
}

/// A message of the archive with labels of its own gets the label `Archive` too, or nobody could tell that it
/// belongs there, and a second job would copy it again.
#[tokio::test]
async fn an_archived_message_with_labels_is_found_in_the_archive() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let archive = folder(&*to, &["Archive"]).await;
    let ours = with_labels(mail(Some(MID), "one"), &["blue"]);
    let journal = Journal::default();
    let copy = created(write(&*to, &archive, &ours, &journal).await.unwrap());
    assert_eq!(setup.made(), ["blue", "Archive"]);
    let plain = mail(Some("<m2@example.com>"), "two");
    let plain = created(write(&*to, &archive, &plain, &journal).await.unwrap());
    assert_eq!(setup.google.imports()[1], [""; 0]);
    for to in [to, setup.open().await] {
        assert_eq!(ids(&*to, &archive).await, set(&[&copy, &plain]));
        // The label is no second folder.
        let folders = to.list_folders().await.unwrap();
        let names = folders.iter().map(|folder| folder.path.to_string());
        let expected = ["TRASH", "SPAM", "DRAFT", "SENT", "INBOX", "blue", "Archive"];
        assert_eq!(names.collect::<Vec<_>>(), expected);
    }
    let to = setup.open().await;
    let again = repeat(&*to, &archive, &ours, &tried_at("1"), &[]).await;
    assert_eq!(again.unwrap(), Written::AlreadyThere(id(&copy)));
    // Without that label it gets none, and the page says so.
    setup.google.remove_label(&setup.google.labels()[1].0);
    let to = setup.open().await;
    setup.google.refuse(CREATE, 400, "invalidArgument");
    let ours = with_labels(mail(Some("<m3@example.com>"), "one"), &["blue"]);
    let journal = Journal::default();
    let bare = created(write(&*to, &archive, &ours, &journal).await.unwrap());
    assert_eq!(setup.google.imports()[2], [""; 0]);
    assert_eq!(journal.note().as_deref(), Some("gmail:label-replaced"));
    assert!(ids(&*to, &archive).await.contains(&bare));
}

#[tokio::test]
async fn a_listing_reads_only_what_this_session_does_not_know() {
    let setup = Setup::new().await;
    let one = |n: usize| message(Some(&format!("<{n}@x.example>")), "s", "x", &[]);
    let old: Vec<_> = (0..12)
        .map(|n| setup.google.add_message(&["INBOX"], 0, &one(n)))
        .collect();
    setup
        .google
        .add_message(&["INBOX"], 0, &message(None, "s", "x", &[]));
    // In the bin it is not in its folder any more, whatever label it still has.
    setup.google.add_message(&["INBOX", "TRASH"], 0, &one(99));
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let listed: Vec<_> = to.list_ids(&inbox).try_collect().await.unwrap();
    assert_eq!(listed.len(), 13);
    assert!(
        old.iter()
            .all(|id| listed.iter().any(|entry| entry.id.0 == *id))
    );
    assert_eq!(setup.sent("GET /messages/").len(), 0);
    let mine = mail(Some(MID), "mine");
    let new = created(
        write(&*to, &inbox, &mine, &Journal::default())
            .await
            .unwrap(),
    );
    let found = entries(&*to, &inbox).await;
    assert_eq!(found.len(), 14);
    for (n, id) in old.iter().enumerate() {
        let entry = found.iter().find(|entry| entry.id.0 == *id).unwrap();
        let message_id = entry
            .message_id
            .as_deref()
            .map(IdentityKey::from_message_id);
        let expected = IdentityKey::from_message_id(&format!("<{n}@x.example>"));
        assert_eq!(message_id, Some(expected));
        // Gmail shows the date of the header, and that is not when it was received.
        assert_eq!((entry.received_at, &entry.key), (None, &None));
        assert_eq!(entry.attachments, Attachments::Unknown);
    }
    assert_eq!(
        found
            .iter()
            .filter(|entry| entry.message_id.is_none())
            .count(),
        1
    );
    assert_eq!(setup.sent("GET /messages/").len(), 13);
    assert!(!setup.sent("GET /messages/").concat().contains(&new));
    // A check opens the mailbox once more.
    let second = setup.open().await;
    assert_eq!(entries(&*second, &inbox).await, found);
    assert_eq!(setup.sent("GET /messages/").len(), 13);
    // Without a session that is open, nothing is known.
    drop((to, second));
    assert_eq!(entries(&*setup.open().await, &inbox).await, found);
    assert_eq!(setup.sent("GET /messages/").len(), 27);
}

/// What is known of one mailbox says nothing about another one.
#[tokio::test]
async fn two_mailboxes_share_nothing_that_was_read() {
    const OTHER: &str = "other@new.example.com";
    let setup = Setup::new().await;
    setup.google.add_address(OTHER);
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let mine = mail(Some(MID), "mine");
    write(&*to, &inbox, &mine, &Journal::default())
        .await
        .unwrap();
    for (address, reads) in [(USER, 0), (OTHER, 1)] {
        let at = setup.at_address(address);
        let to = setup.connectors.destination(&at).await.unwrap();
        assert_eq!(entries(&*to, &inbox).await.len(), 1);
        assert_eq!(setup.sent("GET /messages/").len(), reads, "{address}");
    }
}

/// One message that Google cannot give must not hold back all the others, and a break must not look like one.
#[tokio::test]
async fn one_unreadable_message_does_not_end_the_listing() {
    let setup = Setup::new().await;
    let one = |n: usize| message(Some(&format!("<{n}@x.example>")), "s", "x", &[]);
    let ids: Vec<_> = (0..3)
        .map(|n| {
            setup
                .google
                .add_message(&["INBOX"], n, &one(usize::try_from(n).unwrap()))
        })
        .collect();
    let bad = format!("GET /messages/{}", ids[1]);
    setup.google.fault(&bad, 100, Fault::Status(500));
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let found = entries(&*to, &inbox).await;
    assert_eq!(found.len(), 3);
    for entry in found {
        assert_eq!(entry.message_id.is_none(), entry.id.0 == ids[1]);
    }
    setup.google.heal();
    drop(to);
    let to = setup.open().await;
    setup
        .google
        .fault("GET /messages/*", 1_000, Fault::Status(500));
    let error = to
        .list_entries(&inbox)
        .try_collect::<Vec<_>>()
        .await
        .unwrap_err();
    assert_eq!(
        parts(&error),
        ("gmail:500:backendError", ErrorClass::Unavailable)
    );
    // One that was deleted since the ids were read is no entry.
    setup.google.heal();
    let gone = ids[2].clone();
    setup.google.before("GET /messages/*", 0, move |google| {
        google.remove_message(&gone);
    });
    assert_eq!(entries(&*to, &inbox).await.len(), 2);
}

/// Nobody knows its Message-ID, and that is not the same as none.
#[tokio::test]
async fn a_message_that_was_unreadable_once_is_read_again() {
    let setup = Setup::new().await;
    let ours = mail(Some(MID), "ours");
    let there = setup.google.add_message(&["INBOX"], 0, &ours.raw);
    let other = message(Some("<z@x.example>"), "s", "z", &[]);
    setup.google.add_message(&["INBOX"], 0, &other);
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let bad = format!("GET /messages/{there}");
    setup.google.fault(&bad, 100, Fault::Status(500));
    let nameless = |found: Vec<DestEntry>| found.iter().filter(|e| e.message_id.is_none()).count();
    assert_eq!(nameless(entries(&*to, &inbox).await), 1);
    setup.google.heal();
    let again = repeat(&*to, &inbox, &ours, &tried_at("1"), &[]).await;
    assert_eq!(again.unwrap(), Written::AlreadyThere(id(&there)));
    assert_eq!(nameless(entries(&*to, &inbox).await), 0);
}

#[tokio::test]
async fn a_message_that_is_too_large_is_not_sent() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let mut mail = mail(None, "x");
    mail.raw.resize(157_286_401, b'x');
    let before = setup.google.requests().len();
    let refused = write(&*to, &inbox, &mail, &Journal::default())
        .await
        .unwrap_err();
    assert_eq!(parts(&refused), ("gmail:too-large", ErrorClass::Rejected));
    assert_eq!(setup.google.requests().len(), before);
    // Google can have a smaller limit of its own.
    mail.raw.truncate(10_000);
    setup.google.refuse(IMPORT, 413, "uploadTooLarge");
    let refused = write(&*to, &inbox, &mail, &Journal::default())
        .await
        .unwrap_err();
    assert_eq!(
        parts(&refused),
        ("gmail:413:uploadTooLarge", ErrorClass::Rejected)
    );
}

/// When Google gives the id of the copy of another message, one of the two is missing.
#[tokio::test]
async fn two_messages_that_become_one_are_not_two_copies() {
    let setup = Setup::new().await;
    setup.google.merge_imports();
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let (one, two) = (mail(Some(MID), "one"), mail(Some(MID), "two"));
    let (journal, other) = (Journal::default(), Journal::default());
    let expected = ("engine:same-message-id", ErrorClass::Rejected);
    let there = id(&created(write(&*to, &inbox, &one, &journal).await.unwrap()));
    let merged = write(&*to, &inbox, &two, &other).await;
    assert_eq!(parts(&merged.unwrap_err()), expected);
    // After a stop only the ledger knows the copy, or the repeat that has found it.
    drop(to);
    let to = setup.open().await;
    let taken = [there.clone()];
    let merged = repeat(&*to, &inbox, &two, &other, &taken).await;
    assert_eq!(parts(&merged.unwrap_err()), expected);
    drop(to);
    let to = setup.open().await;
    let found = repeat(&*to, &inbox, &one, &journal, &[]).await;
    assert_eq!(found.unwrap(), Written::AlreadyThere(there));
    let merged = write(&*to, &inbox, &two, &Journal::default()).await;
    assert_eq!(parts(&merged.unwrap_err()), expected);
    assert_eq!(setup.count(), 1);
}

#[tokio::test]
async fn gmail_cannot_change_a_message() {
    let setup = Setup::new().await;
    let to = setup.open().await;
    let inbox = folder(&*to, &["Inbox"]).await;
    let error = to
        .add_attachments(&inbox, &id("1"), vec![])
        .await
        .unwrap_err();
    let expected = ("gmail:cannot-add-attachment", ErrorClass::Rejected);
    assert_eq!(parts(&error), expected);
    assert!(
        explain(&error.code)
            .unwrap()
            .diagnosis
            .contains("attachment")
    );
    let files = to.attachments_of(&inbox, &id("1")).await.unwrap();
    assert_eq!(files, Attachments::Unknown);
    assert!(!to.stores_key());
}

/// The sign-in asks for the rights to write, so a test of the connection fails without them. It writes nothing.
#[tokio::test]
async fn a_connection_test_proves_the_right_to_write() {
    let setup = Setup::new().await;
    setup
        .google
        .add_message(&["INBOX"], 0, &message(None, "s", "x", &[]));
    let probe = setup.connectors.probe(Side::To, &setup.at()).await.unwrap();
    assert_eq!((probe.folders, probe.messages), (5, Some(1)));
    assert!(setup.google.scopes()[0].contains("gmail.insert"));
    assert_eq!(setup.count(), 1);
    let posts = setup.sent("POST");
    assert_eq!(posts, ["POST /token"]);
    setup
        .google
        .refuse("POST /token", 401, "unauthorized_client");
    let connectors = connectors(&setup.google);
    let error = connectors.probe(Side::To, &setup.at()).await.unwrap_err();
    assert_eq!(error.code.as_str(), "gmail:token:unauthorized_client");
}
