//! The mailbox as folders. Gmail has labels, and a message can have many or none, so each message
//! gets one place (G-27).

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{Arc, MutexGuard, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD},
};
use emaigrator_core::{
    Attachments, ErrorClass, Flags, Folder, FolderPath, FolderRole, IdentityKey, ItemKind,
    ListItem, ListQuery, MailError, MailSource, MessageMeta, Opened, Probe, RawMessage, Side,
    SourceCaps, SourceRef, Window,
};
use futures_core::stream::BoxStream;
use futures_util::{StreamExt as _, stream};
use serde::{Deserialize, de::DeserializeOwned};
use time::OffsetDateTime;
use tokio::{
    sync::Mutex,
    time::{Instant, sleep},
};

use super::{Call, Client, mail_error, no_answer};
use crate::{
    BaseUrls, Endpoint, Pacer, Waits,
    content_key::{content_key, files_of, head, is_outside, one_line, unfolded},
    graph::encode,
    http::{Http, NoAnswer, Reply},
    imap::path_from,
    patience::{
        Given, HELD, HERE, Held, Known, OTHERS, Others, ask_others, failed, is_doubt, is_there,
    },
};

/// The system labels that hold mail. The first one that a message has is its place (D-9).
pub(super) const SYSTEM: [(&str, FolderRole); 5] = [
    ("TRASH", FolderRole::Trash),
    ("SPAM", FolderRole::Junk),
    ("DRAFT", FolderRole::Drafts),
    ("SENT", FolderRole::Sent),
    ("INBOX", FolderRole::Inbox),
];
/// Not mail: an old conversation.
pub(super) const CHAT: &str = "CHAT";
/// Not a label: the place of mail without one. No label of a user has such an id.
const ARCHIVE: &str = "ARCHIVE";
/// Lists of ids that are read at the same time. The pacer lets no more through.
pub(super) const LISTS: usize = 4;
/// A longer wait is worth a line in every log.
const LONG: Duration = Duration::from_mins(1);
/// Ten million messages. No list goes on for ever.
const PAGES: usize = 20_000;

#[derive(Deserialize)]
struct Labels {
    /// No default: an answer without them would move all mail to `Archive`.
    labels: Vec<Label>,
}

#[derive(Deserialize)]
pub(super) struct Label {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "type")]
    kind: Option<String>,
}

/// A label of Google that says nothing about the place of a message.
pub(super) fn is_mark(id: &str) -> bool {
    ["IMPORTANT", "STARRED", "UNREAD", CHAT].contains(&id) || id.starts_with("CATEGORY_")
}

impl Label {
    pub(super) fn is_of_the_user(&self) -> bool {
        let id = self.id.as_str();
        self.kind.as_deref() != Some("system")
            && !SYSTEM.iter().any(|(system, _)| *system == id)
            && !is_mark(id)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page {
    /// Google leaves it out when the page is empty, also when more pages follow.
    #[serde(default)]
    pub messages: Vec<Named>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Named {
    pub id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Profile {
    messages_total: u64,
    /// The number of the last change of the mailbox.
    pub history_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answer<'a> {
    id: String,
    /// Google leaves it out when there is none.
    #[serde(default)]
    label_ids: Vec<String>,
    /// Milliseconds since 1970.
    internal_date: Option<String>,
    size_estimate: Option<u64>,
    #[serde(default)]
    payload: Payload,
    /// Not `Option`: that one would copy the text, and a message can have 50 MB.
    #[serde(borrow, default)]
    raw: Cow<'a, str>,
}

#[derive(Deserialize, Default)]
struct Payload {
    #[serde(default)]
    headers: Vec<Header>,
}

#[derive(Deserialize)]
struct Header {
    name: String,
    value: String,
}

/// One message as one request gave it.
pub(super) struct Read {
    pub labels: Vec<String>,
    received_at: Option<OffsetDateTime>,
    size: Option<u64>,
    /// The header block, or the whole message when it was asked for.
    pub text: RawMessage,
}

pub(super) fn lost() -> MailError {
    no_answer(NoAnswer::Lost)
}

/// An answer that cannot be read is as good as a lost one.
pub(super) fn parse<'a, T: Deserialize<'a>>(reply: &'a Reply) -> Result<T, MailError> {
    serde_json::from_slice(&reply.body).map_err(|_| lost())
}

/// Base64url, with or without `=`. `+` and `/` are accepted too (MAIL-G27).
fn decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=');
    let bytes = URL_SAFE_NO_PAD.decode(text);
    let bytes = bytes.or_else(|_| STANDARD_NO_PAD.decode(text)).ok()?;
    (!bytes.is_empty()).then_some(bytes)
}

/// A header block that the shared parser reads.
fn block(headers: &[Header]) -> Vec<u8> {
    let mut out = Vec::new();
    for Header { name, value } in headers {
        out.extend(one_line(name.as_bytes()));
        out.extend_from_slice(b": ");
        out.extend(unfolded(value.as_bytes()));
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out
}

/// `/` parts the names. PostgreSQL refuses U+0000.
pub(super) fn path_of(name: &str) -> FolderPath {
    let decoded = |part: &str| part.replace('\0', "\u{fffd}");
    path_from(name.as_bytes(), Some('/'), decoded)
}

/// Id, path and role of a label that can hold mail.
type Place = (String, FolderPath, FolderRole);

/// Where each message is. Made by [`GmailSource::place`].
struct Placement {
    /// Sorted, each once.
    ids: Vec<Box<str>>,
    /// For each id the index of its label in `labels`. The smallest one of all that it has.
    ranks: Vec<u32>,
    /// The ids of the labels that can hold mail, in the order that decides. The last two are `CHAT`
    /// and `ARCHIVE`.
    labels: Vec<String>,
    /// Those with mail.
    folders: Vec<Folder>,
    /// What the last window holds, by index in `ids`. One search serves all folders.
    inside: Mutex<Option<(Window, Arc<HashSet<usize>>)>>,
}

impl Placement {
    fn is_chat(&self, rank: u32) -> bool {
        self.labels[rank as usize] == CHAT
    }

    /// Which labels the folder stands for. An unknown one is an error: without it the list of the
    /// folder would be the list of the whole mailbox (MAIL-NEW-2).
    fn ranks_of(&self, folder: &Folder) -> Result<HashSet<u32>, MailError> {
        let mut ranks = HashSet::new();
        for label in folder.native.split(',') {
            let before = ranks.len();
            let same = (0..).zip(&self.labels).filter(|(_, known)| *known == label);
            ranks.extend(same.map(|(rank, _)| rank));
            if ranks.len() == before {
                // Not `Gone`: the mail of a deleted label is still in the mailbox.
                return Err(mail_error(ErrorClass::Rejected, "gmail:label-not-found"));
            }
        }
        Ok(ranks)
    }
}

/// One open mailbox. Never changes it.
pub(crate) struct GmailSource {
    pub(super) client: Client,
    /// Id and name, `None` for a label of Google. Empty before the first request.
    names: std::sync::Mutex<HashMap<String, Option<String>>>,
    placement: Mutex<Option<Arc<Placement>>>,
    /// What the listings of this session know, from any folder.
    known: std::sync::Mutex<Known<Call>>,
    pub(crate) waits: Waits,
    /// Since when Google refuses every request as too many, and whether the log says so.
    throttled: std::sync::Mutex<Option<(Instant, bool)>>,
}

impl GmailSource {
    /// Signs in, so that a wrong key or a missing right is known now. `side`: whose rights it asks for.
    pub async fn open(
        http: Arc<Http>,
        pacer: Arc<Pacer>,
        urls: &BaseUrls,
        at: &Endpoint,
        side: Side,
    ) -> Result<Self, MailError> {
        let client = Client::new(http, pacer, urls, at, side)?;
        client.sign_in.token(None).await?;
        Ok(Self {
            client,
            names: std::sync::Mutex::default(),
            placement: Mutex::default(),
            known: std::sync::Mutex::default(),
            throttled: std::sync::Mutex::default(),
            waits: Waits::default(),
        })
    }

    /// Two requests, however large the mailbox is.
    pub async fn probe(&self) -> Result<Probe, MailError> {
        let labels = self.labels().await?;
        let folders = labels.iter().filter(|label| label.is_of_the_user());
        let profile = self.profile().await?;
        Ok(Probe {
            folders: (SYSTEM.len() + folders.count()) as u64,
            messages: Some(profile.messages_total),
        })
    }

    /// The smallest question.
    pub(super) async fn profile(&self) -> Result<Profile, MailError> {
        self.json(Call::Profile, "/profile").await
    }

    /// Asks again inside a listing. Ends with `Transient` when Google answers the smallest question
    /// but not this one, and with `Unavailable` when nobody answers for `Waits::away`.
    pub(super) async fn patient<T, F>(&self, ask: impl Fn() -> F) -> Result<T, MailError>
    where
        F: Future<Output = Result<T, MailError>>,
    {
        self.after(&self.waits.again, ask).await
    }

    /// As `patient`, with these waits before the smallest question.
    async fn after<T, F>(&self, waits: &[Duration], ask: impl Fn() -> F) -> Result<T, MailError>
    where
        F: Future<Output = Result<T, MailError>>,
    {
        let (mut waits, mut failing) = (waits.iter().copied(), None);
        loop {
            let answer = ask().await;
            self.note_throttle(answer.as_ref().err());
            let error = match answer {
                Ok(answer) => return Ok(answer),
                Err(error) => error,
            };
            let wait = match error.class {
                ErrorClass::Throttled { retry_after } => {
                    // Google is there. The pacer holds the next request back for as long as it wants.
                    failing = None;
                    note_wait(&error, retry_after.unwrap_or_default());
                    continue;
                }
                ErrorClass::Transient { retry_after } => retry_after.unwrap_or_default(),
                ErrorClass::Unavailable => Duration::ZERO,
                _ => return Err(error),
            };
            let since = *failing.get_or_insert_with(Instant::now);
            let least = match waits.next() {
                Some(least) => least,
                None if error.class != ErrorClass::Unavailable && self.profile().await.is_ok() => {
                    return Err(error);
                }
                // The runner would wait as long again for a `Transient`, three times.
                None if since.elapsed() >= self.waits.away => {
                    let class = ErrorClass::Unavailable;
                    return Err(MailError { class, ..error });
                }
                None => self.waits.again[2],
            };
            let wait = wait.max(least);
            note_wait(&error, wait);
            sleep(wait).await;
        }
    }

    fn known(&self) -> MutexGuard<'_, Known<Call>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One line for each throttle that lasts, also when many requests wait for it.
    fn note_throttle(&self, error: Option<&MailError>) {
        let mut throttled = self
            .throttled
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some((error, ErrorClass::Throttled { retry_after })) = error.map(|e| (e, e.class))
        else {
            *throttled = None;
            return;
        };
        let (since, is_noted) = throttled.get_or_insert_with(|| (Instant::now(), false));
        // A long wait with a name has its line already.
        let is_named = retry_after.is_some_and(|wait| wait > LONG);
        let lasts = since.elapsed();
        if lasts > LONG && !*is_noted && !is_named {
            tracing::warn!(code = %error.code, seconds = lasts.as_secs(), "a throttle goes on");
        }
        *is_noted |= is_named || lasts > LONG;
    }

    pub(super) async fn json<T: DeserializeOwned>(
        &self,
        call: Call,
        path: &str,
    ) -> Result<T, MailError> {
        parse(&self.client.get(call, path).await?)
    }

    pub(super) async fn labels(&self) -> Result<Vec<Label>, MailError> {
        let answer: Labels = self.json(Call::Labels, "/labels").await?;
        let names = answer.labels.iter().map(|label| {
            let name = label.is_of_the_user().then(|| label.name.clone());
            (label.id.clone(), name)
        });
        *self.names.lock().unwrap_or_else(PoisonError::into_inner) = names.collect();
        Ok(answer.labels)
    }

    /// The names of those that a user made.
    async fn names_of(&self, ids: &[String]) -> Result<Vec<String>, MailError> {
        let find = || -> (Vec<String>, bool) {
            let names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
            let all = ids.iter().all(|id| names.contains_key(id));
            // A label that even a fresh list lacks is its own name (MAIL-G24).
            let name = |id| names.get(id).map_or(Some(id), Option::as_ref);
            (ids.iter().filter_map(name).cloned().collect(), all)
        };
        let (found, all) = find();
        if all {
            return Ok(found);
        }
        self.labels().await?;
        Ok(find().0)
    }

    /// Reads all pages of ids, bin and spam too. `query` begins with `&` or is empty.
    async fn ids(&self, query: &str, take: impl FnMut(Vec<Named>)) -> Result<(), MailError> {
        self.ids_in(true, query, take).await
    }

    /// `everywhere`: bin and spam too.
    pub(super) async fn ids_in(
        &self,
        everywhere: bool,
        query: &str,
        mut take: impl FnMut(Vec<Named>),
    ) -> Result<(), MailError> {
        let first = format!("/messages?includeSpamTrash={everywhere}&maxResults=500{query}");
        let mut path = first.clone();
        let mut seen = HashSet::new();
        loop {
            let page: Page = self.patient(|| self.json(Call::List, &path)).await?;
            // It becomes the reference of a message and a part of an address.
            let usable = |id: &str| {
                let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_".contains(&b);
                (1..=128).contains(&id.len()) && id.bytes().all(plain)
            };
            if !page.messages.iter().all(|message| usable(&message.id)) {
                return Err(unusable("the form of an id"));
            }
            take(page.messages);
            // Only the end of the tokens ends the list, not an empty page (MAIL-NEW-11).
            let Some(token) = page.next_page_token.filter(|token| !token.is_empty()) else {
                return Ok(());
            };
            path = format!("{first}&pageToken={}", encode(&token));
            if !seen.insert(token) {
                return Err(unusable("a page token that came before"));
            }
            if seen.len() >= PAGES {
                return Err(unusable("the number of pages"));
            }
        }
    }

    /// Where in `ids` the messages with this label are.
    async fn with_label(&self, label: &str, ids: &[Box<str>]) -> Result<Vec<usize>, MailError> {
        let mut found = Vec::new();
        let query = format!("&labelIds={}", encode(label));
        // Mail that came after the list of all is left for the next run.
        let read = self.ids(&query, |page| {
            found.extend(page.iter().filter_map(|m| position(ids, &m.id)));
        });
        match read.await {
            Ok(()) => Ok(found),
            // The user has just deleted it. Its mail has other labels or none.
            Err(error)
                if error.class == ErrorClass::Rejected
                    && !self
                        .patient(|| self.labels())
                        .await?
                        .iter()
                        .any(|l| l.id == label) =>
            {
                Ok(Vec::new())
            }
            Err(error) => Err(error),
        }
    }

    /// Reads the labels, then all ids, then the ids of each label. In this order mail that arrives
    /// meanwhile is in no folder, and never in `Archive` by mistake.
    async fn place(&self) -> Result<Placement, MailError> {
        let labels = self.patient(|| self.labels()).await?;
        let mut of_the_user: Vec<Label> =
            labels.into_iter().filter(Label::is_of_the_user).collect();
        of_the_user.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));

        let mut ids: Vec<Box<str>> = Vec::new();
        self.ids("", |page| {
            ids.extend(page.into_iter().map(|m| m.id.into_boxed_str()));
        })
        .await?;
        ids.sort_unstable();
        ids.dedup();

        let system = SYSTEM.map(|(id, role)| (id.to_owned(), FolderPath(vec![id.into()]), role));
        let made = of_the_user
            .into_iter()
            .map(|label| (label.id, path_of(&label.name), FolderRole::None));
        // Chat items without another label stand beside the mail without one, and do not count.
        let rest = [CHAT, ARCHIVE].map(|id| {
            let path = FolderPath(vec!["Archive".into()]);
            (id.to_owned(), path, FolderRole::Archive)
        });
        let places: Vec<Place> = system.into_iter().chain(made).chain(rest).collect();

        let none = places.len() - 1;
        let mut ranks = vec![u32::try_from(none).map_err(|_| lost())?; ids.len()];
        let lists = (0_u32..).zip(&places).take(none).map(|(rank, place)| {
            let list = self.with_label(&place.0, &ids);
            async move { (rank, list.await) }
        });
        // Collected first, or the compiler cannot tell how long the borrows live.
        let mut lists = stream::iter(lists.collect::<Vec<_>>()).buffer_unordered(LISTS);
        while let Some((rank, found)) = lists.next().await {
            for at in found? {
                ranks[at] = ranks[at].min(rank);
            }
        }
        drop(lists);

        let mut counts = vec![0_u64; places.len()];
        for rank in &ranks {
            counts[*rank as usize] += 1;
        }
        let chats = std::mem::take(&mut counts[none - 1]);
        if chats > 0 {
            tracing::info!(chats, "chat items are not mail and are left out");
        }
        Ok(Placement {
            folders: folders(&places, &counts),
            labels: places.into_iter().map(|(id, ..)| encode(&id)).collect(),
            ids,
            ranks,
            inside: Mutex::default(),
        })
    }

    /// The one of the last `list_folders`. A new one when this session has none, after a restart.
    async fn placement(&self) -> Result<Arc<Placement>, MailError> {
        let mut kept = self.placement.lock().await;
        if let Some(placement) = &*kept {
            return Ok(Arc::clone(placement));
        }
        let made = Arc::new(self.place().await?);
        Ok(Arc::clone(kept.insert(made)))
    }

    /// The messages that the server puts into the window. It gets a second more at each end, so
    /// the exact dates still decide. `None`: no window.
    async fn inside(
        &self,
        placement: &Placement,
        window: Window,
    ) -> Result<Option<Arc<HashSet<usize>>>, MailError> {
        // A second before 1970 has no form in a search. Without it the search is wider.
        let word = |name: &str, second: i64| (second > 0).then(|| format!("{name}:{second}"));
        let since = window.since.map(|date| date.unix_timestamp() - 1);
        let before = window.before.map(|date| date.unix_timestamp() + 1);
        let since = since.and_then(|second| word("after", second));
        let words: Vec<String> = since
            .into_iter()
            .chain(before.and_then(|second| word("before", second)))
            .collect();
        if words.is_empty() {
            return Ok(None);
        }
        let mut kept = placement.inside.lock().await;
        if let Some((of, inside)) = &*kept
            && *of == window
        {
            return Ok(Some(Arc::clone(inside)));
        }
        let mut inside = HashSet::new();
        let query = format!("&q={}", encode(&words.join(" ")));
        self.ids(&query, |page| {
            inside.extend(page.iter().filter_map(|m| position(&placement.ids, &m.id)));
        })
        .await?;
        let inside = Arc::new(inside);
        *kept = Some((window, Arc::clone(&inside)));
        Ok(Some(inside))
    }

    /// One request: `Call::Metadata` or `Call::Raw`. `Gone` only when Google says so.
    pub(super) async fn read(&self, call: Call, id: &str) -> Result<Read, MailError> {
        let is_raw = call == Call::Raw;
        let format = if is_raw { "raw" } else { "metadata" };
        let path = format!("/messages/{}?format={format}", encode(id));
        let reply = self.client.get(call, &path).await.map_err(|mut error| {
            if error.code.as_str() == "gmail:404:notFound" {
                error.class = ErrorClass::Gone;
            }
            error
        })?;
        let answer: Answer<'_> = parse(&reply)?;
        if answer.id != id {
            return Err(lost());
        }
        let text = if is_raw {
            decode(&answer.raw).ok_or_else(lost)?
        } else {
            block(&answer.payload.headers)
        };
        let date = answer.internal_date.and_then(|ms| ms.parse::<i64>().ok());
        let date = date.map(|ms| i128::from(ms) * 1_000_000);
        Ok(Read {
            labels: answer.label_ids,
            received_at: date.and_then(|ns| OffsetDateTime::from_unix_timestamp_nanos(ns).ok()),
            // MAIL-G26
            size: answer.size_estimate.or(is_raw.then_some(text.len() as u64)),
            text: RawMessage(text.into()),
        })
    }

    /// `None`: outside the window. `waits`: as in `after`. `asked` gets each request, and the last
    /// one is the one that failed.
    async fn message(
        &self,
        id: &str,
        query: ListQuery,
        waits: &[Duration],
        asked: &mut Vec<Call>,
    ) -> Result<Option<MessageMeta>, MailError> {
        // The names of the files stand only in the whole message, and that one has all the rest.
        let mut call = if query.attachments {
            Call::Raw
        } else {
            Call::Metadata
        };
        asked.push(call);
        let mut read = self.after(waits, || self.read(call, id)).await?;
        if is_outside(query.window, read.received_at) {
            return Ok(None);
        }
        let mut head = head(&read.text.0);
        let of = |id: &Option<String>| id.as_deref().and_then(IdentityKey::from_message_id);
        let mut identity = of(&head.message_id);
        if identity.is_none() && call == Call::Metadata {
            call = Call::Raw;
            asked.push(call);
            read = self.after(waits, || self.read(call, id)).await?;
            head = self::head(&read.text.0);
            identity = of(&head.message_id);
        }
        let received_at = read.received_at.or(head.date);
        Ok(Some(MessageMeta {
            at: SourceRef(id.to_owned()),
            identity: identity.unwrap_or_else(|| content_key(&read.text, received_at)),
            message_id: head.message_id,
            received_at,
            subject: head.subject,
            flags: flags(&read.labels),
            labels: self.patient(|| self.names_of(&read.labels)).await?,
            size: read.size,
            attachments: if query.attachments {
                files_of(&read.text)
            } else {
                Attachments::Unknown
            },
            kind: ItemKind::Mail,
        }))
    }
}

fn note_wait(error: &MailError, wait: Duration) {
    let (code, seconds) = (&error.code, wait.as_secs());
    if wait > LONG {
        tracing::warn!(%code, seconds, "a listing waits");
    } else {
        tracing::debug!(%code, seconds, "a listing waits");
    }
}

/// A list of ids that must not be believed.
fn unusable(what: &str) -> MailError {
    tracing::debug!(what, "a list of ids is not usable");
    lost()
}

fn position(ids: &[Box<str>], id: &str) -> Option<usize> {
    ids.binary_search_by(|known| (**known).cmp(id)).ok()
}

fn flags(labels: &[String]) -> Flags {
    let has = |label: &str| labels.iter().any(|l| l == label);
    Flags {
        seen: !has("UNREAD"),
        flagged: has("STARRED"),
        draft: has("DRAFT"),
        ..Flags::default()
    }
}

/// One folder for each path that has mail, INBOX first. `A//B` and `A/B` are one path, and mail
/// without a label shares the folder of a label `Archive`.
fn folders(places: &[Place], counts: &[u64]) -> Vec<Folder> {
    let mut folders: Vec<Folder> = Vec::new();
    let mut known: HashMap<&FolderPath, usize> = HashMap::new();
    for ((id, path, role), count) in places.iter().zip(counts) {
        let native = encode(id);
        if let Some(folder) = known.get(path).and_then(|at| folders.get_mut(*at)) {
            folder.native = format!("{},{native}", folder.native);
            folder.count = folder.count.map(|sum| sum + count);
            if folder.role == FolderRole::None {
                folder.role = *role;
            }
            continue;
        }
        known.insert(path, folders.len());
        folders.push(Folder {
            path: path.clone(),
            native,
            role: *role,
            selectable: true,
            hidden: false,
            count: Some(*count),
        });
    }
    folders.retain(|folder| folder.count != Some(0));
    folders.sort_by_key(|folder| folder.role != FolderRole::Inbox);
    folders
}

/// The messages of one folder, from the first.
struct Listing<'a> {
    source: &'a GmailSource,
    placement: Arc<Placement>,
    ranks: HashSet<u32>,
    inside: Option<Arc<HashSet<usize>>>,
    query: ListQuery,
    next: usize,
    /// Not found when they were read. Nobody has looked yet whether Google still lists them.
    lost: Vec<usize>,
    /// It does, so they are read a second time.
    shown: HashSet<usize>,
    again: VecDeque<usize>,
    /// Messages that were deleted since the ids were read.
    gone: usize,
    held: Vec<Held<usize, Call>>,
    ready: VecDeque<ListItem>,
}

impl<'a> Listing<'a> {
    async fn start(
        source: &'a GmailSource,
        folder: &Folder,
        query: ListQuery,
    ) -> Result<Self, MailError> {
        let placement = source.placement().await?;
        Ok(Self {
            source,
            ranks: placement.ranks_of(folder)?,
            inside: source.inside(&placement, query.window).await?,
            placement,
            query,
            next: 0,
            lost: Vec::new(),
            shown: HashSet::new(),
            again: VecDeque::new(),
            gone: 0,
            held: Vec::new(),
            ready: VecDeque::new(),
        })
    }

    async fn next(&mut self) -> Result<Option<ListItem>, MailError> {
        loop {
            if let Some(item) = self.ready.pop_front() {
                return Ok(Some(item));
            }
            if let Some(at) = self.again.pop_front() {
                self.take(at).await?;
            } else if self.next < self.placement.ids.len() {
                let at = self.next;
                self.next += 1;
                if self.holds(at) {
                    self.take(at).await?;
                }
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

    async fn take(&mut self, at: usize) -> Result<(), MailError> {
        let (source, placement) = (self.source, Arc::clone(&self.placement));
        let id = &placement.ids[at];
        if placement.is_chat(placement.ranks[at]) {
            self.ready.push_back(chat(id));
            return Ok(());
        }
        let waits = &source.waits.again;
        let has_proof = source.known().has_proof();
        let waits = if has_proof { &waits[..1] } else { waits };
        let mut asked = Vec::new();
        let read = source.message(id, self.query, waits, &mut asked);
        let error = match read.await {
            Ok(found) => {
                self.read_again(&asked).await?;
                let (id, asks) = (id.to_string(), asked);
                source.known().given = Some(Given { id, asks });
                self.give(found);
                return Ok(());
            }
            Err(error) => error,
        };
        if error.class == ErrorClass::Gone {
            self.read_again(&asked).await?;
            self.note_lost(at, error);
        } else if is_doubt(&error) {
            self.held.push(Held {
                what: at,
                asks: asked.pop().into_iter().collect(),
                error,
            });
            if self.held.len() >= HELD {
                self.release().await?;
            }
        } else {
            return Err(error);
        }
        Ok(())
    }

    /// Whether this message is in the folder and in the window.
    fn holds(&self, at: usize) -> bool {
        let inside = self.inside.as_ref().is_none_or(|all| all.contains(&at));
        let rank = self.placement.ranks.get(at);
        inside && rank.is_some_and(|rank| self.ranks.contains(rank))
    }

    fn give(&mut self, meta: Option<MessageMeta>) {
        let item = meta.map(|meta| ListItem::Message(Box::new(meta)));
        self.ready.extend(item);
    }

    /// A message that Google cannot give must not hold back all the others.
    fn blame(&mut self, id: &str, error: MailError) {
        self.source.known().bad.insert(id.to_owned());
        let at = SourceRef(id.to_owned());
        self.ready.push_back(ListItem::Unreadable { at, error });
    }

    /// It answered that it is not there.
    fn note_lost(&mut self, at: usize, error: MailError) {
        if self.shown.contains(&at) {
            let placement = Arc::clone(&self.placement);
            self.blame(&placement.ids[at], error);
        } else {
            self.lost.push(at);
        }
    }

    /// One that Google lists no more was deleted. The others are there, whatever it said, and nobody would hear of them.
    async fn look_for_lost(&mut self) -> Result<(), MailError> {
        let mut now = HashSet::new();
        let ids = &self.placement.ids;
        let list = self.source.ids("", |page| {
            now.extend(page.iter().filter_map(|m| position(ids, &m.id)));
        });
        list.await?;
        for at in std::mem::take(&mut self.lost) {
            if now.contains(&at) {
                self.shown.insert(at);
                self.again.push_back(at);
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
        let away = MailError {
            class,
            ..last.error.clone()
        };
        let asks = failed(&self.held);
        let has_proof = self.source.known().has_proof();
        let ask = || self.ask_for_another(&asks, away.clone());
        is_there(&self.source.waits, has_proof, ask).await?;
        self.read_again(&asks).await
    }

    /// Google has just answered these requests for another message. It may have been away before, so
    /// each message that failed at them is read once more. What fails again is unreadable.
    async fn read_again(&mut self, answered: &[Call]) -> Result<(), MailError> {
        let (source, placement) = (self.source, Arc::clone(&self.placement));
        for mut held in std::mem::take(&mut self.held) {
            if held.asks.iter().any(|ask| !answered.contains(ask)) {
                self.held.push(held);
                continue;
            }
            let id = &placement.ids[held.what];
            let (waits, mut asked) = (&source.waits.last, Vec::new());
            let read = source.message(id, self.query, waits, &mut asked).await;
            match (read, asked.pop()) {
                (Ok(found), _) => self.give(found),
                // Now at another request, and nobody knows whether that one is answered.
                (Err(error), Some(ask)) if is_doubt(&error) && !answered.contains(&ask) => {
                    held.asks.push(ask);
                    self.held.push(Held { error, ..held });
                }
                (Err(error), _) if is_doubt(&error) => self.blame(id, error),
                (Err(error), _) if error.class == ErrorClass::Gone => {
                    self.note_lost(held.what, error);
                }
                (Err(error), _) => return Err(error),
            }
        }
        Ok(())
    }

    /// `Ok` when Google answers these requests for a message that did not fail: the last one that was
    /// read well, some from all over this folder, one of each other folder. When there is no other one
    /// to ask for, the profile decides. Else `away`.
    async fn ask_for_another(&self, asks: &[Call], away: MailError) -> Result<(), MailError> {
        let (source, placement) = (self.source, &self.placement);
        let id_of = |at: &usize| placement.ids[*at].to_string();
        let is_held = |id: &str| {
            self.held
                .iter()
                .any(|held| *placement.ids[held.what] == *id)
        };
        let (given, others) = {
            let known = source.known();
            let is_free = |at: &usize| {
                let id = &placement.ids[*at];
                !placement.is_chat(placement.ranks[*at])
                    && !known.bad.contains(&**id)
                    && !is_held(id)
            };
            let free = (0..placement.ids.len()).filter(is_free);
            let (here, elsewhere): (Vec<_>, Vec<_>) = free.partition(|at| self.holds(*at));
            let mut folders = BTreeMap::<_, Vec<_>>::new();
            for at in &elsewhere {
                folders.entry(placement.ranks[*at]).or_default().push(at);
            }
            // The first ones of all folders can be bad.
            let middle = folders.values().map(|all| all[all.len() / 2]);
            let last = known.given.iter().map(|given| given.id.clone());
            // Bad messages can lie side by side.
            let apart = |all: &[usize], many: usize| all.len().div_ceil(many).max(1);
            let others = (here.iter().step_by(apart(&here, HERE)))
                .chain(middle.take(OTHERS))
                .chain(elsewhere.iter().step_by(apart(&elsewhere, OTHERS)))
                .chain(here.iter().rev().step_by(apart(&here, OTHERS)))
                .chain(here.iter().take(OTHERS));
            let others = last.filter(|id| !is_held(id)).chain(others.map(id_of));
            (known.given.clone(), others.collect::<Vec<_>>())
        };
        // Read before, and one of those that fail now.
        let has_changed = given.as_ref().is_some_and(|given| {
            is_held(&given.id) && given.asks.iter().any(|ask| asks.contains(ask))
        });
        let ask = |call, id: String| async move {
            let read = source.after(&[], || source.read(call, &id));
            read.await.map(drop)
        };
        match ask_others(stream::iter(others), asks, given.as_ref(), ask).await? {
            Others::Good(id) => {
                let asks = asks.to_vec();
                source.known().given = Some(Given { id, asks });
                Ok(())
            }
            Others::Left if !has_changed => {
                source.waits.alone().await;
                // Any answer to the smallest question is one, but not a refusal: that is no fault of a message.
                match source.patient(|| source.profile()).await {
                    Err(error) => match error.class {
                        ErrorClass::Transient { .. } => Ok(()),
                        ErrorClass::Gone | ErrorClass::Rejected => Err(away),
                        _ => Err(error),
                    },
                    Ok(_) => Ok(()),
                }
            }
            _ => Err(away),
        }
    }
}

/// Not read: nobody copies it, and a look costs as much as a look at a message.
fn chat(id: &str) -> ListItem {
    let at = SourceRef(id.to_owned());
    ListItem::Message(Box::new(MessageMeta {
        identity: IdentityKey::unreadable(&at),
        at,
        message_id: None,
        received_at: None,
        subject: None,
        flags: Flags::default(),
        labels: Vec::new(),
        size: None,
        attachments: Attachments::Unknown,
        kind: ItemKind::Other,
    }))
}

#[async_trait]
impl MailSource for GmailSource {
    fn caps(&self) -> SourceCaps {
        SourceCaps {
            flags: true,
            received_date: true,
            date_filter: true,
            counts: true,
            attachments: true,
            cheap_listing: false,
            ids_survive_moves: true,
        }
    }

    async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        let made = Arc::new(self.place().await?);
        *self.placement.lock().await = Some(Arc::clone(&made));
        Ok(made.folders.clone())
    }

    fn list_messages<'a>(
        &'a self,
        folder: &'a Folder,
        query: ListQuery,
    ) -> BoxStream<'a, Result<ListItem, MailError>> {
        Box::pin(stream::try_unfold(None, move |listing| async move {
            let mut listing = match listing {
                Some(listing) => listing,
                None => Listing::start(self, folder, query).await?,
            };
            let item = listing.next().await?;
            Ok(item.map(|item| (item, Some(listing))))
        }))
    }

    fn list_refs<'a>(&'a self, folder: &'a Folder) -> BoxStream<'a, Result<SourceRef, MailError>> {
        let refs = async move {
            let placement = self.placement().await?;
            let ranks = placement.ranks_of(folder)?;
            let mut refs = Vec::new();
            for (id, rank) in placement.ids.iter().zip(&placement.ranks) {
                if ranks.contains(rank) && !placement.is_chat(*rank) {
                    refs.push(Ok(SourceRef(id.to_string())));
                }
            }
            Ok(refs)
        };
        let all = |refs: Result<Vec<_>, MailError>| refs.unwrap_or_else(|error| vec![Err(error)]);
        Box::pin(stream::once(refs).flat_map(move |refs| stream::iter(all(refs))))
    }

    async fn open(&self, _folder: &Folder, at: &SourceRef) -> Result<Opened, MailError> {
        let read = self.read(Call::Raw, &at.0).await?;
        Ok(Opened {
            flags: flags(&read.labels),
            labels: self.names_of(&read.labels).await?,
            raw: read.text,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_is_read_in_every_form_of_base64() {
        // Bytes that need `-` and `_`, at every length of the last group.
        for text in [
            &b"\xfb\xff\xfe\xfb"[..],
            b"\xfb\xff\xfe\xfb\xff",
            b"\xfb\xff\xfe",
        ] {
            let bare = URL_SAFE_NO_PAD.encode(text);
            let padded = format!("{bare}{}", "=".repeat((4 - bare.len() % 4) % 4));
            for form in [&bare, &padded, &bare.replace('-', "+").replace('_', "/")] {
                assert_eq!(decode(form).as_deref(), Some(text), "{form}");
            }
        }
        assert_eq!(decode("SGk").as_deref(), Some(&b"Hi"[..]));
        for broken in ["", "=", "S", "SGk$", "SG k"] {
            assert_eq!(decode(broken), None, "{broken}");
        }
    }
}
