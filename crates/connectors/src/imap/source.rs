//! The mailbox: folders, the listing and one message.

use std::{
    collections::{HashSet, VecDeque},
    num::NonZeroU32,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use bytes::Bytes;
use emaigrator_core::{
    Attachments, ErrorClass, Flags, Folder, IdentityKey, ItemKind, ListItem, ListQuery, MailError,
    MailSource, MessageMeta, Opened, RawMessage, SourceCaps, SourceRef, Window,
};
use futures_core::stream::BoxStream;
use futures_util::stream;
use io_imap::{
    send::ImapSendOutput,
    types::{
        command::CommandBody,
        core::{IString, Vec1},
        datetime::NaiveDate,
        extensions::namespace::Namespace,
        fetch::{MessageDataItemName, Section},
        mailbox::{ListMailbox, Mailbox},
        response::{Code, Data},
        search::SearchKey,
        sequence::{Sequence, SequenceSet},
        status::{StatusDataItem, StatusDataItemName},
    },
};
use secrecy::{ExposeSecret as _, SecretString};
use time::{Date, OffsetDateTime, UtcOffset};
use tokio::{
    sync::{Mutex, MutexGuard, OnceCell},
    time::{Instant, timeout_at},
};

use super::{
    Dialer, Limits,
    client::{Selected, Session, Stage, TRANSIENT, error},
    parse::{self, Record, Records, is_unreadable, lost_a_search, records},
};
use crate::{
    Pacer,
    content_key::{content_key, files_of, head, is_outside},
};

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
    /// Asked once.
    spaces: OnceCell<Spaces>,
}

/// The one session, for one caller at a time.
pub(super) struct Slot<'a> {
    source: &'a ImapSource,
    session: MutexGuard<'a, Option<Session>>,
}

/// Also when the caller gives up in the middle of a command.
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Slot<'_> {
    /// Gives up a session that must not be used again, and its permit.
    fn clear(&mut self) {
        if self.session.as_ref().is_some_and(|session| session.broken) {
            *self.session = None;
        }
    }

    pub(super) async fn session(&mut self) -> Result<&mut Session, MailError> {
        self.clear();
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

pub(super) fn reference(uidvalidity: u32, uid: NonZeroU32) -> SourceRef {
    SourceRef(format!("{uidvalidity}:{uid}"))
}

fn gone() -> MailError {
    error(ErrorClass::Gone, "imap:message-gone")
}

/// The message came without a part that every message has. The session is fine.
pub(super) fn incomplete() -> MailError {
    error(TRANSIENT, "imap:protocol-error")
}

/// `EXAMINE`, never `SELECT`: the server itself refuses every change.
pub(super) async fn examine(session: &mut Session, native: &str) -> Result<Selected, MailError> {
    let refused = || error(ErrorClass::Rejected, "imap:command-no");
    if is_unreadable(native) {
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
pub(super) async fn enter(
    session: &mut Session,
    native: &str,
    uidvalidity: u32,
) -> Result<(), MailError> {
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

pub(super) async fn fetch(
    session: &mut Session,
    stage: Stage,
    uids: &[NonZeroU32],
    items: Vec<MessageDataItemName<'static>>,
) -> Result<Records, MailError> {
    let sequence_set = set_of(uids).ok_or_else(incomplete)?;
    let command = CommandBody::Fetch {
        sequence_set,
        macro_or_item_names: items.into(),
        uid: true,
        modifiers: Vec::new(),
    };
    let out = session.exchange(stage, command).await?;
    Ok(records(out))
}

/// One message. `Gone` only when the server had nothing to say about it.
pub(super) async fn fetch_one(
    session: &mut Session,
    stage: Stage,
    uid: NonZeroU32,
    items: Vec<MessageDataItemName<'static>>,
) -> Result<Record, MailError> {
    let mut answer = fetch(session, stage, &[uid], items).await?;
    let missing = || if answer.unread { incomplete() } else { gone() };
    answer.found.remove(&uid).ok_or_else(missing)
}

pub(super) fn body(section: Option<Section<'static>>) -> MessageDataItemName<'static> {
    MessageDataItemName::BodyExt {
        section,
        partial: None,
        peek: true,
    }
}

/// Flags and body of a message, in one command.
async fn read(session: &mut Session, uid: NonZeroU32) -> Result<(Flags, Bytes), MailError> {
    use MessageDataItemName::{Flags, Uid};

    let items = vec![Uid, Flags, body(None)];
    let record = fetch_one(session, Stage::Body, uid, items).await?;
    let flags = record.flags.ok_or_else(incomplete)?;
    let bytes = record.body.ok_or_else(incomplete)?;
    Ok((flags, bytes))
}

pub(super) struct Searched {
    /// Sorted, each once.
    pub uids: Vec<NonZeroU32>,
    /// `false`: the server said OK and nothing else.
    answered: bool,
    /// Messages that the server took out of the folder meanwhile.
    removed: usize,
}

pub(super) async fn search(
    session: &mut Session,
    keys: Vec<SearchKey<'static>>,
) -> Result<Searched, MailError> {
    let command = CommandBody::Search {
        charset: None,
        criteria: Vec1::try_from(keys).unwrap_or_else(|_| Vec1::from(SearchKey::All)),
        uid: true,
    };
    let out = session.exchange(Stage::Other, command).await?;
    if lost_a_search(&out) {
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

/// Those of the messages that are not in the folder any more. Only an answer with its line can say
/// that; without one, all are there.
async fn vanished(
    session: &mut Session,
    uids: &[NonZeroU32],
) -> Result<HashSet<NonZeroU32>, MailError> {
    let Some(set) = set_of(uids) else {
        return Ok(HashSet::new());
    };
    let there = match search(session, vec![SearchKey::Uid(set)]).await {
        Ok(found) if found.answered => found.uids,
        Err(error) if must_end(session, &error) => return Err(error),
        Ok(_) | Err(_) => return Ok(HashSet::new()),
    };
    let is_gone = |uid: &NonZeroU32| there.binary_search(uid).is_err();
    Ok(uids.iter().copied().filter(is_gone).collect())
}

/// The error is about the session and not about the message that was asked for.
fn must_end(session: &Session, error: &MailError) -> bool {
    session.broken || error.class == ErrorClass::Unavailable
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

/// A new session may help.
pub(super) fn is_passing(error: &MailError) -> bool {
    error.class == ErrorClass::Unavailable
        || [
            "imap:connection-lost",
            "imap:timeout",
            "imap:protocol-error",
        ]
        .contains(&error.code.as_str())
}

/// What a listing still has to do.
struct Left {
    uidvalidity: u32,
    uids: VecDeque<NonZeroU32>,
    /// How many of the UIDs go into the next set, and into the ones after it. The last comes first.
    sets: Vec<usize>,
    /// The server gave at least one set.
    answered: bool,
    /// Messages that the server refused, while it had given none.
    refused: VecDeque<Result<ListItem, MailError>>,
}

impl Left {
    fn next_set(&mut self) -> Vec<NonZeroU32> {
        if self.sets.is_empty() {
            self.sets.push(self.uids.len().min(SET));
        }
        let count = self.sets.last().copied().unwrap_or_default();
        self.uids.iter().take(count).copied().collect()
    }

    /// One bad message makes a server refuse the whole set. The halves show which one it is.
    fn split_set(&mut self) {
        if let Some(count) = self.sets.pop() {
            self.sets.extend([count / 2, count.div_ceil(2)]);
        }
    }

    fn took_one(&mut self) {
        self.uids.pop_front();
        if let Some(count) = self.sets.last_mut() {
            *count = count.saturating_sub(1);
        }
        self.sets.pop_if(|count| *count == 0);
    }
}

pub(super) struct Listing<'a> {
    source: &'a ImapSource,
    folder: &'a Folder,
    query: ListQuery,
    /// `false`: a message without a Message-ID gets a key of its number, and no body is read.
    bodies: bool,
    /// `None` before the search.
    left: Option<Left>,
    ready: VecDeque<Result<ListItem, MailError>>,
    /// Messages that were deleted since the search.
    gone: usize,
    reopened: u32,
    done: bool,
}

impl Listing<'_> {
    pub(super) async fn next(&mut self) -> Option<Result<ListItem, MailError>> {
        loop {
            if let Some(item) = self.ready.pop_front() {
                return Some(item);
            }
            if self.done {
                if self.gone > 0 {
                    tracing::info!(gone = self.gone, "messages were deleted during the listing");
                }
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
        let Some(left) = &mut self.left else {
            self.left = Some(find(session, &self.folder.native, self.query.window).await?);
            return Ok(());
        };
        let set = left.next_set();
        if set.is_empty() {
            self.done = true;
            return Ok(());
        }
        let entered = enter(session, &self.folder.native, left.uidvalidity).await;
        entered.map_err(|mut error| {
            // The listing is void, but a new one can work.
            if error.code.as_str() == "imap:uidvalidity-changed" {
                error.class = TRANSIENT;
            }
            error
        })?;
        let mut items = {
            use MessageDataItemName::{Envelope, Flags, InternalDate, Rfc822Size, Uid};
            vec![Uid, Flags, InternalDate, Rfc822Size, Envelope]
        };
        if self.query.attachments {
            items.push(MessageDataItemName::BodyStructure);
        }
        let mut found = match fetch(session, Stage::Fetch, &set, items).await {
            Ok(answer) => answer.found,
            Err(error) if error.class != ErrorClass::Rejected => return Err(error),
            Err(error) => {
                let [uid] = set[..] else {
                    left.split_set();
                    return Ok(());
                };
                let at = reference(left.uidvalidity, uid);
                left.took_one();
                // A whole set, one by one, and not one message: no right to read this folder.
                if !left.answered && left.sets.is_empty() {
                    return Err(error);
                }
                left.refused
                    .push_back(Ok(ListItem::Unreadable { at, error }));
                if left.answered {
                    self.ready.append(&mut left.refused);
                }
                return Ok(());
            }
        };
        left.answered = true;
        self.ready.append(&mut left.refused);
        // The server left some out, or their line cannot be read. Those are asked for one by one.
        let silent: Vec<_> = set
            .iter()
            .filter(|uid| !found.contains_key(uid))
            .copied()
            .collect();
        let gone = vanished(session, &silent).await?;
        for uid in set {
            if gone.contains(&uid) {
                self.gone += 1;
                left.took_one();
                continue;
            }
            let at = reference(left.uidvalidity, uid);
            let record = found.remove(&uid).unwrap_or_default();
            let how = (self.query, self.bodies);
            let mut item = message(session, uid, record, how, at.clone()).await;
            if item.as_ref().is_err_and(|e| e.class == ErrorClass::Gone) {
                // The search had named it. So it was deleted a moment ago, or something is wrong.
                item = if vanished(session, &[uid]).await?.is_empty() {
                    Err(incomplete())
                } else {
                    self.gone += 1;
                    Ok(None)
                };
            }
            match item {
                Ok(Some(meta)) => {
                    self.ready.push_back(Ok(ListItem::Message(Box::new(meta))));
                }
                Ok(None) => {}
                Err(error) if must_end(session, &error) => return Err(error),
                Err(error) => self.ready.push_back(Ok(ListItem::Unreadable { at, error })),
            }
            left.took_one();
        }
        Ok(())
    }
}

/// `EXAMINE` and the search. Without dates the search must show at least the messages that the
/// folder says it has (MAIL-S16).
async fn find(session: &mut Session, native: &str, window: Window) -> Result<Left, MailError> {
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
            return Ok(Left {
                uidvalidity: folder.uidvalidity,
                uids: found.uids.into(),
                sets: Vec::new(),
                answered: false,
                refused: VecDeque::new(),
            });
        }
    }
    Err(error(TRANSIENT, "imap:short-listing"))
}

/// One message of the listing. `None`: outside the window.
pub(super) async fn message(
    session: &mut Session,
    uid: NonZeroU32,
    mut record: Record,
    (query, bodies): (ListQuery, bool),
    at: SourceRef,
) -> Result<Option<MessageMeta>, MailError> {
    if is_outside(query.window, record.received_at) {
        return Ok(None);
    }
    if record.header.is_none() {
        use MessageDataItemName::{Flags, InternalDate, Rfc822Size, Uid};
        let header = body(Some(Section::Header(None)));
        let items = vec![Uid, Flags, InternalDate, Rfc822Size, header];
        record.merge(fetch_one(session, Stage::Fetch, uid, items).await?);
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
    if identity.is_none() && !bodies {
        identity = Some(IdentityKey::unreadable(&at));
    }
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
            raw.as_ref().map_or(Attachments::Unknown, files_of)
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

/// Every folder, as the server names them.
pub(super) async fn list(session: &mut Session) -> Result<ImapSendOutput, MailError> {
    let (Ok(reference), Ok(all)) = (Mailbox::try_from(""), IString::try_from("*")) else {
        return Err(session.nonsense());
    };
    let command = CommandBody::List {
        reference,
        mailbox_wildcard: ListMailbox::String(all),
    };
    session.exchange(Stage::List, command).await
}

/// What `NAMESPACE` tells: the prefixes, as they came. Empty when the server cannot tell.
#[derive(Default)]
pub(super) struct Spaces {
    /// Prefix and separator of the first one of ours.
    pub first: Option<(String, Option<char>)>,
    own: Vec<Vec<u8>>,
    of_others: Vec<Vec<u8>>,
}

impl Spaces {
    /// Where one prefix is below another one, the longer one counts. Cyrus gives the folders of all an
    /// empty one: then only what is below a prefix of ours is ours, unless the server tells none.
    pub(super) fn is_of_others(&self, name: &[u8]) -> bool {
        let longest = |prefixes: &[Vec<u8>]| {
            let fitting = prefixes.iter().filter(|prefix| name.starts_with(prefix));
            fitting.map(Vec::len).max()
        };
        let ours = longest(&self.own).or(self.own.is_empty().then_some(0));
        longest(&self.of_others) > ours
    }

    /// Takes the folders of others out of a list, and gives them. Before the roles are given: else the
    /// mark of their folder hides the name of ours. `with_top`: also the folder above them, as `user`
    /// above `user/ann`. At a destination it stays: the person can have a folder with that name.
    pub(super) fn take_others(
        &self,
        out: &mut ImapSendOutput,
        with_top: bool,
    ) -> Vec<Data<'static>> {
        let is_theirs = |data: &mut Data<'_>| match data {
            Data::List {
                mailbox: Mailbox::Other(name),
                delimiter,
                ..
            } => {
                let separator = delimiter.filter(|_| with_top);
                let separator = separator.and_then(|it| u8::try_from(it.inner()).ok());
                let mut name = name.inner().as_ref().to_vec();
                name.extend(separator);
                self.is_of_others(&name)
            }
            _ => false,
        };
        out.data.extract_if(.., is_theirs).collect()
    }
}

/// Asks what the server can do when it did not say so with the sign-in. Only one that has the word
/// gets the command: another one may do anything with it (MAIL-I23).
pub(super) async fn namespace(session: &mut Session) -> Result<Spaces, MailError> {
    if session.capabilities.is_empty() {
        let asked = session.exchange(Stage::Other, CommandBody::Capability);
        let told = asked.await?.data.into_iter().filter_map(|data| match data {
            Data::Capability(words) => Some(words),
            _ => None,
        });
        session.capabilities = told.flatten().collect();
    }
    // The library reads this word as one that it does not know.
    let mut words = session.capabilities.iter().map(ToString::to_string);
    if !words.any(|word| word.eq_ignore_ascii_case("NAMESPACE")) {
        return Ok(Spaces::default());
    }
    let out = match session.exchange(Stage::Other, CommandBody::Namespace).await {
        Err(refused) if refused.code.as_str() == "imap:command-bad" => {
            return Ok(Spaces::default());
        }
        // It can tell, only not now. Without the answer the mail of others would be copied.
        Err(refused) if refused.class == ErrorClass::Rejected => return Err(incomplete()),
        out => out?,
    };
    let told = out.data.iter().find_map(|data| match data {
        Data::Namespace {
            personal,
            other,
            shared,
        } => Some((personal, other, shared)),
        _ => None,
    });
    let Some((personal, other, shared)) = told else {
        tracing::warn!("the server does not say which folders are those of others");
        return Ok(Spaces::default());
    };
    let first = personal.first().and_then(|own| {
        let prefix = String::from_utf8(own.prefix.as_ref().to_vec()).ok()?;
        Some((prefix, own.delimiter.map(|separator| separator.inner())))
    });
    let prefix = |space: &Namespace<'_>| space.prefix.as_ref().to_vec();
    Ok(Spaces {
        first,
        own: personal.iter().map(prefix).collect(),
        of_others: other.iter().chain(shared).map(prefix).collect(),
    })
}

async fn count(session: &mut Session, native: &str) -> Result<Option<u64>, MailError> {
    let Ok(mailbox) = Mailbox::try_from(native.to_owned()) else {
        return Ok(None);
    };
    let command = CommandBody::Status {
        mailbox,
        item_names: vec![StatusDataItemName::Messages].into(),
    };
    let out = session.exchange(Stage::Count, command).await?;
    Ok(out.data.iter().find_map(|data| match data {
        Data::Status { items, .. } => items.iter().find_map(|item| match item {
            StatusDataItem::Messages(count) => Some(u64::from(*count)),
            _ => None,
        }),
        _ => None,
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
            spaces: OnceCell::new(),
        }
    }

    /// For the same mailbox with a new password.
    pub fn has_password(&self, password: &SecretString) -> bool {
        self.password.expose_secret() == password.expose_secret()
    }

    pub async fn sign_in(&self) -> Result<(), MailError> {
        self.slot().await.session().await.map(drop)
    }

    pub(super) fn listing<'a>(
        &'a self,
        folder: &'a Folder,
        query: ListQuery,
        bodies: bool,
    ) -> Listing<'a> {
        Listing {
            source: self,
            folder,
            query,
            bodies,
            left: None,
            ready: VecDeque::new(),
            gone: 0,
            reopened: 0,
            done: false,
        }
    }

    pub(super) async fn slot(&self) -> Slot<'_> {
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
            cheap_listing: true,
            ids_survive_moves: false,
        }
    }

    async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        let mut slot = self.slot().await;
        let session = slot.session().await?;
        let spaces = self.spaces.get_or_try_init(|| namespace(session)).await?;
        let mut out = list(slot.session().await?).await?;
        let theirs = spaces.take_others(&mut out, true);
        if !theirs.is_empty() {
            let prefixes = spaces.of_others.iter();
            let prefixes: Vec<_> = prefixes.map(|it| String::from_utf8_lossy(it)).collect();
            tracing::info!(
                ?prefixes,
                folders = theirs.len(),
                "folders of others are left out"
            );
        }
        let unreadable = || error(ErrorClass::Fatal, "imap:folder-list-unreadable");
        let mut folders = parse::folders(&out).ok_or_else(unreadable)?;
        // Nothing is copied from there (MAIL-I30).
        (out.data, out.skipped) = (theirs, Vec::new());
        let theirs = parse::folders(&out).ok_or_else(unreadable)?;
        folders.extend(theirs.into_iter().map(|folder| Folder {
            hidden: true,
            ..folder
        }));
        let odd = folders.iter().filter(|f| is_unreadable(&f.native)).count();
        if odd > 0 {
            tracing::warn!(folders = odd, "folders with a name that cannot be read");
        }
        let mut lost = false;
        let end = self.limits.counting.map(|time| Instant::now() + time);
        for folder in &mut folders {
            if !folder.selectable || is_unreadable(&folder.native) {
                continue;
            }
            let session = slot.session().await?;
            let counted = count(session, &folder.native);
            let counted = match end {
                // The folders that are left stay without a count.
                Some(end) => match timeout_at(end, counted).await {
                    Ok(counted) => counted,
                    Err(_) => break,
                },
                None => counted.await,
            };
            match counted {
                Ok(count) => folder.count = count,
                // The count is only a hint. A folder that says no, or that once ends the session,
                // does not stop the others.
                Err(error) => {
                    if session.broken && (lost || !is_passing(&error)) {
                        return Err(error);
                    }
                    lost |= session.broken;
                    tracing::warn!(code = error.code.as_str(), "a folder gave no count");
                }
            }
        }
        Ok(folders)
    }

    fn list_messages<'a>(
        &'a self,
        folder: &'a Folder,
        query: ListQuery,
    ) -> BoxStream<'a, Result<ListItem, MailError>> {
        let listing = self.listing(folder, query, true);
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
