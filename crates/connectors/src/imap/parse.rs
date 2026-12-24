//! What the lines of the server mean. All of it is untrusted.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    num::NonZeroU32,
};

use base64::{
    Engine as _,
    alphabet::IMAP_MUTF7,
    engine::{
        GeneralPurpose,
        general_purpose::{NO_PAD, STANDARD_NO_PAD},
    },
};
use bytes::Bytes;
use emaigrator_core::{
    AttachmentMeta, Attachments, Flags, Folder, FolderPath, FolderRole, IdentityFields,
    IdentityKey, RawMessage, bracketed_message_id, known_role, mime, standard_folder,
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
use sha2::{Digest as _, Sha256};
use time::{OffsetDateTime, UtcOffset};

/// What a line may begin with that has nothing to do with the command. Most of them also begin with
/// a number.
const OTHERS: [&str; 15] = [
    "OK",
    "NO",
    "BAD",
    "BYE",
    "PREAUTH",
    "CAPABILITY",
    "ENABLED",
    "FLAGS",
    "ID",
    "LIST",
    "LSUB",
    "NAMESPACE",
    "SEARCH",
    "STATUS",
    "VANISHED",
];

/// The line that the library could not read may be one of these. The word itself may be damaged, so
/// only a line that is clearly another one is not.
fn may_be(wanted: &str, word: &[u8]) -> bool {
    let is = |other: &str| word.eq_ignore_ascii_case(other.as_bytes());
    let is_number = !word.is_empty() && word.iter().all(u8::is_ascii_digit);
    is(wanted) || !(is_number || OTHERS.into_iter().any(is))
}

/// Whether the library left out a `SEARCH` line because it could not read it.
pub fn lost_a_search(out: &ImapSendOutput) -> bool {
    let mut lines = out.skipped.iter();
    lines.any(|line| may_be("SEARCH", first_word(line.declassify()).0))
}

/// The word after `* `, and what follows it.
fn first_word(line: &[u8]) -> (&[u8], &[u8]) {
    let line = line.strip_prefix(b"* ").unwrap_or(line);
    let end = line.iter().position(|b| b" (\r\n".contains(b));
    line.split_at(end.unwrap_or(line.len()))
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

/// Begins the `native` of a folder whose name cannot be sent back: the server would call the
/// folder missing, and that reads as "empty". The bytes follow, so that it is still one of a kind.
const UNREADABLE: char = char::REPLACEMENT_CHARACTER;

pub fn is_unreadable(native: &str) -> bool {
    native.starts_with(UNREADABLE)
}

/// The folders of a `LIST` answer, INBOX first. `native` is the name as the server wrote it, so
/// that it goes back unchanged. A line that the library cannot read is a folder of its own that
/// cannot be read. `None` when not even its name can be guessed.
pub fn folders(out: ImapSendOutput) -> Option<Vec<Folder>> {
    // `native` decides which folder it is, because it tells a name from a guess.
    let mut found: Vec<(Vec<u8>, Folder)> = Vec::new();
    let mut known: HashMap<String, usize> = HashMap::new();
    let mut add = |name: Vec<u8>, folder: Folder| {
        // Two lines in one, and the second folder would be missing.
        if name.iter().any(|b| b"\r\n".contains(b)) {
            return None;
        }
        if let Some((_, there)) = known.get(&folder.native).and_then(|at| found.get_mut(*at)) {
            there.selectable |= folder.selectable;
            if there.role == FolderRole::None {
                there.role = folder.role;
            }
            return Some(());
        }
        known.insert(folder.native.clone(), found.len());
        found.push((name, folder));
        Some(())
    };
    for data in out.data {
        let Data::List {
            items,
            delimiter,
            mailbox,
        } = data
        else {
            continue;
        };
        let name = match &mailbox {
            Mailbox::Inbox => b"INBOX".to_vec(),
            Mailbox::Other(name) => name.inner().as_ref().to_vec(),
        };
        let native = String::from_utf8(name.clone()).ok();
        let native = native.filter(|name| !is_unreadable(name));
        let hidden = |item: &FlagNameAttribute<'_>| {
            matches!(item, FlagNameAttribute::Noselect)
                || item.to_string().eq_ignore_ascii_case("\\NonExistent")
        };
        let role = if name == b"INBOX" {
            FolderRole::Inbox
        } else {
            let mut roles = items.iter().map(|item| special_use(&item.to_string()));
            let role = roles.find(|role| *role != FolderRole::None);
            role.unwrap_or(FolderRole::None)
        };
        let folder = Folder {
            path: path_of(&name, delimiter.map(|separator| separator.inner())),
            native: native.unwrap_or_else(|| unreadable(&name)),
            role,
            selectable: !items.iter().any(hidden),
            hidden: false,
            count: None,
        };
        add(name, folder)?;
    }
    for line in &out.skipped {
        let (word, rest) = first_word(line.declassify());
        if !may_be("LIST", word) {
            continue;
        }
        let (separator, name) = name_in(rest)?;
        let folder = Folder {
            path: path_of(&name, separator),
            // The whole line. The name is a guess, and two folders may share it.
            native: unreadable(rest),
            role: FolderRole::None,
            selectable: true,
            hidden: false,
            count: None,
        };
        add(name, folder)?;
    }

    // A name without mail makes room for the folder that has its path.
    let with_mail = found
        .iter()
        .filter(|(_, folder)| folder.selectable && !is_unreadable(&folder.native));
    let with_mail: HashSet<FolderPath> = with_mail.map(|(_, f)| f.path.clone()).collect();
    found.retain(|(_, folder)| folder.selectable || !with_mail.contains(&folder.path));

    // Stable: the rest keeps the order of the server.
    found.sort_by_key(|(_, folder)| folder.role != FolderRole::Inbox);
    let named: HashSet<FolderRole> = found.iter().map(|(_, folder)| folder.role).collect();
    for (_, folder) in &mut found {
        if folder.role != FolderRole::None || is_unreadable(&folder.native) {
            continue;
        }
        let role = role_of_the_name(&folder.path);
        // Where the server itself names the folder for sent mail, no other one is it.
        if role != FolderRole::Inbox && !named.contains(&role) {
            folder.role = role;
        }
    }
    part_equal_paths(&mut found);
    Some(found.into_iter().map(|(_, folder)| folder).collect())
}

/// How much of a name that cannot be read is kept as text. A server can send megabytes of it.
const SHOWN: usize = 200;

/// A longer one keeps its beginning, its length and a hash, so that it is still one of a kind.
fn unreadable(name: &[u8]) -> String {
    let text = name.escape_ascii().take(SHOWN + 1);
    let mut shown: String = text.map(char::from).collect();
    if shown.len() > SHOWN {
        shown.truncate(SHOWN);
        let hash = STANDARD_NO_PAD.encode(Sha256::digest(name));
        shown = format!("{shown}#{}#{hash}", name.len());
    }
    format!("{UNREADABLE}{shown}")
}

/// What a path may weigh in the index of the database, which takes about 2,700 bytes: its bytes
/// and 8 for each segment.
const PATH: usize = 2_000;
const SEGMENT: usize = 8;
/// Left for the ` (2)` of equal paths.
const NUMBER: usize = 16;

/// Never empty, without an empty segment, and never too heavy.
fn path_of(name: &[u8], separator: Option<char>) -> FolderPath {
    let text = String::from_utf8_lossy(name);
    let segments = text.split(|c| Some(c) == separator);
    let mut segments = segments.filter(|segment| !segment.is_empty()).peekable();
    // A name of nothing but separators is one segment as it stands.
    let whole = segments.peek().is_none().then_some(&*text);
    let mut path: Vec<String> = Vec::new();
    let mut weight = 0;
    for segment in whole.into_iter().chain(segments).map(decoded) {
        weight += segment.len() + SEGMENT;
        path.push(segment);
        if weight > PATH - NUMBER {
            cut(&mut path, weight, name);
            break;
        }
    }
    if path == [""] {
        path = vec![UNREADABLE.into()];
    }
    FolderPath(path)
}

/// Keeps whole segments from the start and cuts the last kept one. A hash of the whole name ends
/// it, so that two names with one beginning stay two folders.
fn cut(path: &mut Vec<String>, mut weight: usize, name: &[u8]) {
    let [a, b, c, d, ..] = <[u8; 32]>::from(Sha256::digest(name));
    let mark = format!("#{:08x}", u32::from_be_bytes([a, b, c, d]));
    let most = PATH - NUMBER - mark.len();
    while let Some(mut last) = path.pop() {
        weight -= last.len() + SEGMENT;
        if let Some(room) = most.checked_sub(weight + SEGMENT) {
            last.truncate(last.floor_char_boundary(room));
            path.push(last + &mark);
            return;
        }
    }
}

/// `a//b` and `a/b` read the same, and so do two names with different lost letters. The inbox keeps
/// the path, then a name that can be read, then the first in the order of the bytes. The next ones
/// get ` (2)`, ` (3)`. So the result does not depend on the order of the server.
fn part_equal_paths(found: &mut [(Vec<u8>, Folder)]) {
    let mut taken: HashSet<FolderPath> = found.iter().map(|(_, f)| f.path.clone()).collect();
    let mut last: HashMap<FolderPath, u32> = HashMap::new();
    let mut order: Vec<&mut (Vec<u8>, Folder)> = found.iter_mut().collect();
    order.sort_by_cached_key(|(name, folder)| {
        let native = &folder.native;
        (
            folder.role != FolderRole::Inbox,
            is_unreadable(native),
            name.clone(),
            native.clone(),
        )
    });
    for (_, folder) in order {
        let number = last.entry(folder.path.clone()).or_default();
        *number += 1;
        while *number > 1 {
            let mut path = folder.path.clone();
            if let Some(segment) = path.0.last_mut() {
                *segment = format!("{segment} ({number})");
            }
            if taken.insert(path.clone()) {
                folder.path = path;
                break;
            }
            *number += 1;
        }
    }
}

/// Separator and name of ` (…) "/" name`, as far as they can be told.
fn name_in(rest: &[u8]) -> Option<(Option<char>, Vec<u8>)> {
    let end = rest.iter().position(|&b| b == b')')?;
    let rest = rest.get(end + 1..)?.trim_ascii_start();
    let (separator, rest) = match rest {
        [b'"', b'\\', one, b'"', rest @ ..] | [b'"', one, b'"', rest @ ..] => {
            (Some(char::from(*one)), rest)
        }
        [b'"', rest @ ..] => {
            let end = rest.iter().position(|&b| b == b'"')?;
            (None, rest.get(end + 1..)?)
        }
        _ => {
            let end = rest.iter().position(|&b| b == b' ')?;
            (None, rest.get(end..)?)
        }
    };
    let rest = rest.trim_ascii();
    let name = if let Some((name, _)) = literal(rest) {
        name.to_vec()
    } else if let Some(quoted) = rest.strip_prefix(b"\"") {
        unquoted(quoted)
    } else {
        rest.to_vec()
    };
    (!name.is_empty()).then_some((separator, name))
}

/// Up to the closing quote. A server may forget to escape a backslash, so one before the last
/// quote is a letter.
fn unquoted(text: &[u8]) -> Vec<u8> {
    let mut name = Vec::new();
    let mut rest = text;
    loop {
        rest = match rest {
            [] | [b'"'] | [b'\\', b'"'] | [b'"', b' ', ..] => {
                if rest.starts_with(b"\\") {
                    name.push(b'\\');
                }
                return name;
            }
            [b'\\', b @ (b'\\' | b'"'), rest @ ..] | [b, rest @ ..] => {
                name.push(*b);
                rest
            }
        };
    }
}

/// The bytes of `{5}\r\nhello`, and what follows them.
fn literal(text: &[u8]) -> Option<(&[u8], &[u8])> {
    let text = text.strip_prefix(b"{")?;
    let end = text.iter().position(|&b| b == b'}')?;
    let (length, rest) = text.split_at_checked(end)?;
    let length = str::from_utf8(length).ok()?.trim_end_matches('+');
    let rest = rest.strip_prefix(b"}\r\n").or(rest.strip_prefix(b"}\n"))?;
    rest.split_at_checked(length.parse().ok()?)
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
}

pub struct Records {
    pub found: BTreeMap<NonZeroU32, Record>,
    /// Something came that cannot be read. So nobody knows whether a message without a record is
    /// there.
    pub unread: bool,
}

pub fn records(out: ImapSendOutput) -> Records {
    let mut found: BTreeMap<NonZeroU32, Record> = BTreeMap::new();
    let mut unread = !out.skipped.is_empty();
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
        } else {
            // Only new flags come without being asked for, and without a UID.
            let only_flags = |item: &MessageDataItem<'_>| matches!(item, MessageDataItem::Flags(_));
            unread |= !items.as_ref().iter().all(only_flags);
        }
    }
    for partial in out.partial {
        let Some(record) = partial.uid.and_then(|uid| found.get_mut(&uid)) else {
            unread = true;
            continue;
        };
        for item in partial.failed {
            // The library refuses a literal with a NUL byte. The bytes are all there.
            let value = item.raw.declassify().get(item.name.len() + 1..);
            let whole = value
                .and_then(literal)
                .filter(|(_, rest)| rest.trim_ascii().is_empty());
            if item.name.eq_ignore_ascii_case("BODY[]") {
                record.body = whole.map(|(bytes, _)| Bytes::copy_from_slice(bytes));
            } else if item.name.eq_ignore_ascii_case("BODY[HEADER]") {
                record.header = whole.map(|(bytes, _)| bytes.to_vec());
            } else if item.name.eq_ignore_ascii_case("FLAGS") {
                // A keyword that breaks the rules must not hide that a message was read.
                let raw = String::from_utf8_lossy(item.raw.declassify()).into_owned();
                record.flags = Some(flags(raw.split([' ', '(', ')'])));
            }
        }
    }
    Records { found, unread }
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

/// The files of a whole message. When nobody can parse it, that is not the same as "none".
pub fn files_of(raw: &RawMessage) -> Attachments {
    if MessageParser::new().parse(&raw.0[..]).is_none() {
        return Attachments::Unknown;
    }
    Attachments::Known(mime::attachments(raw))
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
