//! Folders and messages in memory, and the JSON that Microsoft 365 shows of them.

use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use mail_parser::{MessageParser, MessagePart};
use serde_json::{Map, Value, json};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

use super::{Oops, StoredFile, StoredMessage, bad, missing};

const MIGRATION_KEY: &str = "String {3b74794e-38b4-45dd-850a-9732dc65db17} Name MigrationKey";

/// The folders of a new mailbox, with their fixed names. `archive` and
/// `clutter` are not among them.
const FIXED: [(&str, &str); 6] = [
    ("inbox", "Inbox"),
    ("sentitems", "Sent Items"),
    ("drafts", "Drafts"),
    ("deleteditems", "Deleted Items"),
    ("junkemail", "Junk Email"),
    ("outbox", "Outbox"),
];

/// Where a removed message goes. It is no folder of the mailbox, so no list shows it.
pub(super) const PURGES: &str = "AAMkPurges=";

pub(super) const FOLDER_FIELDS: [&str; 8] = [
    "id",
    "displayName",
    "parentFolderId",
    "childFolderCount",
    "unreadItemCount",
    "totalItemCount",
    "sizeInBytes",
    "isHidden",
];
pub(super) const MESSAGE_FIELDS: [&str; 12] = [
    "id",
    "createdDateTime",
    "receivedDateTime",
    "sentDateTime",
    "hasAttachments",
    "internetMessageId",
    "subject",
    "parentFolderId",
    "isRead",
    "isDraft",
    "flag",
    "categories",
];
/// `contentId` is left out on purpose: it is not on the base type, so `$select` refuses it
/// (GRAPH-39).
pub(super) const ATTACHMENT_FIELDS: [&str; 5] = ["id", "name", "contentType", "size", "isInline"];

/// One count for all mailboxes, so an id of one mailbox is never one of another.
pub(super) fn new_id(kind: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("AAMk{kind}{}=", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// `2026-01-02T03:04:05Z`.
pub(super) fn stamp(at: OffsetDateTime) -> String {
    let at = at.to_offset(UtcOffset::UTC);
    let whole = at.replace_nanosecond(0).unwrap_or(at);
    whole.format(&Rfc3339).unwrap_or_default()
}

pub(super) fn parse_date(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

pub(super) struct Folder {
    pub id: String,
    parent: String,
    pub name: String,
    hidden: bool,
    pub role: Option<&'static str>,
    /// A search folder shows messages of other folders.
    pub search: Option<Vec<String>>,
}

pub(super) struct Mailbox {
    /// The first one is the root. It has a real id and no list shows it.
    folders: Vec<Folder>,
    pub messages: Vec<Message>,
}

impl Mailbox {
    pub fn new() -> Self {
        let mut mailbox = Self {
            folders: vec![Folder {
                id: new_id("Root"),
                parent: String::new(),
                name: "Top of Information Store".into(),
                hidden: false,
                role: Some("msgfolderroot"),
                search: None,
            }],
            messages: Vec::new(),
        };
        let root = mailbox.root().to_owned();
        for (role, name) in FIXED {
            let id = mailbox.push_folder(&root, name, false);
            if let Some(folder) = mailbox.folders.iter_mut().find(|f| f.id == id) {
                folder.role = Some(role);
            }
        }
        mailbox
    }

    pub fn root(&self) -> &str {
        &self.folders[0].id
    }

    /// By id, or by one of the fixed names.
    pub fn folder(&self, id: &str) -> Result<&Folder, Oops> {
        self.folders
            .iter()
            .find(|f| f.id == id || f.role == Some(id))
            .ok_or_else(|| missing("the folder"))
    }

    pub fn children<'a>(&'a self, parent: &'a str) -> impl Iterator<Item = &'a Folder> {
        self.folders.iter().filter(move |f| f.parent == parent)
    }

    fn child<'a>(&'a self, parent: &'a str, name: &str) -> Option<&'a Folder> {
        let name = name.to_lowercase();
        self.children(parent)
            .find(move |f| f.name.to_lowercase() == name)
    }

    fn push_folder(&mut self, parent: &str, name: &str, hidden: bool) -> String {
        let id = new_id("Folder");
        self.folders.push(Folder {
            id: id.clone(),
            parent: parent.to_owned(),
            name: name.to_owned(),
            hidden,
            role: None,
            search: None,
        });
        id
    }

    /// One name under one parent, in any letter case.
    pub fn create(&mut self, parent: &str, name: &str, hidden: bool) -> Result<String, Oops> {
        let parent = self.folder(parent)?;
        if parent.search.is_some() {
            return Err(bad("a search folder holds no folders"));
        }
        let parent = parent.id.clone();
        if name.trim().is_empty() {
            return Err(bad("a folder needs a displayName"));
        }
        if self.child(&parent, name).is_some() {
            return Err(Oops {
                status: 409,
                code: "ErrorFolderExists",
                what: format!("a folder named {name} exists"),
            });
        }
        Ok(self.push_folder(&parent, name, hidden))
    }

    pub fn find(&self, path: &[&str]) -> Option<&Folder> {
        path.iter().try_fold(&self.folders[0], |folder, name| {
            self.child(&folder.id, name)
        })
    }

    /// Makes what is missing of the path.
    pub fn ensure(&mut self, path: &[&str]) -> String {
        let mut at = self.root().to_owned();
        for (depth, name) in path.iter().enumerate() {
            if let Some(folder) = self.child(&at, name) {
                at = folder.id.clone();
                continue;
            }
            at = self.push_folder(&at, name, false);
            let known = ["archive", "clutter"]
                .into_iter()
                .find(|known| depth == 0 && name.eq_ignore_ascii_case(known));
            if let Some(folder) = self.folders.last_mut().filter(|_| known.is_some()) {
                folder.role = known;
            }
        }
        at
    }

    pub fn add_search_folder(&mut self, name: &str, message_ids: &[&str]) {
        let root = self.root().to_owned();
        self.push_folder(&root, name, false);
        if let Some(folder) = self.folders.last_mut() {
            folder.search = Some(message_ids.iter().map(|id| (*id).to_owned()).collect());
        }
    }

    pub fn hide(&mut self, path: &[&str]) -> bool {
        let id = self.find(path).map(|f| f.id.clone());
        let folder = self.folders.iter_mut().find(|f| Some(&f.id) == id.as_ref());
        folder.map(|f| f.hidden = true).is_some()
    }

    pub fn rename(&mut self, role: &str, name: &str) -> bool {
        let folder = self.folders.iter_mut().find(|f| f.role == Some(role));
        folder.map(|f| name.clone_into(&mut f.name)).is_some()
    }

    pub fn rename_at(&mut self, path: &[&str], name: &str) -> bool {
        let id = self.find(path).map(|f| f.id.clone());
        let folder = self.folders.iter_mut().find(|f| Some(&f.id) == id.as_ref());
        folder.map(|f| name.clone_into(&mut f.name)).is_some()
    }

    /// Every path but the root, hidden folders too.
    pub fn paths(&self) -> Vec<Vec<String>> {
        let mut paths = Vec::new();
        let mut open = vec![(self.root(), Vec::new())];
        while let Some((id, path)) = open.pop() {
            for folder in self.children(id) {
                let mut path: Vec<String> = path.clone();
                path.push(folder.name.clone());
                paths.push(path.clone());
                open.push((folder.id.as_str(), path));
            }
        }
        paths.sort();
        paths
    }

    pub fn messages_in<'a>(&'a self, folder: &'a Folder) -> impl Iterator<Item = &'a Message> {
        self.messages.iter().filter(move |m| match &folder.search {
            Some(ids) => ids.contains(&m.id),
            None => m.folder == folder.id,
        })
    }

    /// An id counts only in the form that the call asks for: immutable with the header, else the
    /// one that a move changes.
    pub fn position(&self, id: &str, immutable: bool) -> Result<usize, Oops> {
        self.messages
            .iter()
            .position(|m| m.shown_id(immutable) == id && m.folder != PURGES)
            .ok_or_else(|| missing("the message"))
    }

    /// Finds a removed message too.
    pub fn known(&self, id: &str, immutable: bool) -> Result<&Message, Oops> {
        let mut all = self.messages.iter();
        all.find(|m| m.shown_id(immutable) == id)
            .ok_or_else(|| missing("the message"))
    }

    pub fn move_to(&mut self, at: usize, folder: &str) -> Result<(), Oops> {
        let folder = self.folder(folder)?;
        if folder.search.is_some() || folder.id == self.root() {
            return Err(bad("nothing can be moved into this folder"));
        }
        let folder = folder.id.clone();
        let message = &mut self.messages[at];
        message.folder = folder;
        message.rest_id = new_id("Rest");
        Ok(())
    }

    pub fn folder_json(&self, folder: &Folder) -> Map<String, Value> {
        let count = self.messages_in(folder).count();
        let unread = self.messages_in(folder).filter(|m| !m.read).count();
        let bytes: usize = self.messages_in(folder).map(|m| m.mime.len()).sum();
        let mut shown = object(json!({
            "id": folder.id,
            "displayName": folder.name,
            "parentFolderId": folder.parent,
            "childFolderCount": self.children(&folder.id).count(),
            "unreadItemCount": unread,
            "totalItemCount": count,
            "sizeInBytes": bytes,
            "isHidden": folder.hidden,
        }));
        if folder.search.is_some() {
            shown.insert(
                "@odata.type".into(),
                "#microsoft.graph.mailSearchFolder".into(),
            );
        }
        shown
    }

    pub fn is_hidden(folder: &Folder) -> bool {
        folder.hidden
    }
}

fn object(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

#[derive(Clone)]
pub(super) struct Attachment {
    pub id: String,
    pub name: String,
    pub content_type: Option<String>,
    pub content_id: Option<String>,
    pub inline: bool,
    /// An attached email, which Microsoft 365 shows as an item and not as a file.
    pub item: bool,
    pub bytes: Vec<u8>,
}

impl Attachment {
    fn from_part(part: &MessagePart<'_>) -> Self {
        let marked = part
            .content_disposition()
            .is_some_and(|d| d.ctype().eq_ignore_ascii_case("attachment"));
        let item = part.is_message();
        let name = [
            part.nested().and_then(|mail| mail.subject()),
            part.attachment_name(),
            part.content_id(),
        ]
        .into_iter()
        .flatten()
        .find(|name| !name.is_empty())
        .unwrap_or("attachment");
        Self {
            id: new_id("Att"),
            name: name.to_owned(),
            content_type: (!item)
                .then(|| part.content_type())
                .flatten()
                .map(|c| format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream"))),
            content_id: part.content_id().map(str::to_owned),
            inline: !marked && part.content_id().is_some(),
            item,
            bytes: part.decoded().into_owned(),
        }
    }

    fn stored(&self) -> StoredFile {
        StoredFile {
            name: self.name.clone(),
            content_type: self.content_type.clone(),
            content_id: self.content_id.clone(),
            inline: self.inline,
            bytes: self.bytes.clone(),
        }
    }

    pub fn json(&self) -> Map<String, Value> {
        let kind = if self.item {
            "#microsoft.graph.itemAttachment"
        } else {
            "#microsoft.graph.fileAttachment"
        };
        // More than the file has, as in the examples of learn.microsoft.com/graph/api/
        // message-post-attachments and /graph/outlook-large-attachments.
        let size = self.bytes.len() + self.bytes.len() / 20 + 100;
        let mut shown = object(json!({
            "@odata.type": kind,
            "id": self.id,
            "name": self.name,
            "contentType": self.content_type,
            "size": size,
            "isInline": self.inline,
        }));
        if !self.item {
            shown.insert("contentId".into(), self.content_id.clone().into());
            shown.insert("contentBytes".into(), STANDARD.encode(&self.bytes).into());
        }
        shown
    }
}

#[derive(Clone)]
pub(super) struct Message {
    /// The immutable id.
    pub id: String,
    /// The other id, which a move changes.
    rest_id: String,
    pub folder: String,
    pub mime: Vec<u8>,
    internet_id: Option<String>,
    subject: Option<String>,
    sent: Option<String>,
    pub received: String,
    created: String,
    pub read: bool,
    pub draft: bool,
    pub flag: String,
    pub categories: Vec<String>,
    /// Extended properties: id and value.
    pub properties: Vec<(String, String)>,
    size: i32,
    pub attachments: Vec<Attachment>,
}

impl Message {
    pub fn new(mime: Vec<u8>, folder: String, at: String, draft: bool, size: i32) -> Self {
        let parsed = MessageParser::new().parse(&mime[..]);
        let header = parsed.as_ref().and_then(|m| m.headers().get("Message-ID"));
        let internet_id = header
            .map(|h| String::from_utf8_lossy(h.raw_value()).trim().to_owned())
            .filter(|id| !id.is_empty());
        let subject = parsed.as_ref().and_then(|m| m.subject()).map(str::to_owned);
        let sent = parsed
            .as_ref()
            .and_then(mail_parser::Message::date)
            .and_then(|d| OffsetDateTime::from_unix_timestamp(d.to_timestamp()).ok())
            .map(stamp);
        let attachments = parsed.as_ref().map_or_else(Vec::new, |m| {
            m.attachments()
                .map(|part| Attachment::from_part(&part))
                .collect()
        });
        Self {
            id: new_id("Imm"),
            rest_id: new_id("Rest"),
            folder,
            internet_id,
            subject,
            sent,
            received: at.clone(),
            created: at,
            // learn.microsoft.com/graph/api/user-post-messages shows a new draft as read.
            read: draft,
            draft,
            flag: "notFlagged".into(),
            categories: Vec::new(),
            properties: Vec::new(),
            size,
            attachments,
            mime,
        }
    }

    pub fn shown_id(&self, immutable: bool) -> &str {
        if immutable { &self.id } else { &self.rest_id }
    }

    /// `Integer 0x0E08` is the size of the message.
    fn property(&self, id: &str) -> Option<String> {
        if id.eq_ignore_ascii_case("Integer 0x0E08") {
            return (self.size >= 0).then(|| self.size.to_string());
        }
        self.properties
            .iter()
            .find(|(has, _)| has.eq_ignore_ascii_case(id))
            .map(|(_, value)| value.clone())
    }

    /// `expand`: the id of the one extended property that the call asked to see.
    pub fn json(&self, immutable: bool, expand: Option<&str>) -> Map<String, Value> {
        let mut shown = object(json!({
            "@odata.etag": "W/\"1\"",
            "id": self.shown_id(immutable),
            "createdDateTime": self.created,
            "receivedDateTime": self.received,
            "hasAttachments": self.attachments.iter().any(|a| !a.inline),
            "parentFolderId": self.folder,
            "isRead": self.read,
            "isDraft": self.draft,
            "flag": {"flagStatus": self.flag},
            "categories": self.categories,
        }));
        for (key, value) in [
            ("sentDateTime", &self.sent),
            ("internetMessageId", &self.internet_id),
            ("subject", &self.subject),
        ] {
            if let Some(value) = value {
                shown.insert(key.into(), value.clone().into());
            }
        }
        if let Some((id, value)) = expand.and_then(|id| Some((id, self.property(id)?))) {
            shown.insert(
                "singleValueExtendedProperties".into(),
                json!([{"id": id, "value": value}]),
            );
        }
        shown
    }

    pub fn stored(&self) -> StoredMessage {
        StoredMessage {
            id: self.id.clone(),
            internet_message_id: self.internet_id.clone(),
            mime: self.mime.clone(),
            read: self.read,
            received: Some(self.received.clone()),
            attachments: self.attachments.iter().map(|a| a.name.clone()).collect(),
            files: self.attachments.iter().map(Attachment::stored).collect(),
            migration_key: self.property(MIGRATION_KEY),
            is_draft: self.draft,
        }
    }
}

/// One condition of a `$filter`.
enum Clause {
    MessageId(String),
    Property(String, String),
    From(OffsetDateTime),
    Before(OffsetDateTime),
}

impl Clause {
    fn holds(&self, message: &Message) -> bool {
        let received = || parse_date(&message.received);
        match self {
            Self::MessageId(id) => message.internet_id.as_ref() == Some(id),
            Self::Property(id, value) => message.property(id).as_ref() == Some(value),
            Self::From(at) => received().is_some_and(|r| r >= *at),
            Self::Before(at) => received().is_some_and(|r| r < *at),
        }
    }
}

/// The text with each quoted value as `?` and single spaces, and the values.
fn quoted(text: &str) -> Option<(String, Vec<String>)> {
    let (mut shape, mut values) = (String::new(), Vec::new());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' {
            shape.push(c);
            continue;
        }
        let mut value = String::new();
        loop {
            match chars.next()? {
                // Two quotes are one quote of the value.
                '\'' if chars.next_if_eq(&'\'').is_none() => break,
                c => value.push(c),
            }
        }
        shape.push('?');
        values.push(value);
    }
    let shape = shape.split_whitespace().collect::<Vec<_>>().join(" ");
    Some((shape, values))
}

/// The filters that the program sends, and no other.
pub(super) struct Filter(Vec<Clause>);

impl Filter {
    pub fn parse(text: Option<&String>) -> Result<Self, Oops> {
        let Some(text) = text else {
            return Ok(Self(Vec::new()));
        };
        Self::clauses(text)
            .map(Self)
            .ok_or_else(|| bad("this $filter is not known"))
    }

    fn clauses(text: &str) -> Option<Vec<Clause>> {
        let (shape, values) = quoted(text)?;
        match (shape.replace("/Any(", "/any(").as_str(), &values[..]) {
            ("internetMessageId eq ?", [id]) => Some(vec![Clause::MessageId(id.clone())]),
            (
                "singleValueExtendedProperties/any(ep: ep/id eq ? and ep/value eq ?)",
                [id, value],
            ) => Some(vec![Clause::Property(id.clone(), value.clone())]),
            (_, []) => shape
                .split(" and ")
                .map(|part| {
                    let date = |rest| parse_date(rest);
                    if let Some(rest) = part.strip_prefix("receivedDateTime ge ") {
                        date(rest).map(Clause::From)
                    } else {
                        let rest = part.strip_prefix("receivedDateTime lt ")?;
                        date(rest).map(Clause::Before)
                    }
                })
                .collect(),
            _ => None,
        }
    }

    /// Whether a list with this filter may be put in the order of the received date.
    pub fn begins_with_received(&self) -> bool {
        let first = self.0.first();
        first.is_none_or(|clause| matches!(clause, Clause::From(_) | Clause::Before(_)))
    }

    pub fn holds(&self, message: &Message) -> bool {
        self.0.iter().all(|clause| clause.holds(message))
    }
}

/// The id named by `singleValueExtendedProperties($filter=id eq '...')`.
pub(super) fn expanded(query: &HashMap<String, String>) -> Result<Option<String>, Oops> {
    let Some(text) = query.get("$expand") else {
        return Ok(None);
    };
    match quoted(text) {
        Some((shape, mut values))
            if shape == "singleValueExtendedProperties($filter=id eq ?)" && values.len() == 1 =>
        {
            Ok(values.pop())
        }
        _ => Err(bad("this $expand is not known")),
    }
}
