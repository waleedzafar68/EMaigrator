//! The mailbox: folders, the listing and one message.

use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    num::NonZeroU32,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use emaigrator_core::{
    Attachments, ErrorClass, Flags, Folder, IdentityKey, ItemKind, ListItem, ListQuery, MailError,
    MailSource, MessageMeta, Opened, RawMessage, SourceCaps, SourceRef, Window, mime,
};
use futures_core::stream::BoxStream;
use futures_util::stream;
use io_imap::types::{
    command::CommandBody,
    core::{IString, Vec1},
    datetime::NaiveDate,
    fetch::{MessageDataItemName, Section},
    mailbox::{ListMailbox, Mailbox},
    response::{Code, Data},
    search::SearchKey,
    sequence::{Sequence, SequenceSet},
    status::{StatusDataItem, StatusDataItemName},
};
use secrecy::SecretString;
use time::{Date, OffsetDateTime, UtcOffset};
use tokio::sync::{Mutex, MutexGuard};

use super::{
    Dialer, Limits,
    client::{Selected, Session, Stage, TRANSIENT, error},
    parse::{Record, content_key, folders, head, lost_a_line, records},
};
use crate::Pacer;

/// Messages per `FETCH` of the listing.
const SET: usize = 200;
/// How often one listing opens a new session, after 1, 2 and 4 seconds.
const REOPENS: u32 = 3;

pub struct ImapSource {
    /// Host, port and kind of TLS, for the log.
    server: String,
    dial: Dialer,
    account: String,
    password: SecretString,
    pacer: Arc<Pacer>,
    limits: Limits,
    session: Mutex<Option<Session>>,
}

/// The one session, for one caller at a time.
struct Slot<'a> {
    source: &'a ImapSource,
    session: MutexGuard<'a, Option<Session>>,
}

/// Also when the caller gives up in the middle of a command.
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if self.session.as_ref().is_some_and(|session| session.broken) {
            *self.session = None;
        }
    }
}

impl Slot<'_> {
    async fn session(&mut self) -> Result<&mut Session, MailError> {
        let source = self.source;
        match &mut *self.session {
            Some(session) => Ok(session),
            none => {
                let result = Session::open(
                    &source.dial,
                    &source.account,
                    &source.password,
                    &source.pacer,
                    source.limits,
                )
                .await;
                let code = result.as_ref().err().map_or("ok", |e| e.code.as_str());
                tracing::debug!(server = source.server, code, "IMAP sign-in");
                Ok(none.insert(result?))
            }
        }
    }
}

fn reference(uidvalidity: u32, uid: NonZeroU32) -> SourceRef {
    SourceRef(format!("{uidvalidity}:{uid}"))
}

fn gone() -> MailError {
    error(ErrorClass::Gone, "imap:message-gone")
}

/// The message came without a part that every message has. The session is fine.
fn incomplete() -> MailError {
    error(TRANSIENT, "imap:protocol-error")
}

/// `EXAMINE`, never `SELECT`: the server itself refuses every change.
async fn examine(session: &mut Session, native: &str) -> Result<Selected, MailError> {
    let refused = || error(ErrorClass::Rejected, "imap:command-no");
    // The name was no text, so it cannot be sent back. The server would call the folder missing.
    if native.contains(char::REPLACEMENT_CHARACTER) {
        return Err(refused());
    }
    let mailbox = Mailbox::try_from(native.to_owned()).map_err(|_| refused())?;
    session.selected = None;
    let command = CommandBody::Examine {
        mailbox,
        parameters: Vec::new(),
    };
    let out = session.exchange(Stage::Examine, command).await?;
    let exists = out.data.iter().rev().find_map(|data| match data {
        Data::Exists(count) => Some(*count),
        _ => None,
    });
    let uidvalidity = out.untagged.iter().rev().find_map(|line| match line.code {
        Some(Code::UidValidity(value)) => Some(value.get()),
        _ => None,
    });
    let (Some(exists), Some(uidvalidity)) = (exists, uidvalidity) else {
        return Err(session.nonsense());
    };
    let selected = Selected {
        native: native.to_owned(),
        uidvalidity,
        exists,
    };
    session.selected = Some(selected.clone());
    Ok(selected)
}

/// Opens the folder unless it is open, and checks that its UIDs still mean the same messages.
async fn enter(session: &mut Session, native: &str, uidvalidity: u32) -> Result<(), MailError> {
    let now = match &session.selected {
        Some(selected) if selected.native == native => selected.uidvalidity,
        _ => examine(session, native).await?.uidvalidity,
    };
    if now == uidvalidity {
        return Ok(());
    }
    Err(error(ErrorClass::Rejected, "imap:uidvalidity-changed"))
}

/// `1:3,7`. The numbers are sorted.
fn set_of(uids: &[NonZeroU32]) -> Option<SequenceSet> {
    let runs = uids.chunk_by(|a, b| a.get().checked_add(1) == Some(b.get()));
    let parts: Vec<Sequence> = runs
        .filter_map(|run| match run {
            [] => None,
            [one] => Some(Sequence::from(*one)),
            [first, .., last] => Some(Sequence::from(*first..=*last)),
        })
        .collect();
    SequenceSet::try_from(parts).ok()
}

async fn fetch(
    session: &mut Session,
    uids: &[NonZeroU32],
    items: Vec<MessageDataItemName<'static>>,
) -> Result<BTreeMap<NonZeroU32, Record>, MailError> {
    let Some(sequence_set) = set_of(uids) else {
        return Ok(BTreeMap::new());
    };
    let command = CommandBody::Fetch {
        sequence_set,
        macro_or_item_names: items.into(),
        uid: true,
        modifiers: Vec::new(),
    };
    let out = session.exchange(Stage::Other, command).await?;
    Ok(records(out))
}

fn body(section: Option<Section<'static>>) -> MessageDataItemName<'static> {
    MessageDataItemName::BodyExt {
        section,
        partial: None,
        peek: true,
    }
}

/// Flags and body of a message, in one command.
async fn read(session: &mut Session, uid: NonZeroU32) -> Result<(Flags, Bytes), MailError> {
    use MessageDataItemName::{Flags, Uid};

    let mut found = fetch(session, &[uid], vec![Uid, Flags, body(None)]).await?;
    let record = found.remove(&uid).ok_or_else(gone)?;
    let flags = record.flags.ok_or_else(incomplete)?;
    let bytes = match record.body {
        Some(bytes) => bytes,
        None if record.body_unreadable => session.stream_body(uid).await?.into(),
        None => return Err(incomplete()),
    };
    if bytes.is_empty() && record.body_unreadable {
        return Err(gone());
    }
    Ok((flags, bytes))
}

struct Searched {
    /// Sorted, each once.
    uids: Vec<NonZeroU32>,
    /// `false`: the server said OK and nothing else.
    answered: bool,
    /// Messages that the server took out of the folder meanwhile.
    removed: usize,
}

async fn search(
    session: &mut Session,
    keys: Vec<SearchKey<'static>>,
) -> Result<Searched, MailError> {
    let command = CommandBody::Search {
        charset: None,
        criteria: Vec1::try_from(keys).unwrap_or_else(|_| Vec1::from(SearchKey::All)),
        uid: true,
    };
    let out = session.exchange(Stage::Other, command).await?;
    if lost_a_line(&out, "SEARCH") {
        return Err(session.nonsense());
    }
    let mut found = Searched {
        uids: Vec::new(),
        answered: false,
        removed: 0,
    };
    for data in out.data {
        match data {
            // A server may split a long answer.
            Data::Search(uids, _) => {
                found.answered = true;
                found.uids.extend(uids);
            }
            Data::Expunge(_) => found.removed += 1,
            _ => {}
        }
    }
    found.uids.sort_unstable();
    found.uids.dedup();
    Ok(found)
}

/// The server compares days in a time zone of its own, so the search is a day wider at each end.
/// `None` for a date that IMAP cannot write; then the search is wider still.
fn keys(window: Window) -> Vec<SearchKey<'static>> {
    let utc = |date: OffsetDateTime| Some(date.checked_to_offset(UtcOffset::UTC)?.date());
    let imap = |date: Date| {
        let (year, month, day) = date.to_calendar_date();
        let date = chrono::NaiveDate::from_ymd_opt(year, u8::from(month).into(), day.into())?;
        NaiveDate::try_from(date).ok()
    };
    let since = window.since.and_then(utc).and_then(Date::previous_day);
    let before = window.before.and_then(utc);
    let before = before.and_then(|day| day.checked_add(time::Duration::days(2)));
    let since = since.and_then(imap).map(SearchKey::Since);
    let before = before.and_then(imap).map(SearchKey::Before);
    since.into_iter().chain(before).collect()
}

/// A message whose date nobody knows is inside: it must not vanish.
fn is_outside(window: Window, date: Option<OffsetDateTime>) -> bool {
    date.is_some_and(|date| {
        window.since.is_some_and(|since| date < since)
            || window.before.is_some_and(|before| date >= before)
    })
}

/// A new session may help.
fn is_passing(error: &MailError) -> bool {
    error.class == ErrorClass::Unavailable
        || [
            "imap:connection-lost",
            "imap:timeout",
            "imap:protocol-error",
        ]
        .contains(&error.code.as_str())
}

struct Listing<'a> {
    source: &'a ImapSource,
    folder: &'a Folder,
    query: ListQuery,
    /// UIDVALIDITY and the UIDs that are still to come. `None` before the search.
    left: Option<(u32, VecDeque<NonZeroU32>)>,
    ready: VecDeque<Result<ListItem, MailError>>,
    reopened: u32,
    done: bool,
}

impl Listing<'_> {
    async fn next(&mut self) -> Option<Result<ListItem, MailError>> {
        loop {
            if let Some(item) = self.ready.pop_front() {
                return Some(item);
            }
            if self.done {
                return None;
            }
            match self.advance().await {
                Ok(()) => {}
                Err(error) if self.reopened < REOPENS && is_passing(&error) => {
                    tokio::time::sleep(Duration::from_secs(1 << self.reopened)).await;
                    self.reopened += 1;
                }
                Err(error) => {
                    self.done = true;
                    self.ready.push_back(Err(error));
                }
            }
        }
    }

    /// The search, or the next set. What it has read before an error stays read.
    async fn advance(&mut self) -> Result<(), MailError> {
        let mut slot = self.source.slot().await;
        let session = slot.session().await?;
        let Some((uidvalidity, left)) = &mut self.left else {
            self.left = Some(find(session, &self.folder.native, self.query.window).await?);
            return Ok(());
        };
        let uidvalidity = *uidvalidity;
        let set: Vec<NonZeroU32> = left.iter().take(SET).copied().collect();
        if set.is_empty() {
            self.done = true;
            return Ok(());
        }
        let entered = enter(session, &self.folder.native, uidvalidity).await;
        entered.map_err(|mut error| {
            // The listing is void, but a new one can work.
            if error.code.as_str() == "imap:uidvalidity-changed" {
                error.class = TRANSIENT;
            }
            error
        })?;
        let mut found = {
            use MessageDataItemName::{
                BodyStructure, Envelope, Flags, InternalDate, Rfc822Size, Uid,
            };
            let mut items = vec![Uid, Flags, InternalDate, Rfc822Size, Envelope];
            if self.query.attachments {
                items.push(BodyStructure);
            }
            fetch(session, &set, items).await?
        };
        // The server left some out. Those it still has are asked for one by one.
        let silent: Vec<_> = set
            .iter()
            .filter(|uid| !found.contains_key(uid))
            .copied()
            .collect();
        let mut there = HashSet::new();
        if let Some(uids) = set_of(&silent) {
            there.extend(search(session, vec![SearchKey::Uid(uids)]).await?.uids);
            let gone = silent.iter().filter(|uid| !there.contains(uid)).count();
            tracing::debug!(gone, "messages vanished during the listing");
        }
        for uid in set {
            let record = found.remove(&uid);
            if record.is_some() || there.contains(&uid) {
                let at = reference(uidvalidity, uid);
                let record = record.unwrap_or_default();
                match message(session, uid, record, self.query, at.clone()).await {
                    Ok(Some(meta)) => {
                        self.ready.push_back(Ok(ListItem::Message(Box::new(meta))));
                    }
                    Ok(None) => {}
                    Err(error) if session.broken || error.class == ErrorClass::Unavailable => {
                        return Err(error);
                    }
                    Err(error) => self.ready.push_back(Ok(ListItem::Unreadable { at, error })),
                }
            }
            left.pop_front();
        }
        Ok(())
    }
}

/// `EXAMINE` and the search. Without dates the search must show at least the messages that the
/// folder says it has (MAIL-S16).
async fn find(
    session: &mut Session,
    native: &str,
    window: Window,
) -> Result<(u32, VecDeque<NonZeroU32>), MailError> {
    let folder = examine(session, native).await?;
    let mut exists = folder.exists as usize;
    for _ in 0..2 {
        let keys = keys(window);
        let everything = keys.is_empty();
        let found = search(session, keys).await?;
        exists = exists.saturating_sub(found.removed);
        let whole = if everything {
            found.uids.len() >= exists
        } else {
            found.answered || exists == 0
        };
        if whole {
            return Ok((folder.uidvalidity, found.uids.into()));
        }
    }
    Err(error(TRANSIENT, "imap:short-listing"))
}

/// One message of the listing. `None`: outside the window.
async fn message(
    session: &mut Session,
    uid: NonZeroU32,
    mut record: Record,
    query: ListQuery,
    at: SourceRef,
) -> Result<Option<MessageMeta>, MailError> {
    if is_outside(query.window, record.received_at) {
        return Ok(None);
    }
    if record.header.is_none() {
        use MessageDataItemName::{Flags, InternalDate, Rfc822Size, Uid};
        let header = body(Some(Section::Header(None)));
        let items = vec![Uid, Flags, InternalDate, Rfc822Size, header];
        let mut found = fetch(session, &[uid], items).await?;
        record.merge(found.remove(&uid).ok_or_else(gone)?);
        if is_outside(query.window, record.received_at) {
            return Ok(None);
        }
    }
    let mut head = head(&record.header.ok_or_else(incomplete)?);
    let mut raw = None;
    let mut identity = head
        .message_id
        .as_deref()
        .and_then(IdentityKey::from_message_id);
    if identity.is_none() {
        let bytes = RawMessage(read(session, uid).await?.1);
        head = self::head(&bytes.0);
        identity = head
            .message_id
            .as_deref()
            .and_then(IdentityKey::from_message_id);
        raw = Some(bytes);
    }
    let received_at = record.received_at.or(head.date);
    let identity = match (identity, &raw) {
        (Some(identity), _) => identity,
        (None, Some(raw)) => content_key(raw, received_at),
        (None, None) => return Err(incomplete()),
    };
    let attachments = match (query.attachments, record.attachments) {
        (false, _) => Attachments::Unknown,
        (true, Some(files)) => Attachments::Known(files),
        (true, None) => {
            if raw.is_none() {
                match read(session, uid).await {
                    Ok((_, bytes)) => raw = Some(RawMessage(bytes)),
                    Err(error) if session.broken => return Err(error),
                    Err(_) => {}
                }
            }
            raw.map_or(Attachments::Unknown, |raw| {
                Attachments::Known(mime::attachments(&raw))
            })
        }
    };
    Ok(Some(MessageMeta {
        at,
        identity,
        message_id: head.message_id,
        received_at,
        subject: head.subject,
        flags: record.flags.unwrap_or_default(),
        labels: Vec::new(),
        size: record.size,
        attachments,
        kind: ItemKind::Mail,
    }))
}

impl ImapSource {
    pub fn new(
        server: String,
        dial: Dialer,
        account: String,
        password: SecretString,
        pacer: Arc<Pacer>,
        limits: Limits,
    ) -> Self {
        Self {
            server,
            dial,
            account,
            password,
            pacer,
            limits,
            session: Mutex::new(None),
        }
    }

    pub async fn sign_in(&self) -> Result<(), MailError> {
        self.slot().await.session().await.map(drop)
    }

    async fn slot(&self) -> Slot<'_> {
        Slot {
            source: self,
            session: self.session.lock().await,
        }
    }
}

#[async_trait]
impl MailSource for ImapSource {
    fn caps(&self) -> SourceCaps {
        SourceCaps {
            flags: true,
            received_date: true,
            date_filter: true,
            counts: true,
            attachments: true,
        }
    }

    async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        let mut slot = self.slot().await;
        let session = slot.session().await?;
        let (Ok(reference), Ok(all)) = (Mailbox::try_from(""), IString::try_from("*")) else {
            return Err(session.nonsense());
        };
        let command = CommandBody::List {
            reference,
            mailbox_wildcard: ListMailbox::String(all),
        };
        let out = session.exchange(Stage::Other, command).await?;
        // A folder nobody would hear of. The next answer would be the same.
        if lost_a_line(&out, "LIST") {
            return Err(error(ErrorClass::Fatal, "imap:protocol-error"));
        }
        let mut folders = folders(out);
        for folder in folders.iter_mut().filter(|folder| folder.selectable) {
            let Ok(mailbox) = Mailbox::try_from(folder.native.clone()) else {
                continue;
            };
            let command = CommandBody::Status {
                mailbox,
                item_names: vec![StatusDataItemName::Messages].into(),
            };
            folder.count = match session.exchange(Stage::Other, command).await {
                Ok(out) => out.data.iter().find_map(|data| match data {
                    Data::Status { items, .. } => items.iter().find_map(|item| match item {
                        StatusDataItem::Messages(count) => Some(u64::from(*count)),
                        _ => None,
                    }),
                    _ => None,
                }),
                Err(error) if session.broken => return Err(error),
                // One folder that says no does not stop the others.
                Err(error) => {
                    tracing::debug!(code = error.code.as_str(), "a folder gave no count");
                    None
                }
            };
        }
        Ok(folders)
    }

    fn list_messages<'a>(
        &'a self,
        folder: &'a Folder,
        query: ListQuery,
    ) -> BoxStream<'a, Result<ListItem, MailError>> {
        let listing = Listing {
            source: self,
            folder,
            query,
            left: None,
            ready: VecDeque::new(),
            reopened: 0,
            done: false,
        };
        Box::pin(stream::unfold(listing, |mut listing| async move {
            let item = listing.next().await?;
            Some((item, listing))
        }))
    }

    async fn open(&self, folder: &Folder, at: &SourceRef) -> Result<Opened, MailError> {
        let parts = at.0.split_once(':');
        let parts = parts.and_then(|(v, uid)| Some((v.parse().ok()?, uid.parse().ok()?)));
        let (uidvalidity, uid): (u32, NonZeroU32) =
            parts.ok_or_else(|| error(ErrorClass::Rejected, "imap:protocol-error"))?;
        let mut slot = self.slot().await;
        let session = slot.session().await?;
        enter(session, &folder.native, uidvalidity).await?;
        let (flags, bytes) = read(session, uid).await?;
        Ok(Opened {
            raw: RawMessage(bytes),
            flags,
            labels: Vec::new(),
        })
    }
}
