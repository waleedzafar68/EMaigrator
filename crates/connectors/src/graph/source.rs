//! The mailbox as a source. It sends nothing but GET, so the right to read is enough.

use std::{
    collections::{HashSet, VecDeque},
    future, iter,
    sync::{MutexGuard, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use emaigrator_core::{
    Attachments, ErrorClass, Flags, Folder, FolderPath, IdentityKey, ItemKind, ListItem, ListQuery,
    MailError, MailSource, MessageMeta, Opened, RawMessage, SourceCaps, SourceRef, Window,
    utc_seconds,
};
use futures_core::stream::BoxStream;
use futures_util::{StreamExt as _, stream};
use reqwest::Method;
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, Error as _},
};
use serde_json::value::RawValue;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::time::{Instant, sleep};

use super::{
    Body, GraphMailbox, encode,
    folders::Page,
    mail_error, no_answer, read,
    write::{Property, filled, message, messages_of},
};
use crate::{
    content_key::{content_key, head, is_outside, unfolded},
    http::NoAnswer,
    imap::{not_too_heavy, part_equal_paths},
    patience::{
        Given, HELD, HERE, Held, Known, OTHERS, Others, ask_others, failed, is_doubt, is_there,
    },
};

/// All that a listing needs of a message. Never its body.
const FIELDS: &str = "$select=id,internetMessageId,subject,receivedDateTime,sentDateTime,isRead,isDraft,flag,categories";
/// The size of the whole message.
const SIZE: &str = "singleValueExtendedProperties($filter=id eq 'Integer 0x0E08')";
/// A longer throttle is worth a line in the log.
const LONG: Duration = Duration::from_mins(1);
/// So many messages of each folder can be asked whether somebody is there. Some of them are the ones that failed.
const FROM_EACH: usize = 2 * OTHERS;
/// The answer for a message was a page or an error text, with status 200.
const NOT_A_MESSAGE: &str = "graph:not-a-message";
/// A folder that changes all the time is looked at so many times more.
const LOOKS: usize = 5;
/// A folder holds at most 1,000,000 messages, and a page can hold fewer than were asked for.
const PAGES: usize = 100_000;

/// A message as a page of a list shows it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Listed {
    #[serde(deserialize_with = "filled")]
    id: String,
    internet_message_id: Option<String>,
    subject: Option<String>,
    received_date_time: Option<String>,
    sent_date_time: Option<String>,
    single_value_extended_properties: Option<Vec<Property>>,
    #[serde(flatten)]
    state: State,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    is_read: Option<bool>,
    is_draft: Option<bool>,
    flag: Option<Flag>,
    categories: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Flag {
    flag_status: Option<String>,
}

#[derive(Deserialize)]
struct Named {
    #[serde(deserialize_with = "filled")]
    id: String,
}

/// `listed`: `None` when only the id is known.
struct Found {
    id: String,
    listed: Option<Listed>,
}

/// One message with something odd must not make its whole page unreadable.
impl<'de> Deserialize<'de> for Found {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(from)?;
        if let Ok(listed) = serde_json::from_str::<Listed>(raw.get()) {
            return Ok(Self {
                id: listed.id.clone(),
                listed: Some(listed),
            });
        }
        let named: Named = serde_json::from_str(raw.get()).map_err(D::Error::custom)?;
        Ok(Self {
            id: named.id,
            listed: None,
        })
    }
}

/// The requests that a listing makes for one message.
#[derive(Clone, Copy, PartialEq)]
enum Ask {
    Fields,
    Bytes,
    Files,
}

/// What the listings of this session know.
#[derive(Default)]
pub(super) struct Listings {
    known: Known<Ask>,
    /// The folders with mail of the last list.
    folders: Vec<String>,
    /// Microsoft 365 refuses the question for the size.
    without_size: bool,
}

impl State {
    fn flags(&self) -> Flags {
        let status = self.flag.as_ref().and_then(|f| f.flag_status.as_deref());
        Flags {
            seen: self.is_read.unwrap_or(false),
            flagged: status == Some("flagged"),
            draft: self.is_draft.unwrap_or(false),
            ..Flags::default()
        }
    }
}

impl Listed {
    /// Without a received date, the one of the sender.
    fn date(&self) -> Option<OffsetDateTime> {
        let date = |text: &Option<String>| OffsetDateTime::parse(text.as_deref()?, &Rfc3339).ok();
        date(&self.received_date_time).or_else(|| date(&self.sent_date_time))
    }

    /// Read by the rule of every other source, so that each of them gives the same key.
    fn message_id(&self) -> Option<String> {
        let mut header = b"Message-ID: ".to_vec();
        header.extend(unfolded(self.internet_message_id.as_ref()?.as_bytes()));
        header.extend(b"\r\n\r\n");
        head(&header).message_id
    }

    fn size(&self) -> Option<u64> {
        let properties = self.single_value_extended_properties.as_deref()?;
        properties.first()?.value.as_ref()?.parse().ok()
    }
}

/// Asks again inside a listing: after a throttle as often as it takes, else after each of `waits`.
async fn patient<T, F>(waits: &[Duration], ask: impl Fn() -> F) -> Result<T, MailError>
where
    F: Future<Output = Result<T, MailError>>,
{
    let mut waits = waits.iter();
    let (mut throttled, mut noted) = (None, false);
    loop {
        let error = match ask().await {
            Ok(answer) => return Ok(answer),
            Err(error) => error,
        };
        match error.class {
            // The pacer holds the next request back for as long as the server wants.
            ErrorClass::Throttled { retry_after } => {
                let since = throttled.get_or_insert_with(Instant::now).elapsed();
                let wait = since.max(retry_after.unwrap_or_default());
                if wait > LONG && !noted {
                    noted = true;
                    tracing::warn!(code = %error.code, seconds = wait.as_secs(), "a listing waits for a throttle");
                }
            }
            ErrorClass::Transient { retry_after } => {
                let Some(least) = waits.next() else {
                    return Err(error);
                };
                sleep(retry_after.unwrap_or_default().max(*least)).await;
            }
            _ => return Err(error),
        }
    }
}

/// The value of `$filter` for a window, with its name.
fn filter(window: Window) -> String {
    let part = |date: Option<OffsetDateTime>, operator: &str| {
        let date = date.map_or_default(utc_seconds);
        (!date.is_empty()).then(|| format!("receivedDateTime {operator} {date}"))
    };
    // The server counts whole seconds. A part of one makes the search wider, and the exact dates
    // still decide.
    let before = window.before.map(|date| {
        let next = || date.checked_add(time::Duration::SECOND);
        (date.nanosecond() > 0).then(next).flatten().unwrap_or(date)
    });
    let parts: Vec<_> = part(window.since, "ge")
        .into_iter()
        .chain(part(before, "lt"))
        .collect();
    if parts.is_empty() {
        return String::new();
    }
    format!("&$filter={}", encode(&parts.join(" and ")))
}

/// The paths are by the rules of every source: no two are the same, and the database can take each of them. Hidden
/// folders come last and as they are: programs keep their own things there, so nobody copies them.
fn by_the_rules(folders: Vec<Folder>) -> Vec<Folder> {
    let (hidden, shown): (Vec<_>, Vec<_>) = folders.into_iter().partition(|folder| folder.hidden);
    let named = shown.into_iter().map(|mut folder| {
        let id = folder.native.clone().into_bytes();
        folder.path = FolderPath(not_too_heavy(folder.path.0.into_iter(), &id));
        (id, folder)
    });
    let mut named: Vec<_> = named.collect();
    part_equal_paths(&mut named);
    let shown = named.into_iter().map(|(_, folder)| folder);
    shown.chain(hidden).collect()
}

impl GraphMailbox {
    fn listings(&self) -> MutexGuard<'_, Listings> {
        self.listings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Gone` only when Microsoft 365 says so. A 404 without its code is as good as no answer.
    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, MailError> {
        let reply = self.call(Method::GET, path, Body::Empty).await;
        read(&reply.map_err(gone)?)
    }

    async fn bytes_of(&self, id: &str) -> Result<RawMessage, MailError> {
        let path = format!("{}/$value", message(id));
        let reply = self.call(Method::GET, &path, Body::Empty).await;
        let reply = reply.map_err(gone)?;
        // A part would be copied as the message, and so would an error text or a page of a proxy.
        if reply.status != 200 {
            return Err(no_answer(NoAnswer::Lost));
        }
        if !is_mail(&reply.body) {
            let class = ErrorClass::Transient { retry_after: None };
            return Err(mail_error(class, NOT_A_MESSAGE));
        }
        Ok(RawMessage(reply.body))
    }

    /// The part of an address that asks for the size.
    fn size_wanted(&self) -> String {
        if self.listings().without_size {
            return String::new();
        }
        format!("&$expand={}", encode(SIZE))
    }

    async fn fields_of(&self, id: &str) -> Result<Listed, MailError> {
        self.get(&format!("{}?{FIELDS}{}", message(id), self.size_wanted()))
            .await
    }

    async fn ask(&self, what: Ask, id: &str) -> Result<(), MailError> {
        patient(&[], || async {
            match what {
                Ask::Fields => self.fields_of(id).await.map(drop),
                Ask::Bytes => self.bytes_of(id).await.map(drop),
                Ask::Files => self.files_of(id).await.map(drop).map_err(gone),
            }
        })
        .await
    }

    /// Some of the messages of this folder and of others, one of each before the next ones. Every second folder gives its
    /// oldest ones, and with few folders each gives both, and each list begins at another place: bad messages can lie at
    /// the same one everywhere.
    async fn elsewhere(&self, here: &str) -> Vec<String> {
        let folders = self.listings().folders.clone();
        let others = folders.iter().filter(|id| *id != here).take(OTHERS);
        let all: Vec<_> = iter::once(here).chain(others.map(|id| &**id)).collect();
        let ends = (0..2).flat_map(|turn| (turn..).zip(&all));
        let mut found = Vec::new();
        for (n, (end, folder)) in ends.take(1 + OTHERS).enumerate() {
            let order = if end % 2 == 0 { "desc" } else { "asc" };
            let path = format!(
                "{}?$select=id&$orderby=receivedDateTime%20{order}&$top={FROM_EACH}",
                messages_of(folder)
            );
            // A folder that does not answer has no message to ask for.
            if let Ok(mut page) = patient(&[], || self.get::<Page<Named>>(&path)).await {
                let first = n % page.value.len().max(1);
                page.value.rotate_left(first);
                found.extend(page.value.into_iter().enumerate());
            }
        }
        found.sort_by_key(|(turn, _)| *turn);
        let listings = self.listings();
        let ids = found.into_iter().map(|(_, named)| named.id);
        ids.filter(|id| !listings.known.bad.contains(id)).collect()
    }

    /// Adds the ids of a folder to `ids`, and says how many pages they had.
    async fn add_ids(
        &self,
        folder: &Folder,
        window: Window,
        ids: &mut HashSet<String>,
    ) -> Result<usize, MailError> {
        let path = format!(
            "{}?$select=id&$top=1000{}",
            messages_of(&folder.native),
            filter(window)
        );
        let mut pages = Pages::new(path);
        while let Some(page) = pages.next::<Named>(self).await? {
            ids.extend(page.into_iter().map(|named| named.id));
        }
        Ok(pages.read)
    }

    /// The ids of a folder. For the reason of `look_again` they are read until they bring nothing new. One page is of one
    /// moment.
    async fn all_ids(&self, folder: &Folder, window: Window) -> Result<HashSet<String>, MailError> {
        let mut ids = HashSet::new();
        let mut pages = self.add_ids(folder, window, &mut ids).await?;
        let mut looks = 0..LOOKS;
        while pages > 1 && looks.next().is_some() {
            let before = ids.len();
            pages = self.add_ids(folder, window, &mut ids).await?;
            if ids.len() == before {
                break;
            }
        }
        Ok(ids)
    }

    /// `None`: outside the window. `asked` gets each request that the page did not save. The last one
    /// is the one that failed.
    async fn meta(
        &self,
        found: &Found,
        query: ListQuery,
        waits: &[Duration],
        asked: &mut Vec<Ask>,
    ) -> Result<Option<MessageMeta>, MailError> {
        let id = &found.id;
        let fetched;
        let listed = if let Some(listed) = &found.listed {
            listed
        } else {
            asked.push(Ask::Fields);
            fetched = patient(waits, || self.fields_of(id)).await?;
            &fetched
        };
        let received_at = listed.date();
        if is_outside(query.window, received_at) {
            return Ok(None);
        }
        let message_id = listed.message_id();
        let identity =
            if let Some(identity) = message_id.as_deref().and_then(IdentityKey::from_message_id) {
                identity
            } else {
                // Not from an id in these bytes: the server writes them anew each time, and one that it
                // made up would be another key each time.
                asked.push(Ask::Bytes);
                let raw = patient(waits, || self.bytes_of(id)).await?;
                content_key(&raw, received_at)
            };
        let attachments = if query.attachments {
            // `hasAttachments` says false for a message whose files are all inline.
            asked.push(Ask::Files);
            let files = patient(waits, || async { self.files_of(id).await.map_err(gone) });
            Attachments::Known(files.await?)
        } else {
            Attachments::Unknown
        };
        Ok(Some(MessageMeta {
            at: SourceRef(id.clone()),
            identity,
            message_id,
            received_at,
            subject: listed.subject.clone(),
            flags: listed.state.flags(),
            labels: listed.state.categories.clone().unwrap_or_default(),
            size: listed.size(),
            attachments,
            kind: ItemKind::Mail,
        }))
    }
}

fn gone(mut error: MailError) -> MailError {
    match error.code.as_str() {
        "graph:404:ErrorItemNotFound" => error.class = ErrorClass::Gone,
        "graph:404:unknown" => return no_answer(NoAnswer::Lost),
        _ => {}
    }
    error
}

/// The pages of one list. Only a missing link is the end, not an empty page.
struct Pages {
    next: Option<String>,
    read: usize,
}

impl Pages {
    fn new(first: String) -> Self {
        Self {
            next: Some(first),
            read: 0,
        }
    }

    async fn next<T: DeserializeOwned>(
        &mut self,
        of: &GraphMailbox,
    ) -> Result<Option<Vec<T>>, MailError> {
        let Some(path) = &self.next else {
            return Ok(None);
        };
        let page: Page<T> = patient(&of.waits.again, || of.get(path)).await?;
        self.read += 1;
        if page.next_link.as_ref() == Some(path) || self.read > PAGES {
            tracing::debug!("a list has no end");
            return Err(no_answer(NoAnswer::Lost));
        }
        self.next = page.next_link;
        Ok(Some(page.value))
    }
}

/// The messages of one folder, from the first.
struct Listing<'a> {
    mailbox: &'a GraphMailbox,
    folder: &'a Folder,
    query: ListQuery,
    pages: Pages,
    /// The ids of all pages so far.
    seen: HashSet<String>,
    /// How many looks at the ids are left.
    looks: usize,
    found: VecDeque<Found>,
    held: Vec<Held<Found, Ask>>,
    /// Not found when they were read. Nobody has looked yet whether the folder still shows them.
    lost: Vec<Found>,
    /// It does, so they are read a second time.
    shown: HashSet<String>,
    /// Messages that were deleted during the listing.
    gone: usize,
    ready: VecDeque<ListItem>,
}

impl<'a> Listing<'a> {
    fn new(mailbox: &'a GraphMailbox, folder: &'a Folder, query: ListQuery) -> Self {
        Self {
            mailbox,
            folder,
            query,
            pages: first_page(mailbox, folder, query.window),
            seen: HashSet::new(),
            looks: LOOKS,
            found: VecDeque::new(),
            held: Vec::new(),
            lost: Vec::new(),
            shown: HashSet::new(),
            gone: 0,
            ready: VecDeque::new(),
        }
    }

    async fn next(&mut self) -> Result<Option<ListItem>, MailError> {
        loop {
            if let Some(item) = self.ready.pop_front() {
                return Ok(Some(item));
            }
            if let Some(found) = self.found.pop_front() {
                self.take(found).await?;
            } else if let Some(page) = self.page().await? {
                for found in page {
                    // A page can show a message of the page before once more.
                    if self.seen.insert(found.id.clone()) {
                        self.found.push_back(found);
                    }
                }
            } else if self.looks > 0 {
                self.look_again().await?;
            } else if !self.held.is_empty() {
                self.release().await?;
            } else if !self.lost.is_empty() {
                self.look_for_lost().await?;
            } else {
                break;
            }
        }
        if self.gone > 0 {
            tracing::info!(gone = self.gone, "messages were deleted during the listing");
        }
        Ok(None)
    }

    async fn page(&mut self) -> Result<Option<Vec<Found>>, MailError> {
        let mailbox = self.mailbox;
        let page = self.pages.next(mailbox).await;
        let is_refused = |error: &MailError| error.code.as_str().starts_with("graph:400:");
        if self.pages.read > 0 || mailbox.listings().without_size {
            return page;
        }
        match page {
            // The documentation shows the question for the size only for a single message. Without
            // the sizes every message is still read.
            Err(error) if is_refused(&error) => {
                mailbox.listings().without_size = true;
                self.pages = first_page(mailbox, self.folder, self.query.window);
                let page = self.pages.next(mailbox).await;
                mailbox.listings().without_size = page.is_ok();
                page
            }
            page => page,
        }
    }

    /// The server counts its pages from the start of the folder
    /// (learn.microsoft.com/graph/api/user-list-messages, `$skip`). A message that leaves the folder
    /// during the listing moves the next ones forward, and one of them is then on no page. So the
    /// ids are read until they bring nothing new.
    async fn look_again(&mut self) -> Result<(), MailError> {
        let mut now = HashSet::new();
        let ids = self
            .mailbox
            .add_ids(self.folder, self.query.window, &mut now);
        ids.await?;
        self.looks -= 1;
        now.retain(|id| !self.seen.contains(id));
        if now.is_empty() {
            self.looks = 0;
        }
        self.seen.extend(now.iter().cloned());
        self.found
            .extend(now.into_iter().map(|id| Found { id, listed: None }));
        Ok(())
    }

    async fn take(&mut self, found: Found) -> Result<(), MailError> {
        let mailbox = self.mailbox;
        let waits = &mailbox.waits.again;
        let has_proof = mailbox.listings().known.has_proof();
        let waits = if has_proof { &waits[..1] } else { waits };
        let mut asked = Vec::new();
        let error = match mailbox.meta(&found, self.query, waits, &mut asked).await {
            Ok(meta) => {
                self.give(meta);
                // One that the page alone gives says nothing about the requests that failed.
                if !asked.is_empty() {
                    self.read_again(&asked).await?;
                    let (id, asks) = (found.id, asked);
                    mailbox.listings().known.given = Some(Given { id, asks });
                }
                return Ok(());
            }
            Err(error) => error,
        };
        if is_doubt(&error) {
            self.held.push(Held {
                what: found,
                asks: asked.pop().into_iter().collect(),
                error,
            });
            if self.held.len() >= HELD {
                self.release().await?;
            }
            return Ok(());
        }
        self.note_lost(found, error)
    }

    fn give(&mut self, meta: Option<MessageMeta>) {
        let item = meta.map(|meta| ListItem::Message(Box::new(meta)));
        self.ready.extend(item);
    }

    /// What cannot be read must not hold back the others.
    fn blame(&mut self, id: String, error: MailError) {
        self.mailbox.listings().known.bad.insert(id.clone());
        let at = SourceRef(id);
        self.ready.push_back(ListItem::Unreadable { at, error });
    }

    /// Any other error is one of the mailbox, and no message is to blame.
    fn note_lost(&mut self, found: Found, error: MailError) -> Result<(), MailError> {
        if error.class != ErrorClass::Gone {
            return Err(error);
        }
        if self.shown.contains(&found.id) {
            self.blame(found.id, error);
        } else {
            self.lost.push(found);
        }
        Ok(())
    }

    /// One that the folder shows no more was deleted. The others are there, whatever the server said, and nobody would
    /// hear of them.
    async fn look_for_lost(&mut self) -> Result<(), MailError> {
        let ids = self.mailbox.all_ids(self.folder, self.query.window).await?;
        for found in std::mem::take(&mut self.lost) {
            if ids.contains(&found.id) {
                self.shown.insert(found.id.clone());
                self.found.push_back(found);
            } else {
                self.gone += 1;
            }
        }
        Ok(())
    }

    async fn release(&mut self) -> Result<(), MailError> {
        let Some(last) = self.held.last() else {
            return Ok(());
        };
        // The runner would list the folder three times more for a `Transient`.
        let class = ErrorClass::Unavailable;
        let away = match last.error.code.as_str() {
            // It is about one message, and here nobody gives any.
            NOT_A_MESSAGE => no_answer(NoAnswer::Lost).code,
            _ => last.error.code.clone(),
        };
        let away = MailError { class, code: away };
        let asks = failed(&self.held);
        let has_proof = self.mailbox.listings().known.has_proof();
        let ask = || self.ask_for_another(&asks, away.clone());
        is_there(&self.mailbox.waits, has_proof, ask).await?;
        self.read_again(&asks).await
    }

    /// Microsoft 365 has just answered these requests for another message. A break that was longer
    /// than the waits is over then, so each message that failed at them is read once more. What
    /// fails again is unreadable.
    async fn read_again(&mut self, answered: &[Ask]) -> Result<(), MailError> {
        let mailbox = self.mailbox;
        for mut held in std::mem::take(&mut self.held) {
            if held.asks.iter().any(|ask| !answered.contains(ask)) {
                self.held.push(held);
                continue;
            }
            let (waits, mut asked) = (&mailbox.waits.last, Vec::new());
            let meta = mailbox.meta(&held.what, self.query, waits, &mut asked);
            match (meta.await, asked.pop()) {
                (Ok(meta), _) => self.give(meta),
                // Now at another request, and nobody knows whether that one is answered.
                (Err(error), Some(ask)) if is_doubt(&error) && !answered.contains(&ask) => {
                    held.asks.push(ask);
                    self.held.push(Held { error, ..held });
                }
                (Err(error), _) if is_doubt(&error) => self.blame(held.what.id, error),
                (Err(error), _) => self.note_lost(held.what, error)?,
            }
        }
        Ok(())
    }

    /// `Ok` when Microsoft 365 answers these requests for a message that did not fail: the last one
    /// that it gave, or some of this folder and of other folders. The folder answers also while no
    /// message can be read, so it is asked only when no other message is left. Else `away`.
    async fn ask_for_another(&self, asks: &[Ask], away: MailError) -> Result<(), MailError> {
        let mailbox = self.mailbox;
        let is_held = |id: &String| self.held.iter().any(|held| held.what.id == *id);
        let (given, mut here) = {
            let listings = mailbox.listings();
            let known = &listings.known;
            let free = |id: &&String| !is_held(id) && !known.bad.contains(*id);
            // A set has no order, so they come from all over the folder.
            let here = self.seen.iter().filter(free).take(OTHERS).cloned();
            (known.given.clone(), here.collect::<Vec<_>>())
        };
        // Read before, and one of those that fail now.
        let has_changed = given.as_ref().is_some_and(|given| {
            is_held(&given.id) && given.asks.iter().any(|ask| asks.contains(ask))
        });
        let last = given.as_ref().map(|given| given.id.clone());
        let last = last.filter(|id| !is_held(id));
        let rest = here.split_off(here.len().min(HERE));
        let elsewhere = stream::once(mailbox.elsewhere(&self.folder.native));
        let elsewhere = elsewhere.flat_map(stream::iter);
        let others = stream::iter(last.into_iter().chain(here))
            .chain(elsewhere.filter(|id| future::ready(!is_held(id))))
            .chain(stream::iter(rest));
        let ask = |what, id: String| async move { mailbox.ask(what, &id).await };
        match ask_others(others, asks, given.as_ref(), ask).await? {
            Others::Good(id) => {
                let asks = asks.to_vec();
                mailbox.listings().known.given = Some(Given { id, asks });
                Ok(())
            }
            Others::Left if !has_changed => {
                mailbox.waits.alone().await;
                let path = format!("/mailFolders/{}?$select=id", encode(&self.folder.native));
                match patient(&[], || mailbox.get::<Named>(&path)).await {
                    Err(error) => match error.class {
                        ErrorClass::Transient { .. } | ErrorClass::Rejected => Err(away),
                        ErrorClass::Gone => Ok(()),
                        _ => Err(error),
                    },
                    Ok(_) => Ok(()),
                }
            }
            _ => Err(away),
        }
    }
}

/// A mail begins with a header, or with the line that some programs put before it. A name that begins with one of the
/// four signs below belongs to data or to a page. Old mail has blanks before the colon (RFC 5322, 4.5).
///
/// shortcut: `error: too many requests` has the form of a header; a proxy that answers so needs a rule of its own
fn is_mail(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let bytes = bytes.trim_ascii_start();
    let end = |byte: &u8| *byte == b':' || !byte.is_ascii_graphic();
    let name = bytes.iter().position(end).unwrap_or(0);
    let mut rest = bytes[name..].iter();
    let has_name = name > 0 && rest.find(|byte| !b" \t".contains(byte)) == Some(&b':');
    let is_data = matches!(bytes, [b'{' | b'[' | b'<' | b'"', ..]);
    bytes.starts_with(b"From ") || has_name && !is_data
}

fn first_page(mailbox: &GraphMailbox, folder: &Folder, window: Window) -> Pages {
    Pages::new(format!(
        "{}?{FIELDS}{}{}&$orderby=receivedDateTime%20asc&$top=100",
        messages_of(&folder.native),
        mailbox.size_wanted(),
        filter(window)
    ))
}

#[async_trait]
impl MailSource for GraphMailbox {
    fn caps(&self) -> SourceCaps {
        SourceCaps {
            flags: true,
            received_date: true,
            date_filter: true,
            counts: true,
            attachments: true,
            cheap_listing: true,
            ids_survive_moves: true,
        }
    }

    /// Read anew each time: the check at the end must see a folder that has come since.
    async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        let folders = by_the_rules(self.read_tree(None).await?.folders());
        let shown = folders.iter().filter(|folder| !folder.hidden);
        let with_mail = shown.filter(|folder| folder.count != Some(0));
        self.listings().folders = with_mail.map(|folder| folder.native.clone()).collect();
        Ok(folders)
    }

    fn list_messages<'a>(
        &'a self,
        folder: &'a Folder,
        query: ListQuery,
    ) -> BoxStream<'a, Result<ListItem, MailError>> {
        let listing = Listing::new(self, folder, query);
        Box::pin(stream::try_unfold(listing, |mut listing| async move {
            let item = listing.next().await?;
            Ok(item.map(|item| (item, listing)))
        }))
    }

    fn list_refs<'a>(&'a self, folder: &'a Folder) -> BoxStream<'a, Result<SourceRef, MailError>> {
        let refs = self.all_ids(folder, Window::default());
        Box::pin(stream::once(refs).flat_map(|refs| {
            let (ids, error) = match refs {
                Ok(ids) => (ids, None),
                Err(error) => (HashSet::new(), Some(error)),
            };
            let ids = ids.into_iter().map(|id| Ok(SourceRef(id)));
            stream::iter(ids.chain(error.map(Err)))
        }))
    }

    async fn open(&self, _folder: &Folder, at: &SourceRef) -> Result<Opened, MailError> {
        let fields = "$select=isRead,isDraft,flag,categories";
        let state: State = self.get(&format!("{}?{fields}", message(&at.0))).await?;
        Ok(Opened {
            flags: state.flags(),
            labels: state.categories.unwrap_or_default(),
            raw: self.bytes_of(&at.0).await?,
        })
    }
}
