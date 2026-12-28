//! Mail goes into the mailbox by `messages.import`. Gmail has no place for the key of the migration and changes no message, so
//! a copy is found again by its id or by its Message-ID.
//!
//! When the answer to an import is lost, the copy is looked for in two ways, because the search of Google can miss a new
//! message for some time: by the search, and in the history of the mailbox since the first try. The place in the history
//! stands in the ledger as the draft of the message, so it survives a stop. Each way alone finds the copy.
//!
//! Known limits. A message is there twice:
//! - It has no Message-ID, and an answer was lost, or the program stopped before the row had the id of the copy (R-25).
//! - Google carried an import out only after we had looked, or does not know its history any more while the search is late.
//! - Google refused it, and the person then copied it by hand under another label.
//! - A new migration of the same mailbox starts while the list of a label does not show the copy yet, or Google did not give the copy
//!   when that migration read the list.
//!
//! A message is missing and counts as copied. Its import broke off, or a limit of Google (429) put it off, and it never arrived. Then
//! other mail with its Message-ID counts as its copy:
//! - Mail that came into the mailbox under any label after our first try, and that no row holds. That can also be another message
//!   whose import Google carried out late.
//! - Mail in its folder, when Google does not know its history any more. That can be the copy of a message that failed because all
//!   answers were lost.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use async_trait::async_trait;
use bytes::Bytes;
use emaigrator_core::{
    Attachments, Attempt, DestEntry, DestId, ErrorClass, ErrorCode, Folder, FolderPath, FolderRole,
    IdentityKey, IssueType, MailDestination, MailError, MessageMeta, Part, ProviderId, RawMessage,
    WriteJournal, WriteRequest, Written, destination_limits, lower, standard_folder,
};
use futures_core::stream::BoxStream;
use futures_util::{StreamExt as _, TryFutureExt as _, future::ready, stream};
use serde::Deserialize;
use serde_json::json;
use time::{Duration, OffsetDateTime};
use tokio::sync::{MappedMutexGuard, MutexGuard as Locked};

use super::{
    Call, mail_error,
    source::{CHAT, GmailSource, LISTS, Named, Page, SYSTEM, is_mark, lost, parse, path_of},
};
use crate::{
    content_key::head,
    graph::encode,
    patience::{HERE, Others, ask_others, is_doubt},
};

/// The labels of Google that a program may not be allowed to set, and what a message gets then.
const FALLBACK: [(&str, &str); 2] = [
    ("SENT", "Sent Mail (imported)"),
    ("DRAFT", "Drafts (imported)"),
];
/// Of a message in `Archive` that has labels of its own. Without it nobody could tell that it belongs there. The source
/// takes the mail of this label for the same folder.
const ARCHIVE: &str = "Archive";
/// So long after a try the search can still miss the message.
const LATE: Duration = Duration::minutes(10);
/// Of 500 changes each.
const PAGES: usize = 1_000;

/// The note of a message whose `Date` header is not the time when it was received.
const REDATED: &str = "gmail:date-from-header";
/// The note of a message without one of its labels.
const RELABELLED: &str = "gmail:label-replaced";

/// What all open destinations of one mailbox know together: a check opens it a second time, and to read one Message-ID
/// costs 20 units.
#[derive(Default)]
pub(crate) struct Session {
    /// The Message-ID of each message that was read or written, by its id.
    known: Mutex<HashMap<String, Option<String>>>,
    /// The ids that were given to a row.
    copies: Mutex<HashSet<String>>,
    /// The labels that Google refuses: ids of its own, names of others.
    refused: Mutex<HashSet<String>>,
    /// Those of Google that it has refused for one message. That message could be bad itself.
    doubted: Mutex<HashSet<String>>,
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The labels of the user.
#[derive(Default)]
struct Names {
    /// The id of each, by the name as Google compares it.
    ids: HashMap<String, String>,
    folders: Vec<Folder>,
}

/// Google takes `a / B` for `A/b`.
fn plain(name: &str) -> String {
    let parts: Vec<_> = name.split('/').map(str::trim).collect();
    lower(&parts.join("/"))
}

impl Names {
    fn add(&mut self, id: String, name: &str) {
        self.folders
            .push(folder(&id, path_of(name), FolderRole::None));
        self.ids.insert(plain(name), id);
    }

    fn find(&self, name: &str) -> Option<&String> {
        self.ids.get(&plain(name))
    }

    /// The label that takes the place of this one, if somebody has made it.
    fn fallback(&self, label: &str) -> Option<&String> {
        self.find(fallback(label)?)
    }

    /// Whether a message with these labels is in the list of the folder.
    fn holds(&self, folder: &Folder, labels: &[String]) -> bool {
        let has = |label: &str| labels.iter().any(|known| known == label);
        match folder.native.as_str() {
            label @ ("TRASH" | "SPAM") => has(label),
            _ if has("TRASH") || has("SPAM") => false,
            "" => {
                labels.iter().all(|label| is_mark(label))
                    || self.find(ARCHIVE).is_some_and(|label| has(label))
            }
            label => has(label) || self.fallback(label).is_some_and(|label| has(label)),
        }
    }
}

fn fallback(label: &str) -> Option<&'static str> {
    let of_label = FALLBACK.iter().find(|(known, _)| *known == label);
    of_label.map(|(_, name)| *name)
}

fn folder(native: &str, path: FolderPath, role: FolderRole) -> Folder {
    Folder {
        path,
        native: native.to_owned(),
        role,
        selectable: true,
        hidden: false,
        count: None,
    }
}

/// Mail without a label of a folder.
fn archive() -> Folder {
    let path = FolderPath(vec![ARCHIVE.to_owned()]);
    folder("", path, FolderRole::Archive)
}

/// Where the history of the mailbox stood before the first try of a message, and when the last one ended. The draft has no
/// place when Google refused the last try: nothing of ours is there, and no mail that comes later is ours.
struct Start {
    history: String,
    tried: OffsetDateTime,
}

impl Start {
    fn draft(history: &str) -> DestId {
        let now = OffsetDateTime::now_utc().unix_timestamp();
        DestId(format!("history:{history}:{now}"))
    }

    fn read(draft: &DestId) -> Option<Self> {
        let (history, tried) = draft.0.strip_prefix("history:")?.split_once(':')?;
        Some(Self {
            history: history.to_owned(),
            tried: OffsetDateTime::from_unix_timestamp(tried.parse().ok()?).ok()?,
        })
    }

    fn is_recent(&self) -> bool {
        OffsetDateTime::now_utc() - self.tried < LATE
    }
}

/// What an earlier try has left.
enum Left {
    /// The copy and its labels.
    Copy(String, Vec<String>),
    /// Nothing, and the place in the history if Google still knows it.
    Nothing(Option<String>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Changes {
    #[serde(default)]
    history: Vec<Change>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    #[serde(default)]
    messages_added: Vec<Added>,
}

#[derive(Deserialize)]
struct Added {
    message: Named,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Imported {
    id: String,
    /// Google leaves an empty list out.
    #[serde(default)]
    label_ids: Vec<String>,
}

/// The label ids of a message. `lacks`: one of its labels is missing or another one stands in its place.
struct Chosen {
    ids: Vec<String>,
    lacks: bool,
}

/// The header alone: to parse a large message would take its size in memory once more.
fn header_of(message: &[u8]) -> &[u8] {
    let mut length = 0;
    for line in message.split_inclusive(|&b| b == b'\n') {
        length += line.len();
        if line == b"\r\n" || line == b"\n" {
            break;
        }
    }
    &message[..length]
}

/// Gmail shows the time of the header, or a time of its own when it cannot read one.
fn is_redated(received_at: Option<OffsetDateTime>, header: Option<OffsetDateTime>) -> bool {
    match (received_at, header) {
        (_, None) => true,
        (Some(received_at), Some(header)) => (received_at - header).abs() > Duration::DAY,
        (None, Some(_)) => false,
    }
}

fn entry_of(id: String, message_id: Option<String>) -> DestEntry {
    DestEntry {
        id: DestId(id),
        message_id,
        key: None,
        // The time that Gmail has is that of the `Date` header.
        received_at: None,
        attachments: Attachments::Unknown,
    }
}

fn identity(message_id: Option<&str>) -> Option<IdentityKey> {
    message_id.and_then(IdentityKey::from_message_id)
}

pub(crate) struct GmailDestination {
    mailbox: GmailSource,
    session: Arc<Session>,
    /// `None` before the first request.
    names: tokio::sync::Mutex<Option<Names>>,
}

impl GmailDestination {
    pub fn new(mailbox: GmailSource, session: Arc<Session>) -> Self {
        Self {
            mailbox,
            session,
            names: tokio::sync::Mutex::default(),
        }
    }

    async fn read_names(&self) -> Result<Names, MailError> {
        let mut names = Names::default();
        for label in self.mailbox.labels().await? {
            if label.is_of_the_user() {
                names.add(label.id, &label.name);
            }
        }
        Ok(names)
    }

    /// Locked for as long as the caller has it, so that two calls never make one label twice.
    async fn names(&self) -> Result<MappedMutexGuard<'_, Names>, MailError> {
        let mut names = self.names.lock().await;
        if names.is_none() {
            *names = Some(self.read_names().await?);
        }
        Ok(Locked::map(names, Option::get_or_insert_default))
    }

    /// The id of this label, and whether this call has made it. The labels above it are made first.
    async fn label(&self, names: &mut Names, parts: &[&str]) -> Result<(String, bool), MailError> {
        let mut found = (String::new(), false);
        for depth in 1..=parts.len() {
            let name = parts[..depth].join("/");
            let is_of_google = SYSTEM.iter().any(|(label, _)| *label == name);
            if depth == parts.len() || !is_of_google {
                found = self.one_label(names, &name).await?;
            }
        }
        Ok(found)
    }

    async fn one_label(&self, names: &mut Names, name: &str) -> Result<(String, bool), MailError> {
        if let Some(id) = names.find(name) {
            return Ok((id.clone(), false));
        }
        let refused = match self.mailbox.client.create_label(name).await {
            Ok(reply) => {
                let Named { id } = parse(&reply)?;
                names.add(id.clone(), name);
                return Ok((id, true));
            }
            Err(error) if error.class == ErrorClass::Rejected => error,
            Err(error) => return Err(error),
        };
        // Somebody else may have made it, or a try of ours whose answer was lost.
        *names = self.read_names().await?;
        let there = names.find(name).map(|id| (id.clone(), false));
        there.ok_or(refused)
    }

    async fn ensure(&self, names: &mut Names, path: &FolderPath) -> Result<Folder, MailError> {
        let (role, length) = standard_folder(path);
        let below = &path.segments()[length..];
        let system = SYSTEM.iter().find(|(_, of)| *of == role).map(|(id, _)| *id);
        match (system, role) {
            (Some(id), _) if below.is_empty() => {
                return Ok(folder(id, FolderPath(vec![id.to_owned()]), role));
            }
            (None, FolderRole::Archive) if below.is_empty() => return Ok(archive()),
            _ => {}
        }
        // Google knows no `Inbox/Projects`, only `INBOX/Projects`.
        let rest = if system.is_some() {
            below
        } else {
            path.segments()
        };
        let parts = system.into_iter().chain(rest.iter().map(String::as_str));
        let parts: Vec<_> = parts.collect();
        let (id, is_new) = self.label(names, &parts).await?;
        let mut folder = folder(&id, path_of(&parts.join("/")), FolderRole::None);
        // Empty, so nobody has to list it. Asked again, the answer is another one.
        folder.count = is_new.then_some(0);
        Ok(folder)
    }

    /// A label that comes with a message. `None`: Google refuses it, and it is not asked again.
    async fn extra(&self, names: &mut Names, parts: &[&str]) -> Result<Option<String>, MailError> {
        let name = parts.join("/");
        if lock(&self.session.refused).contains(&name) {
            return Ok(None);
        }
        match self.label(names, parts).await {
            Ok((id, _)) => Ok(Some(id)),
            Err(error) if error.class == ErrorClass::Rejected => {
                tracing::warn!(code = %error.code, "Google refuses a label, its messages arrive without it");
                lock(&self.session.refused).insert(name);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// `replaced`: with the other label, where the one of the folder has one.
    async fn choose(
        &self,
        to: &Folder,
        meta: &MessageMeta,
        replaced: bool,
    ) -> Result<Chosen, MailError> {
        let mut names = self.names().await?;
        let native = to.native.as_str();
        let is_there = native.is_empty()
            || SYSTEM.iter().any(|(label, _)| *label == native)
            || names.folders.iter().any(|folder| folder.native == native);
        let replaced = replaced || lock(&self.session.refused).contains(native);
        let mut lacks = false;
        let mut place = match fallback(native).filter(|_| replaced) {
            Some(name) => {
                lacks = true;
                self.label(&mut names, &[name]).await?.0
            }
            None if is_there => native.to_owned(),
            // Somebody has deleted it since the folder was asked for.
            None => self.ensure(&mut names, &to.path).await?.native,
        };
        let mut extras = Vec::new();
        for name in &meta.labels {
            let parts = name.split('/').map(str::trim);
            let parts: Vec<_> = parts.filter(|part| !part.is_empty()).collect();
            // Marks of a mail server.
            if name.starts_with(['$', '\\']) || parts.is_empty() {
                continue;
            }
            match self.extra(&mut names, &parts).await? {
                Some(id) => extras.push(id),
                None => lacks = true,
            }
        }
        if place.is_empty() && !extras.is_empty() {
            if let Some(id) = self.extra(&mut names, &[ARCHIVE]).await? {
                place = id;
            } else {
                extras.clear();
                lacks = true;
            }
        }
        let marks = [
            (meta.flags.flagged, "STARRED"),
            (!meta.flags.seen, "UNREAD"),
        ];
        let marks = marks.into_iter().filter(|(is, _)| *is);
        let marks = marks.map(|(_, label)| label.to_owned());
        let mut ids: Vec<String> = Vec::new();
        for id in [place].into_iter().chain(marks).chain(extras) {
            if !id.is_empty() && !ids.contains(&id) {
                ids.push(id);
            }
        }
        Ok(Chosen { ids, lacks })
    }

    async fn import(
        &self,
        labels: &[String],
        message: &Bytes,
        message_id: Option<&str>,
        taken: &[DestId],
        journal: &dyn WriteJournal,
    ) -> Result<Written, MailError> {
        let about = json!({ "labelIds": labels });
        let reply = self.mailbox.client.import(&about, message).await?;
        let Imported { id, label_ids } = parse(&reply)?;
        let is_new = lock(&self.session.copies).insert(id.clone());
        let id = DestId(id);
        if !is_new || taken.contains(&id) {
            // Google took it for a message that is there already, and only one of the two is left.
            return Err(mail_error(ErrorClass::Rejected, "engine:same-message-id"));
        }
        if !labels.iter().all(|label| label_ids.contains(label)) {
            journal.note(ErrorCode::new(RELABELLED));
        }
        let message_id = message_id.map(str::to_owned);
        lock(&self.session.known).insert(id.0.clone(), message_id);
        Ok(Written::Created(id))
    }

    /// The labels of this message when it has the Message-ID, `None` when it is another one or is gone.
    async fn labels_of(
        &self,
        id: &str,
        wanted: &IdentityKey,
    ) -> Result<Option<Vec<String>>, MailError> {
        let known = lock(&self.session.known).get(id).cloned();
        if known.is_some_and(|known| identity(known.as_deref()).as_ref() != Some(wanted)) {
            return Ok(None);
        }
        let read = match self.mailbox.read(Call::Metadata, id).await {
            Err(error) if error.class == ErrorClass::Gone => return Ok(None),
            read => read?,
        };
        let message_id = head(&read.text.0).message_id;
        let is_same = identity(message_id.as_deref()).as_ref() == Some(wanted);
        lock(&self.session.known).insert(id.to_owned(), message_id);
        Ok(is_same.then_some(read.labels))
    }

    async fn search(&self, message_id: &str) -> Result<Vec<Named>, MailError> {
        let query = encode(&format!("rfc822msgid:{message_id}"));
        let path = format!("/messages?includeSpamTrash=true&maxResults=500&q={query}");
        let page: Page = self.mailbox.json(Call::List, &path).await?;
        Ok(page.messages)
    }

    /// The messages that came into the mailbox after this change, oldest first. `None`: Google does not know it any more, or
    /// does not take it.
    async fn added_since(&self, history: &str) -> Result<Option<Vec<String>>, MailError> {
        let history = encode(history);
        let first =
            format!("/history?startHistoryId={history}&historyTypes=messageAdded&maxResults=500");
        let (mut path, mut added) = (first.clone(), Vec::new());
        for _ in 0..PAGES {
            let page: Changes = match self.mailbox.json(Call::History, &path).await {
                Err(error) if error.class == ErrorClass::Rejected => return Ok(None),
                page => page?,
            };
            let changes = page.history.into_iter();
            let messages = changes.flat_map(|change| change.messages_added);
            added.extend(messages.map(|added| added.message.id));
            let Some(token) = page.next_page_token.filter(|token| !token.is_empty()) else {
                return Ok(Some(added));
            };
            path = format!("{first}&pageToken={}", encode(&token));
        }
        Err(lost())
    }

    /// Looks for the copy of an earlier try. A message with this Message-ID that came since our first try is ours wherever it lies,
    /// because the person can have moved it, unless another row holds it. An older one can be the copy of a message whose answers
    /// were all lost. When nobody knows what came since then, one in the folder is ours.
    async fn look_first(
        &self,
        to: &Folder,
        (message_id, wanted): (&str, &IdentityKey),
        start: Option<Start>,
        taken: &[DestId],
    ) -> Result<Left, MailError> {
        // A place is saved before each import. Without one nothing was sent, Google refused the last try, or a check and repair has just
        // found that the copy is gone.
        let Some(start) = start.filter(|start| !start.history.is_empty()) else {
            return Ok(Left::Nothing(None));
        };
        let is_free = |id: &str| !taken.iter().any(|taken| taken.0 == id);
        let (mut found, mut here) = (HashMap::new(), None);
        // It would be two words, so only the history finds such a message.
        let can_search = !message_id.contains(char::is_whitespace);
        let hits = if can_search {
            self.search(message_id).await?
        } else {
            Vec::new()
        };
        for Named { id } in hits {
            if is_free(&id)
                && let Some(labels) = self.labels_of(&id, wanted).await?
            {
                if here.is_none() && self.names().await?.holds(to, &labels) {
                    here = Some(Left::Copy(id.clone(), labels.clone()));
                }
                found.insert(id, labels);
            }
        }
        let here = here.unwrap_or(Left::Nothing(None));
        let is_recent = start.is_recent() || !can_search;
        if found.is_empty() && !is_recent {
            return Ok(Left::Nothing(Some(start.history)));
        }
        let Some(added) = self.added_since(&start.history).await? else {
            return Ok(here);
        };
        let added = added.into_iter().filter(|id| is_free(id));
        let (hits, others): (Vec<_>, Vec<_>) = added.partition(|id| found.contains_key(id));
        let others = others.into_iter().filter(|_| is_recent);
        let mut moved = None;
        for id in hits.into_iter().chain(others) {
            let labels = match found.remove(&id) {
                None => self.labels_of(&id, wanted).await?,
                labels => labels,
            };
            let Some(labels) = labels else { continue };
            if self.names().await?.holds(to, &labels) {
                return Ok(Left::Copy(id, labels));
            }
            // Another migration can write into this mailbox at the same time.
            if !lock(&self.session.copies).contains(&id) {
                moved.get_or_insert((id, labels));
            }
        }
        Ok(match moved {
            Some((id, labels)) => Left::Copy(id, labels),
            None => Left::Nothing(Some(start.history)),
        })
    }

    /// The ids of the messages with this label, or of all without one. `None`: there is no such label.
    async fn ids(&self, label: Option<&str>) -> Result<Option<Vec<String>>, MailError> {
        // What is in the bin or in spam is in no other folder, whatever labels it still has.
        let everywhere = matches!(label, Some("TRASH" | "SPAM"));
        let query = label.map_or_else(String::new, |label| format!("&labelIds={}", encode(label)));
        let mut ids = Vec::new();
        let read = self.mailbox.ids_in(everywhere, &query, |page| {
            ids.extend(page.into_iter().map(|message| message.id));
        });
        let Err(error) = read.await else {
            return Ok(Some(ids));
        };
        let labels = || self.mailbox.labels();
        if error.class == ErrorClass::Rejected
            && let Some(label) = label
            && !(self.mailbox.patient(labels).await?.iter()).any(|known| known.id == label)
        {
            return Ok(None);
        }
        Err(error)
    }

    /// Each id once, or two rows could get one copy.
    async fn ids_of(&self, folder: &Folder) -> Result<Vec<String>, MailError> {
        // A label that somebody has just made would put its mail into `Archive`.
        let names = self.mailbox.patient(|| self.read_names()).await?;
        if !folder.native.is_empty() {
            let gone = || mail_error(ErrorClass::Unavailable, "gmail:label-not-found");
            let mut ids = self.ids(Some(&folder.native)).await?.ok_or_else(gone)?;
            if let Some(other) = names.fallback(&folder.native) {
                ids.extend(self.ids(Some(other)).await?.unwrap_or_default());
            }
            let mut seen = HashSet::new();
            ids.retain(|id| seen.insert(id.clone()));
            return Ok(ids);
        }
        // All of them first: a message that comes meanwhile is in no list of a label, and not in this one by mistake.
        let mut ids = self.ids(None).await?.unwrap_or_default();
        let archive = names.find(ARCHIVE);
        let of_google = SYSTEM.map(|(label, _)| label).into_iter().chain([CHAT]);
        let of_the_user = names.folders.iter().map(|folder| folder.native.as_str());
        let labels = of_google.chain(of_the_user);
        let lists = labels
            .filter(|label| archive.is_none_or(|archive| archive != label))
            .map(|label| self.ids(Some(label)))
            // Collected first, or the compiler cannot tell how long the borrows live.
            .collect::<Vec<_>>();
        let mut lists = stream::iter(lists).buffer_unordered(LISTS);
        let mut others = HashSet::new();
        while let Some(list) = lists.next().await {
            others.extend(list?.unwrap_or_default());
        }
        if let Some(archive) = archive {
            for id in self.ids(Some(archive)).await?.unwrap_or_default() {
                others.remove(&id);
            }
        }
        ids.retain(|id| others.insert(id.clone()));
        Ok(ids)
    }

    /// `ids`: of the whole folder. `None`: the message was deleted since they were read.
    async fn entry(&self, ids: &[String], at: usize) -> Result<Option<DestEntry>, MailError> {
        let id = &ids[at];
        let known = lock(&self.session.known).get(id).cloned();
        let message_id = if let Some(known) = known {
            known
        } else {
            let read = || self.mailbox.read(Call::Metadata, id);
            match self.mailbox.patient(read).await {
                Ok(read) => {
                    let message_id = head(&read.text.0).message_id;
                    let mut known = lock(&self.session.known);
                    known.entry(id.clone()).or_insert(message_id).clone()
                }
                Err(error) if error.class == ErrorClass::Gone => return Ok(None),
                Err(error) if is_doubt(&error) => {
                    self.gives_others(ids, id, error).await?;
                    // Not kept: Google can give the message the next time.
                    None
                }
                Err(error) => return Err(error),
            }
        };
        Ok(Some(entry_of(id.clone(), message_id)))
    }

    /// `Ok` when Google gives another message: then this one is bad itself, and it must not hold back all the others.
    async fn gives_others(
        &self,
        ids: &[String],
        bad: &str,
        error: MailError,
    ) -> Result<(), MailError> {
        let mut others: Vec<String> = {
            let known = lock(&self.session.known);
            let good = known.iter().filter(|(_, message_id)| message_id.is_some());
            good.map(|(id, _)| id.clone()).take(HERE).collect()
        };
        let apart = ids.len().div_ceil(HERE).max(1);
        others.extend(ids.iter().step_by(apart).cloned());
        others.retain(|id| id != bad);
        let ask = |call, id: String| async move { self.mailbox.read(call, &id).await.map(drop) };
        let asks = [Call::Metadata];
        if let Others::Good(_) = ask_others(stream::iter(others), &asks, None, ask).await? {
            tracing::warn!(code = %error.code, "a message at the destination cannot be read");
            return Ok(());
        }
        let class = ErrorClass::Unavailable;
        Err(MailError { class, ..error })
    }
}

#[async_trait]
impl MailDestination for GmailDestination {
    fn stores_key(&self) -> bool {
        false
    }

    async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        let names = self.names().await?;
        let system = SYSTEM.map(|(id, role)| folder(id, FolderPath(vec![id.to_owned()]), role));
        // It is a part of the folder `Archive`.
        let archived = names.find(ARCHIVE);
        let is_other = |folder: &&Folder| archived != Some(&folder.native);
        let of_the_user = names.folders.iter().filter(is_other).cloned();
        let folders = system.into_iter().chain(of_the_user);
        Ok(folders.chain([archive()]).collect())
    }

    async fn ensure_folder(&self, path: &FolderPath) -> Result<Folder, MailError> {
        let mut names = self.names().await?;
        self.ensure(&mut names, path).await
    }

    async fn write(
        &self,
        to: &Folder,
        request: WriteRequest<'_>,
        journal: &dyn WriteJournal,
    ) -> Result<Written, MailError> {
        let WriteRequest {
            meta,
            raw: RawMessage(raw),
            attempt,
            taken,
            ..
        } = request;
        let limits = destination_limits(ProviderId::Gmail);
        if limits.size_issue(raw.len() as u64) == Some(IssueType::MessageTooLarge) {
            return Err(mail_error(ErrorClass::Rejected, "gmail:too-large"));
        }
        let header = head(header_of(&raw));
        if is_redated(meta.received_at, header.date) {
            journal.note(ErrorCode::new(REDATED));
        }
        let message_id = header.message_id.as_deref();
        // Without one nothing can be found again, so there is nothing to keep for a repeat.
        let wanted = identity(message_id);
        let mut history = None;
        if let (Attempt::Repeat { draft }, Some(own)) = (&attempt, message_id.zip(wanted.as_ref()))
        {
            let start = draft.as_ref().and_then(Start::read);
            match self.look_first(to, own, start, taken).await? {
                Left::Copy(id, labels) => {
                    let names = self.names().await?;
                    let other = names.fallback(&to.native);
                    if !labels.contains(&to.native) && other.is_some_and(|l| labels.contains(l)) {
                        journal.note(ErrorCode::new(RELABELLED));
                    }
                    lock(&self.session.copies).insert(id.clone());
                    return Ok(Written::AlreadyThere(DestId(id)));
                }
                Left::Nothing(known) => history = known,
            }
        }
        if wanted.is_some() && history.is_none() {
            let now = self.mailbox.profile().await?.history_id;
            history = Some(now.ok_or_else(lost)?);
        }
        let history = history.as_deref();
        let save = async |history: Option<&str>| match history {
            Some(history) => journal.draft_created(&Start::draft(history)).await,
            None => Ok(()),
        };
        let send = async |labels: &Chosen| {
            if labels.lacks {
                journal.note(ErrorCode::new(RELABELLED));
            }
            save(history).await?;
            let done = self.import(&labels.ids, &raw, message_id, taken, journal);
            let done = done.await;
            match done.as_ref().map_err(|error| error.class) {
                // A large message can take longer than the search is late.
                Err(ErrorClass::Transient { .. }) => save(history).await?,
                Err(ErrorClass::Rejected) => save(history.map(|_| "")).await?,
                _ => {}
            }
            done
        };
        let labels = self.choose(to, meta, false).await?;
        let refused = match send(&labels).await {
            Err(error) if error.code.as_str().starts_with("gmail:400:") => error,
            done => return done,
        };
        if refused.class != ErrorClass::Rejected {
            return Err(refused);
        }
        // Somebody may have deleted a label since they were read.
        *self.names.lock().await = None;
        let now = self.choose(to, meta, false).await?;
        if now.ids != labels.ids {
            return send(&now).await;
        }
        // Or Google does not let a program set this one.
        if labels.ids.first() != Some(&to.native) || fallback(&to.native).is_none() {
            return Err(refused);
        }
        let other = self.choose(to, meta, true).await?;
        match send(&other).await {
            // It is the message.
            Err(error) if error.class == ErrorClass::Rejected => Err(refused),
            Err(error) => Err(error),
            Ok(written) => {
                if !lock(&self.session.doubted).insert(to.native.clone()) {
                    tracing::warn!(label = to.native, "Google refuses a label of its own");
                    lock(&self.session.refused).insert(to.native.clone());
                }
                Ok(written)
            }
        }
    }

    fn list_entries<'a>(
        &'a self,
        folder: &'a Folder,
    ) -> BoxStream<'a, Result<DestEntry, MailError>> {
        let entries = async move {
            let ids = match self.ids_of(folder).await {
                Ok(ids) => Arc::new(ids),
                Err(error) => return stream::once(ready(Err(error))).boxed(),
            };
            let all = 0..ids.len();
            let entry = move |at| {
                let ids = Arc::clone(&ids);
                async move { self.entry(&ids, at).await.transpose() }
            };
            let entries = stream::iter(all).map(entry).buffered(LISTS);
            entries.filter_map(ready).boxed()
        };
        Box::pin(stream::once(entries).flatten())
    }

    /// To read the Message-ID of each message costs 20 units, and the mailbox can be full of older mail.
    fn list_ids<'a>(&'a self, folder: &'a Folder) -> BoxStream<'a, Result<DestEntry, MailError>> {
        let ids = self.ids_of(folder).map_ok(|ids| {
            let entries = ids.into_iter().map(|id| Ok(entry_of(id, None)));
            stream::iter(entries)
        });
        ids.try_flatten_stream().boxed()
    }

    async fn add_attachments(
        &self,
        _folder: &Folder,
        _at: &DestId,
        _parts: Vec<Part>,
    ) -> Result<(), MailError> {
        // No message at Gmail can be changed.
        let code = "gmail:cannot-add-attachment";
        Err(mail_error(ErrorClass::Rejected, code))
    }
}
