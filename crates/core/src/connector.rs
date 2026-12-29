//! What a mail provider connector does.

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::{StreamExt as _, future::ready};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{
    Attachments, DestId, ErrorCode, Folder, FolderPath, ItemKind, MailError, MessageMeta,
    MigrationKey, Opened, Part, RawMessage, SourceRef,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(clippy::struct_excessive_bools)]
pub struct SourceCaps {
    pub flags: bool,
    pub received_date: bool,
    pub date_filter: bool,
    pub counts: bool,
    pub attachments: bool,
    /// `false`: a listing costs too much for pre-flight. It then takes `Folder::count`.
    pub cheap_listing: bool,
    /// A message keeps its `SourceRef` when it moves to another folder of the mailbox. Then it is one message with one copy.
    pub ids_survive_moves: bool,
}

/// `since` is included, `before` is not. Compared with the received date in UTC.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Window {
    pub since: Option<OffsetDateTime>,
    pub before: Option<OffsetDateTime>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ListQuery {
    pub window: Window,
    /// Ask for attachment names too (reconcile).
    pub attachments: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ListItem {
    Message(Box<MessageMeta>),
    /// One bad message. The stream goes on (MAIL-S15).
    Unreadable {
        at: SourceRef,
        error: MailError,
    },
}

/// One open source mailbox. Never changes it.
#[async_trait]
pub trait MailSource: Send + Sync {
    fn caps(&self) -> SourceCaps;
    /// Hidden ones too: the plan names those that hold mail, and nothing is copied from there.
    async fn list_folders(&self) -> Result<Vec<Folder>, MailError>;
    /// No bodies, except to build an `h2:` key. Always from the first message, in a stable order.
    /// An `Err` item ends the stream: a failed command is never an empty result (MAIL-S16). `Gone`: the folder vanished.
    /// `Rejected`: this one folder cannot be read, the runner leaves it out and says so.
    fn list_messages<'a>(
        &'a self,
        folder: &'a Folder,
        query: ListQuery,
    ) -> BoxStream<'a, Result<ListItem, MailError>>;
    /// Only the references of mail, for the verify pass of a job without a date range. A source without `cheap_listing` answers
    /// from the ids that the last `list_folders` read.
    fn list_refs<'a>(&'a self, folder: &'a Folder) -> BoxStream<'a, Result<SourceRef, MailError>> {
        let items = self.list_messages(folder, ListQuery::default());
        Box::pin(items.filter_map(|item| {
            ready(match item {
                Ok(ListItem::Message(meta)) => (meta.kind == ItemKind::Mail).then_some(Ok(meta.at)),
                Ok(ListItem::Unreadable { at, .. }) => Some(Ok(at)),
                Err(error) => Some(Err(error)),
            })
        }))
    }
    /// Body, flags and labels as they are now. `Gone` only when the server says that the message is not there.
    async fn open(&self, folder: &Folder, at: &SourceRef) -> Result<Opened, MailError>;
}

/// Lets the destination save the id of a half-written message before it goes on.
#[async_trait]
pub trait WriteJournal: Send + Sync {
    async fn draft_created(&self, id: &DestId) -> Result<(), MailError>;
    /// The message arrived, with a change worth knowing. The last call wins. Before `draft_created` it is saved with the id.
    fn note(&self, _code: ErrorCode) {}
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Attempt {
    First,
    /// Look at the destination before writing.
    Repeat {
        draft: Option<DestId>,
    },
}

/// `meta` is built from the ledger row and `Opened`. `meta.subject` is `None` when the job stores no subjects: read it from `raw`.
/// The runner never has two writes with one identity key open in one mailbox, so what a `Repeat` finds can only be ours, or one of `taken`,
/// or where no key is stored the copy of a message that failed after it was sent.
#[derive(Debug)]
pub struct WriteRequest<'a> {
    pub meta: &'a MessageMeta,
    pub raw: RawMessage,
    pub key: MigrationKey,
    pub attempt: Attempt,
    /// Copies with this identity that are not of this row: other done rows hold them, or they were there before the first write.
    /// Never answer with one of them. Filled only at a destination that stores no key.
    pub taken: &'a [DestId],
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Written {
    Created(DestId),
    AlreadyThere(DestId),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DestEntry {
    pub id: DestId,
    pub message_id: Option<String>,
    pub key: Option<MigrationKey>,
    /// Another tool may have set the time of its copy instead.
    pub received_at: Option<OffsetDateTime>,
    pub attachments: Attachments,
}

/// One open destination mailbox.
#[async_trait]
pub trait MailDestination: Send + Sync {
    /// `false`: the server has no place for the migration key (IMAP, Gmail). The runner then matches by Message-ID, in the row's own folder only.
    fn stores_key(&self) -> bool {
        true
    }
    /// Only for a destination that stores no key. `now`: any id that a folder shows now, `None` when it shows nothing. `true`: `id` is, or can be,
    /// from before the server numbered this folder anew, so its message can be there under another id. `false`: a copy with this id that the
    /// folder does not show is not there any more.
    fn is_renumbered(&self, _id: &DestId, _now: Option<&DestId>) -> bool {
        false
    }
    async fn list_folders(&self) -> Result<Vec<Folder>, MailError>;
    /// Finds or makes the folder and its parents. Asking twice gives the same id. One resolver for all calls (G-14).
    async fn ensure_folder(&self, path: &FolderPath) -> Result<Folder, MailError>;
    /// `Ok` only when the message is complete and in its folder (G-31). At a destination that stores no key `Rejected` says that nothing of
    /// it has arrived.
    async fn write(
        &self,
        to: &Folder,
        request: WriteRequest<'_>,
        journal: &dyn WriteJournal,
    ) -> Result<Written, MailError>;
    /// Every message of the folder, with `Attachments::Unknown`: `attachments_of` knows them. An `Err` item ends the stream.
    fn list_entries<'a>(
        &'a self,
        folder: &'a Folder,
    ) -> BoxStream<'a, Result<DestEntry, MailError>>;
    /// The same for a caller that needs only `id` and `key`: the other fields can be empty.
    fn list_ids<'a>(&'a self, folder: &'a Folder) -> BoxStream<'a, Result<DestEntry, MailError>> {
        self.list_entries(folder)
    }
    async fn add_attachments(
        &self,
        folder: &Folder,
        at: &DestId,
        parts: Vec<Part>,
    ) -> Result<(), MailError>;
    /// The attachments of one message as they are now. The repair asks before it repeats `add_attachments`, or a lost answer doubles a file.
    async fn attachments_of(
        &self,
        _folder: &Folder,
        _at: &DestId,
    ) -> Result<Attachments, MailError> {
        Ok(Attachments::Unknown)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Probe {
    pub folders: u64,
    pub messages: Option<u64>,
}
