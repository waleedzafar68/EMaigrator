//! What the lines of the server mean. All of it is untrusted.

use std::{
    collections::{BTreeMap, HashSet},
    num::NonZeroU32,
};

use base64::{
    Engine as _,
    alphabet::IMAP_MUTF7,
    engine::{GeneralPurpose, general_purpose::NO_PAD},
};
use bytes::Bytes;
use emaigrator_core::{
    AttachmentMeta, Flags, Folder, FolderPath, FolderRole, IdentityFields, IdentityKey, RawMessage,
    bracketed_message_id, known_role, mime, standard_folder,
};
use io_imap::{
    send::ImapSendOutput,
    types::{
        body::{BodyStructure, SpecificFields},
        core::{IString, NString},
        envelope::Envelope,
        fetch::{MessageDataItem, Section},
        flag::{FlagFetch, FlagNameAttribute},
        mailbox::Mailbox,
        response::Data,
    },
};
use mail_parser::{AddressList, MessageParser};
use time::{OffsetDateTime, UtcOffset};

/// Whether the library left out a line of this kind because it could not read it.
pub fn lost_a_line(out: &ImapSendOutput, kind: &str) -> bool {
    out.skipped.iter().any(|line| {
        let line = line.declassify().get(2..2 + kind.len());
        line.is_some_and(|word| word.eq_ignore_ascii_case(kind.as_bytes()))
    })
}

/// Modified UTF-7. A part that is none stays as it is.
fn decoded(name: &str) -> String {
    let mut out = String::new();
    let mut rest = name;
    while let Some((before, shifted)) = rest.split_once('&') {
        out.push_str(before);
        let Some((code, after)) = shifted.split_once('-') else {
            out.push('&');
            rest = shifted;
            continue;
        };
        rest = after;
        if code.is_empty() {
            out.push('&');
            continue;
        }
        let bytes = GeneralPurpose::new(&IMAP_MUTF7, NO_PAD).decode(code);
        let text = bytes.ok().filter(|b| b.len() % 2 == 0).and_then(|bytes| {
            let units: Vec<u16> = bytes
                .as_chunks()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect();
            String::from_utf16(&units).ok()
        });
        match text {
            Some(text) => out.push_str(&text),
            None => out.extend(["&", code, "-"]),
        }
    }
    out.push_str(rest);
    // PostgreSQL refuses U+0000.
    out.replace('\0', "\u{fffd}")
}

/// The folders of a `LIST` answer, INBOX first. `native` is the name as the server wrote it, so
/// that it goes back unchanged.
pub fn folders(out: ImapSendOutput) -> Vec<Folder> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for data in out.data {
        let Data::List {
            items,
            delimiter,
            mailbox,
        } = data
        else {
            continue;
        };
        let native = match &mailbox {
            Mailbox::Inbox => "INBOX".to_owned(),
            Mailbox::Other(name) => String::from_utf8_lossy(name.inner().as_ref()).into_owned(),
        };
        if !seen.insert(native.clone()) {
            continue;
        }
        let mut path: Vec<String> = match delimiter {
            Some(separator) => native
                .split(separator.inner())
                .filter(|segment| !segment.is_empty())
                .map(decoded)
                .collect(),
            None => vec![decoded(&native)],
        };
        if path.is_empty() {
            path.push(native.clone());
        }
        let hidden = |item: &FlagNameAttribute<'_>| {
            matches!(item, FlagNameAttribute::Noselect)
                || item.to_string().eq_ignore_ascii_case("\\NonExistent")
        };
        let role = if native == "INBOX" {
            FolderRole::Inbox
        } else {
            let roles = items.iter().map(|item| special_use(&item.to_string()));
            roles
                .into_iter()
                .find(|role| *role != FolderRole::None)
                .unwrap_or(FolderRole::None)
        };
        found.push(Folder {
            path: FolderPath(path),
            native,
            role,
            selectable: !items.iter().any(hidden),
            hidden: false,
            count: None,
        });
    }
    // Stable: the rest keeps the order of the server.
    found.sort_by_key(|folder| folder.role != FolderRole::Inbox);
    let named: HashSet<FolderRole> = found.iter().map(|folder| folder.role).collect();
    for folder in found.iter_mut().filter(|f| f.role == FolderRole::None) {
        let role = role_of_the_name(&folder.path);
        // Where the server itself names the folder for sent mail, no other one is it.
        if role != FolderRole::Inbox && !named.contains(&role) {
            folder.role = role;
        }
    }
    found
}

fn special_use(attribute: &str) -> FolderRole {
    match attribute.to_ascii_lowercase().as_str() {
        "\\sent" => FolderRole::Sent,
        "\\drafts" => FolderRole::Drafts,
        "\\trash" => FolderRole::Trash,
        "\\junk" => FolderRole::Junk,
        "\\archive" => FolderRole::Archive,
        "\\all" => FolderRole::All,
        "\\flagged" => FolderRole::Flagged,
        "\\important" => FolderRole::Important,
        _ => FolderRole::None,
    }
}

/// Only at the top, or right below INBOX, where some servers keep all folders. `Clients/Trash` is
/// a folder of the user.
fn role_of_the_name(path: &FolderPath) -> FolderRole {
    match path.segments() {
        [top, name] if top.eq_ignore_ascii_case("INBOX") => known_role(name),
        _ => match standard_folder(path) {
            (role, length) if length == path.depth() => role,
            _ => FolderRole::None,
        },
    }
}

/// What the server said about one message.
#[derive(Default)]
pub struct Record {
    pub flags: Option<Flags>,
    pub received_at: Option<OffsetDateTime>,
    pub size: Option<u64>,
    /// The header block, or the fields of the envelope written as one.
    pub header: Option<Vec<u8>>,
    pub attachments: Option<Vec<AttachmentMeta>>,
    pub body: Option<Bytes>,
    /// The body came, but with a byte that the line may not hold.
    pub body_unreadable: bool,
}

/// By UID. A line without a UID is about a message that nobody asked for.
pub fn records(out: ImapSendOutput) -> BTreeMap<NonZeroU32, Record> {
    let mut found: BTreeMap<NonZeroU32, Record> = BTreeMap::new();
    for data in out.data {
        let Data::Fetch { items, .. } = data else {
            continue;
        };
        let uid = items.as_ref().iter().find_map(|item| match item {
            MessageDataItem::Uid(uid) => Some(*uid),
            _ => None,
        });
        if let Some(uid) = uid {
            let record = found.entry(uid).or_default();
            items.into_iter().for_each(|item| record.add(item));
        }
    }
    for partial in out.partial {
        let Some(record) = partial.uid.and_then(|uid| found.get_mut(&uid)) else {
            continue;
        };
        for item in partial.failed {
            if item.name.eq_ignore_ascii_case("BODY[]") {
                record.body_unreadable = true;
            } else if item.name.eq_ignore_ascii_case("FLAGS") {
                // A keyword that breaks the rules must not hide that a message was read.
                let raw = String::from_utf8_lossy(item.raw.declassify()).into_owned();
                record.flags = Some(flags(raw.split([' ', '(', ')'])));
            }
        }
    }
    found
}

fn flags<'a>(words: impl Iterator<Item = &'a str>) -> Flags {
    let mut flags = Flags::default();
    for word in words {
        match word.to_ascii_lowercase().as_str() {
            "\\seen" => flags.seen = true,
            "\\answered" => flags.answered = true,
            "\\flagged" => flags.flagged = true,
            "\\draft" => flags.draft = true,
            "\\deleted" => flags.deleted = true,
            _ => {}
        }
    }
    flags
}

impl Record {
    fn add(&mut self, item: MessageDataItem<'static>) {
        match item {
            MessageDataItem::Flags(found) => {
                let words = found.iter().filter_map(|flag| match flag {
                    FlagFetch::Flag(flag) => Some(flag.to_string()),
                    FlagFetch::Recent => None,
                });
                let words: Vec<String> = words.collect();
                self.flags = Some(flags(words.iter().map(String::as_str)));
            }
            MessageDataItem::InternalDate(date) => {
                let date = date.as_ref();
                let offset = UtcOffset::from_whole_seconds(date.offset().local_minus_utc());
                self.received_at = OffsetDateTime::from_unix_timestamp(date.timestamp())
                    .ok()
                    .and_then(|utc| utc.checked_to_offset(offset.unwrap_or(UtcOffset::UTC)));
            }
            MessageDataItem::Rfc822Size(size) => self.size = Some(size.into()),
            MessageDataItem::Envelope(envelope) => self.header = Some(header_of(&envelope)),
            MessageDataItem::BodyStructure(structure) => {
                let mut files = Vec::new();
                add_files(&structure, &mut files);
                self.attachments = Some(files);
            }
            MessageDataItem::BodyExt {
                section,
                origin: None,
                data: NString(Some(data)),
            } => match section {
                None => self.body = Some(data.into_inner().into_owned().into()),
                Some(Section::Header(None)) => self.header = Some(data.into_inner().into_owned()),
                Some(_) => {}
            },
            _ => {}
        }
    }

    pub fn merge(&mut self, other: Self) {
        self.flags = other.flags.or(self.flags);
        self.received_at = other.received_at.or(self.received_at);
        self.size = other.size.or(self.size);
        self.header = other.header.or(self.header.take());
    }
}

/// A value of the server on one line of a header.
fn one_line(value: &[u8]) -> Vec<u8> {
    let clean = |&b: &u8| if b < b' ' { b' ' } else { b };
    value.iter().map(clean).collect()
}

fn field(out: &mut Vec<u8>, name: &str, value: &NString<'_>) {
    if let Some(value) = &value.0 {
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b": ");
        out.extend(one_line(value.as_ref()));
        out.extend_from_slice(b"\r\n");
    }
}

/// So that one parser reads the envelope, the header block and the body, and all agree.
fn header_of(envelope: &Envelope<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    field(&mut out, "Message-ID", &envelope.message_id);
    field(&mut out, "Subject", &envelope.subject);
    field(&mut out, "Date", &envelope.date);
    out.extend_from_slice(b"\r\n");
    out
}

/// What the listing needs of a header.
#[derive(Default)]
pub struct Head {
    /// Without brackets.
    pub message_id: Option<String>,
    pub subject: Option<String>,
    pub date: Option<OffsetDateTime>,
}

pub fn head(header: &[u8]) -> Head {
    let Some(message) = MessageParser::new().parse(header) else {
        return Head::default();
    };
    let written = || {
        let field = message.headers().get("Message-ID")?;
        Some(String::from_utf8_lossy(field.raw_value()).into_owned())
    };
    let id = message.message_id().map(str::to_owned).or_else(written);
    let id = id.and_then(|id| bracketed_message_id(&id));
    Head {
        message_id: id.map(|id| id[1..id.len() - 1].to_owned()),
        subject: message.subject().map(str::to_owned),
        date: message
            .date()
            .and_then(|date| OffsetDateTime::from_unix_timestamp(date.to_timestamp()).ok()),
    }
}

/// The key of a message without a Message-ID. From the message itself, so that every source that
/// has the same bytes and the same date gives the same key.
pub fn content_key(raw: &RawMessage, date: Option<OffsetDateTime>) -> IdentityKey {
    let message = MessageParser::new().parse(&raw.0[..]).unwrap_or_default();
    IdentityKey::from_fields(&IdentityFields {
        from: &people(message.from()),
        to: &people(message.to()),
        subject: message.subject().unwrap_or_default(),
        date,
        body: &mime::body_text(raw),
    })
}

/// `"Name" <address>`, or only the address, joined by a comma and a space (MAIL-I46).
fn people(list: Option<AddressList<'_>>) -> String {
    let one = |mailbox: mail_parser::Mailbox<'_>| {
        let address = mailbox.address().unwrap_or_default();
        match mailbox.name() {
            Some(name) => format!("\"{name}\" <{address}>"),
            None => address.to_owned(),
        }
    };
    let all: Vec<String> = list
        .iter()
        .flat_map(AddressList::mailboxes)
        .map(one)
        .collect();
    all.join(", ")
}

/// Writes the head of each leaf as a small message and lets the core decide whether it is a file
/// and what its name is. One rule for the listing, the body and the other connectors.
fn add_files(structure: &BodyStructure<'_>, files: &mut Vec<AttachmentMeta>) {
    let (body, extension) = match structure {
        BodyStructure::Multi { bodies, .. } => {
            for body in bodies.as_ref() {
                add_files(body, files);
            }
            return;
        }
        BodyStructure::Single {
            body,
            extension_data,
        } => (body, extension_data),
    };
    let mut part = b"Content-Type: ".to_vec();
    let mut inner = Vec::new();
    match &body.specific {
        SpecificFields::Basic { r#type, subtype } => {
            part.extend(one_line(r#type.as_ref()));
            part.push(b'/');
            part.extend(one_line(subtype.as_ref()));
        }
        SpecificFields::Message { envelope, .. } => {
            part.extend_from_slice(b"message/rfc822");
            // The empty field makes it a message, also without a subject.
            inner.extend_from_slice(b"X: \r\n");
            field(&mut inner, "Subject", &envelope.subject);
            inner.extend_from_slice(b"\r\nx");
        }
        SpecificFields::Text { subtype, .. } => {
            part.extend_from_slice(b"text/");
            part.extend(one_line(subtype.as_ref()));
        }
    }
    parameters(&mut part, &body.basic.parameter_list);
    field(&mut part, "Content-ID", &body.basic.id);
    let disposition = extension.as_ref().and_then(|data| data.tail.as_ref());
    if let Some((kind, list)) = disposition.and_then(|tail| tail.disposition.as_ref()) {
        part.extend_from_slice(b"Content-Disposition: ");
        part.extend(one_line(kind.as_ref()));
        parameters(&mut part, list);
    }
    part.extend_from_slice(b"\r\n");
    part.extend(inner);

    let encoding: &[u8] = body.basic.content_transfer_encoding.as_ref();
    let size = u64::from(body.basic.size);
    // Only a hint: line ends and padding are in it.
    let size = if encoding.eq_ignore_ascii_case(b"base64") {
        size / 4 * 3
    } else {
        size
    };
    for mut file in mime::attachments(&RawMessage(part.into())) {
        file.size = Some(size);
        files.push(file);
    }
}

/// Ends the line of the field too.
fn parameters(out: &mut Vec<u8>, list: &[(IString<'_>, IString<'_>)]) {
    for (name, value) in list {
        let (name, value): (&[u8], &[u8]) = (name.as_ref(), value.as_ref());
        let plain = |b: &u8| b.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?=".contains(b);
        if !name.iter().all(plain) {
            continue;
        }
        out.extend_from_slice(b"; ");
        out.extend_from_slice(name);
        out.push(b'=');
        // `filename*=utf-8''a%20b` may have no quotes.
        if name.contains(&b'*') && value.iter().all(plain) {
            out.extend_from_slice(value);
            continue;
        }
        out.push(b'"');
        for b in one_line(value) {
            if b == b'"' || b == b'\\' {
                out.push(b'\\');
            }
            out.push(b);
        }
        out.push(b'"');
    }
    out.extend_from_slice(b"\r\n");
}
