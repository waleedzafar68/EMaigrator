//! Writing one message, and reading what is there. Our key comes after the last attachment, so a
//! message that has it is complete, in whatever folder it is.

use std::{
    collections::{HashMap, HashSet},
    sync::{MutexGuard, PoisonError},
    time::{Duration, SystemTime},
    vec,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use emaigrator_core::{
    AttachmentMeta, Attachments, Attempt, DestEntry, DestId, ErrorClass, Folder, FolderRole,
    MailError, MessageMeta, MigrationKey, Part, WriteJournal, WriteRequest, Written,
    bracketed_message_id, lower, mime, utc_seconds,
};
use futures_core::stream::BoxStream;
use futures_util::stream;
use reqwest::{Method, header::DATE};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, Error as _},
};
use serde_json::json;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::time::Instant;

use super::{
    Body, GraphMailbox, encode, error_code, failure,
    folders::{Page, is_lost},
    mail_error, no_answer, read,
};
use crate::{content_key::unfolded, http::NoAnswer};

/// Fixed for ever: a later run finds our mail by it.
const KEY: &str = "String {3b74794e-38b4-45dd-850a-9732dc65db17} Name MigrationKey";
const RECEIVED: &str = "SystemTime 0x0E06";

/// Raw bytes of one import. As base64 it stays below the 4,000,000 bytes of one request.
const LARGEST_IMPORT: usize = 2_990_000;
/// From this size on an attachment goes through an upload session.
const SESSION_FROM: usize = 3_000_000;
const UPLOAD_PART: usize = 3_932_160;

/// The server's clock counts whole seconds. A draft of a worker that was killed is at least 15 s old.
const CLOCK_MARGIN: Duration = Duration::from_secs(5);
/// Pages of one list. A folder holds at most 1,000,000 messages, so more is an endless answer.
const TOO_MANY: usize = 10_000;

const EML: &str = ".eml";

/// What `write` has begun in this mailbox. Two rows can have one Message-ID, and no row may take the
/// draft of the other.
#[derive(Default)]
pub(super) struct Drafts {
    /// The ids of drafts that are not finished.
    unfinished: HashSet<String>,
    /// Those of them whose removal got no clear answer. The server can still do it, so such a
    /// draft never counts as finished, also with our key.
    leaving: HashSet<String>,
    /// By Message-ID in small letters the key of the row whose import got no clear answer and no
    /// draft: that draft can still come. Empty for several rows.
    awaited: HashMap<String, String>,
}

/// A message, with the properties that the call asked for.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    #[serde(deserialize_with = "filled")]
    id: String,
    parent_folder_id: Option<String>,
    created_date_time: Option<String>,
    internet_message_id: Option<String>,
    received_date_time: Option<String>,
    single_value_extended_properties: Option<Vec<Property>>,
}

/// With an empty id the next address would be the one of another call.
pub(super) fn filled<'de, D: Deserializer<'de>>(from: D) -> Result<String, D::Error> {
    let id = String::deserialize(from)?;
    if id.is_empty() {
        return Err(D::Error::custom("an empty id"));
    }
    Ok(id)
}

#[derive(Deserialize)]
pub(super) struct Property {
    pub value: Option<String>,
}

impl Item {
    /// The only property that a call here expands.
    fn key(&self) -> Option<&str> {
        let properties = self.single_value_extended_properties.as_deref()?;
        properties.first()?.value.as_deref()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct File {
    #[serde(rename = "@odata.type")]
    kind: Option<String>,
    name: Option<String>,
    size: Option<i64>,
    content_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    upload_url: String,
}

pub(super) fn messages_of(folder: &str) -> String {
    format!("/mailFolders/{}/messages", encode(folder))
}

pub(super) fn message(id: &str) -> String {
    format!("/messages/{}", encode(id))
}

/// The value of `$expand` that shows the migration key.
fn with_key() -> String {
    encode(&format!(
        "singleValueExtendedProperties($filter=id eq '{KEY}')"
    ))
}

fn parse_key(hex: &str) -> Option<MigrationKey> {
    let mut key = MigrationKey([0; 32]);
    for (byte, pair) in key.0.iter_mut().zip(hex.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    (key.to_hex() == hex).then_some(key)
}

fn upload_failed() -> MailError {
    mail_error(ErrorClass::Rejected, "graph:attachment-upload-failed")
}

/// `Ok` when Graph says that it knows no such message. A 404 without a code, as from a proxy, says
/// nothing about the message.
fn not_there(error: MailError) -> Result<(), MailError> {
    match error.code.as_str() {
        "graph:404:ErrorItemNotFound" | "graph:400:ErrorInvalidIdMalformed" => Ok(()),
        "graph:404:unknown" => Err(no_answer(NoAnswer::Lost)),
        _ => Err(error),
    }
}

impl GraphMailbox {
    pub(super) async fn write(
        &self,
        to: &Folder,
        request: WriteRequest<'_>,
        journal: &dyn WriteJournal,
    ) -> Result<Written, MailError> {
        let key = request.key.to_hex();
        if let Attempt::Repeat { draft } = &request.attempt
            && let Some(there) = self.look_first(to, &key, draft.as_ref()).await?
        {
            self.drafts().unfinished.remove(&there.0);
            return Ok(Written::AlreadyThere(there));
        }
        let rejected = |code| Err(mail_error(ErrorClass::Rejected, code));
        let (rest, files) = match mime::split(&request.raw, LARGEST_IMPORT) {
            Ok(split) => split,
            Err(mime::SplitError::NotMime) => (request.raw.0.clone(), Vec::new()),
            Err(mime::SplitError::Sealed) => return rejected("graph:too-large-signed"),
            Err(mime::SplitError::StillTooLarge) => return rejected("graph:too-large"),
        };
        let draft = self.import(request.meta, &key, &rest).await?;
        self.drafts().unfinished.insert(draft.0.clone());
        let noted = journal.draft_created(&draft).await;
        if let Err(error) = noted {
            // Nobody else knows this id. The error of the journal counts, not the one of the removal.
            _ = self.remove(&draft.0).await;
            return Err(error);
        }
        if let Err(error) = self.complete(&draft, request.meta, &key, &files).await {
            if matches!(error.class, ErrorClass::Rejected | ErrorClass::Fatal) {
                // When this fails too, the saved id lets the next run remove it.
                _ = self.remove(&draft.0).await;
            }
            return Err(error);
        }
        // The draft has our key now, so an error of the move removes nothing.
        self.move_to(to, &draft.0).await.map(Written::Created)
    }

    fn drafts(&self) -> MutexGuard<'_, Drafts> {
        self.drafts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The id of the message when an earlier try has finished it. Our key says so, and the folder
    /// does not: the user may have moved half a message. Only a draft without a key is removed.
    async fn look_first(
        &self,
        to: &Folder,
        key: &str,
        draft: Option<&DestId>,
    ) -> Result<Option<DestId>, MailError> {
        let there = match self.with_our_key(&to.native, key).await {
            Ok(there) => there,
            Err(error) => return Err(self.forget_lost_folder(error).await),
        };
        let is_leaving = |id: &str| self.drafts().leaving.contains(id);
        if let Some(item) = there.into_iter().find(|item| !is_leaving(&item.id)) {
            return Ok(Some(DestId(item.id)));
        }
        let finished = self.with_our_key("drafts", key).await?;
        if let Some(item) = finished.into_iter().find(|item| !is_leaving(&item.id)) {
            return self.move_to(to, &item.id).await.map(Some);
        }
        let Some(DestId(saved)) = draft else {
            return Ok(None);
        };
        let path = format!(
            "{}?$select=id,parentFolderId&$expand={}",
            message(saved),
            with_key()
        );
        let item: Item = match self.call(Method::GET, &path, Body::Empty).await {
            Ok(reply) => read(&reply)?,
            Err(error) => return not_there(error).map(|()| None),
        };
        if item.key().is_some_and(|has| has != key) {
            // Of another row.
            return Ok(None);
        }
        let Some(folder) = &item.parent_folder_id else {
            return Err(no_answer(NoAnswer::Lost));
        };
        let path = "/mailFolders/drafts?$select=id";
        let drafts: Item = read(&self.call(Method::GET, path, Body::Empty).await?)?;
        let complete = item.key().is_some() && !is_leaving(saved);
        match (*folder == drafts.id, complete) {
            // The searches above can be behind the message itself.
            (true, true) => self.move_to(to, saved).await.map(Some),
            (true, false) => self.remove(saved).await.map(|()| None),
            // Graph keeps a removed message in a folder that no list shows.
            (false, true) if self.has_folder(folder).await? => Ok(Some(DestId(item.id))),
            (false, _) => Ok(None),
        }
    }

    async fn with_our_key(&self, folder: &str, key: &str) -> Result<Vec<Item>, MailError> {
        let filter = format!(
            "singleValueExtendedProperties/Any(ep: ep/id eq '{KEY}' and ep/value eq '{key}')"
        );
        let path = format!(
            "{}?$select=id&$filter={}",
            messages_of(folder),
            encode(&filter)
        );
        Ok(self.all(path).await?.0)
    }

    async fn import(
        &self,
        meta: &MessageMeta,
        key: &str,
        mime: &Bytes,
    ) -> Result<DestId, MailError> {
        // The wait for the pacer counts too. After a long throttle the lookup goes back that far,
        // and can meet a draft that the user made with the same Message-ID in that time.
        let start = Instant::now();
        let body = Body::Text(STANDARD.encode(mime));
        let sent = self.call(Method::POST, "/messages", body).await;
        let error = match sent.and_then(|reply| read::<Item>(&reply)) {
            Ok(item) => return Ok(DestId(item.id)),
            Err(error) => error,
        };
        // A gateway that answers 504, or 503 with a wait, may have passed the import on. So both
        // classes can leave a draft that another row must not take. During a wait nobody looks.
        let lost = matches!(error.class, ErrorClass::Transient { .. });
        if (lost || matches!(error.class, ErrorClass::Throttled { .. }))
            && let Some(id) = meta.message_id.as_deref().and_then(bracketed_message_id)
        {
            // As in `IdentityKey`, the letter case does not count.
            let same = lower(&id);
            let known = self.drafts().awaited.get(&same).cloned();
            let alone = known.is_none_or(|row| row == key);
            if lost
                && alone
                && let Ok(Some(draft)) = self.lost_draft(&id, start).await
            {
                return Ok(DestId(draft));
            }
            let row = if alone { key } else { "" };
            self.drafts().awaited.insert(same, row.to_owned());
        }
        Err(error)
    }

    /// The draft of an import whose answer was lost. Only one that was made since `start` can be
    /// ours: an older one may belong to the user, or to another message with this Message-ID. The
    /// draft of a row that has just failed is new too, so those are left out by their ids.
    async fn lost_draft(
        &self,
        message_id: &str,
        start: Instant,
    ) -> Result<Option<String>, MailError> {
        let filter = format!("internetMessageId eq '{}'", message_id.replace('\'', "''"));
        let path = format!(
            "{}?$select=id,createdDateTime&$filter={}&$expand={}",
            messages_of("drafts"),
            encode(&filter),
            with_key()
        );
        let (drafts, server_time) = self.all::<Item>(path).await?;
        // The clock of this computer may be wrong, so `start` is told in the time of the server.
        let since = server_time.and_then(|now| now.checked_sub(start.elapsed() + CLOCK_MARGIN));
        let Some(since) = since.map(|since| utc_seconds(since.into())) else {
            return Ok(None);
        };
        let taken = &self.drafts().unfinished;
        Ok(drafts
            .into_iter()
            .filter(|draft| draft.key().is_none() && !taken.contains(&draft.id))
            .filter_map(|draft| Some((draft.created_date_time?, draft.id)))
            // Both are `2026-01-02T03:04:05Z`, so the order of the texts is the order of the times.
            .filter(|(created, _)| *created >= since)
            .max()
            .map(|(_, id)| id))
    }

    /// Everything between the import and the move. Our key comes last.
    async fn complete(
        &self,
        draft: &DestId,
        meta: &MessageMeta,
        key: &str,
        files: &[Part],
    ) -> Result<(), MailError> {
        for file in files {
            self.upload(&draft.0, file).await?;
        }
        let mut properties = vec![json!({ "id": KEY, "value": key })];
        let received = meta.received_at.map_or_default(utc_seconds);
        if !received.is_empty() {
            properties.push(json!({ "id": RECEIVED, "value": received }));
        }
        let status = if meta.flags.flagged {
            "flagged"
        } else {
            "notFlagged"
        };
        let body = Body::Json(json!({
            "isRead": meta.flags.seen,
            "flag": { "flagStatus": status },
            "categories": meta.labels,
            "singleValueExtendedProperties": properties,
        }));
        self.call(Method::PATCH, &message(&draft.0), body).await?;
        Ok(())
    }

    /// The last step of a complete draft. One for the Drafts folder is there already.
    async fn move_to(&self, to: &Folder, id: &str) -> Result<DestId, MailError> {
        let mut there = id.to_owned();
        if to.role != FolderRole::Drafts {
            let path = format!("{}/move", message(id));
            let body = Body::Json(json!({ "destinationId": to.native }));
            there = match self.call(Method::POST, &path, body).await {
                Ok(reply) => read::<Item>(&reply)?.id,
                Err(error) => return Err(self.forget_lost_folder(error).await),
            };
        }
        self.drafts().unfinished.remove(id);
        Ok(DestId(there))
    }

    /// Lets the next `ensure_folder` read the folders again when this one is gone.
    async fn forget_lost_folder(&self, error: MailError) -> MailError {
        if is_lost(&error) {
            *self.tree.lock().await = None;
        }
        error
    }

    /// Not DELETE: that would put half a message into Deleted Items. The address names Drafts, so
    /// that a removal that comes late does not find a message that was moved since.
    async fn remove(&self, id: &str) -> Result<(), MailError> {
        let path = format!("/mailFolders/drafts{}/permanentDelete", message(id));
        let first = self.drafts().leaving.insert(id.to_owned());
        match self.call(Method::POST, &path, Body::Empty).await {
            Ok(_) => {
                let mut drafts = self.drafts();
                drafts.unfinished.remove(id);
                drafts.leaving.remove(id);
                Ok(())
            }
            Err(error) => not_there(error).inspect_err(|error| {
                // A refusal is about its own request. An earlier one can still come, and so can one
                // that was only put off.
                if first && matches!(error.class, ErrorClass::Rejected | ErrorClass::Fatal) {
                    self.drafts().leaving.remove(id);
                }
            }),
        }
    }

    /// Tries the other way once when the size does not fit the first one.
    async fn upload(&self, id: &str, file: &Part) -> Result<(), MailError> {
        let path = format!("{}/attachments", message(id));
        let mut name = file.name.clone();
        if file.content_type.eq_ignore_ascii_case("message/rfc822")
            && !name.to_ascii_lowercase().ends_with(EML)
        {
            name.push_str(EML);
        }
        let sent = if file.bytes.len() < SESSION_FROM {
            match self.upload_whole(&path, &name, file).await {
                Err(error) if error.code.as_str().starts_with("graph:413:") => {
                    self.upload_in_parts(&path, &name, file).await
                }
                sent => sent,
            }
        } else {
            match self.upload_in_parts(&path, &name, file).await {
                Err(error)
                    if error
                        .code
                        .as_str()
                        .ends_with(":ErrorAttachmentSizeShouldNotBeLessThanMinimumSize") =>
                {
                    self.upload_whole(&path, &name, file).await
                }
                sent => sent,
            }
        };
        sent.map_err(|error| match error.class {
            ErrorClass::Rejected => upload_failed(),
            _ => error,
        })
    }

    async fn upload_whole(&self, path: &str, name: &str, file: &Part) -> Result<(), MailError> {
        let body = Body::Json(json!({
            "@odata.type": "#microsoft.graph.fileAttachment",
            "name": name,
            "contentType": file.content_type,
            "isInline": file.inline,
            "contentId": file.content_id,
            "contentBytes": STANDARD.encode(&file.bytes),
        }));
        self.call(Method::POST, path, body).await.map(drop)
    }

    async fn upload_in_parts(&self, path: &str, name: &str, file: &Part) -> Result<(), MailError> {
        let total = file.bytes.len();
        let body = Body::Json(json!({ "AttachmentItem": {
            "attachmentType": "file",
            "name": name,
            "contentType": file.content_type,
            "size": total,
            "isInline": file.inline,
            "contentId": file.content_id,
        }}));
        let path = format!("{path}/createUploadSession");
        let session: Session = read(&self.call(Method::POST, &path, body).await?)?;
        let to = self
            .http
            .upload_url(&session.upload_url)
            .ok_or_else(|| no_answer(NoAnswer::HostRefused))?;
        for start in (0..total).step_by(UPLOAD_PART) {
            let end = total.min(start + UPLOAD_PART);
            let range = format!("bytes {start}-{}/{total}", end - 1);
            let part = file.bytes.slice(start..end);
            let sent = self.http.put_part(&self.pacer, &to, &range, part).await;
            let reply = sent.map_err(no_answer)?;
            let status = reply.status;
            let good = if end == total {
                status == 201
            } else {
                (200..300).contains(&status)
            };
            if !good {
                tracing::debug!(status, "an upload part was refused");
                return Err(match status {
                    200..300 => upload_failed(),
                    // They speak of the upload address, which expires, and not of the sign-in. A
                    // new try gets a new one.
                    401 | 403 => mail_error(
                        ErrorClass::Transient { retry_after: None },
                        "graph:upload-expired",
                    ),
                    _ => failure(status, error_code(&reply).as_deref(), reply.retry_after),
                });
            }
        }
        Ok(())
    }

    /// Goes on after a file that is refused, and gives the last such error. Any other error ends it.
    pub(super) async fn add_attachments(
        &self,
        at: &DestId,
        files: &[Part],
    ) -> Result<(), MailError> {
        let mut done = Ok(());
        for file in files {
            match self.upload(&at.0, file).await {
                Err(error) if error.class == ErrorClass::Rejected => done = Err(error),
                sent => sent?,
            }
        }
        done
    }

    /// Drop the stream before the next request of this mailbox, see `call`.
    pub(super) fn list_entries<'a>(
        &'a self,
        folder: &Folder,
        attachments: bool,
    ) -> BoxStream<'a, Result<DestEntry, MailError>> {
        let first = format!(
            "{}?$top=1000&$select=id,internetMessageId,receivedDateTime&$expand={}",
            messages_of(&folder.native),
            with_key()
        );
        let start = (Some(first), Vec::<Item>::new().into_iter(), 0);
        Box::pin(stream::try_unfold(
            start,
            move |(mut next, mut items, mut pages): (_, vec::IntoIter<Item>, _)| async move {
                loop {
                    if let Some(item) = items.next() {
                        let entry = self.entry(item, attachments).await?;
                        return Ok(Some((entry, (next, items, pages))));
                    }
                    let Some(path) = next else { return Ok(None) };
                    let page = self.page(&path, &mut pages).await;
                    let (page, _) = page.map_err(|mut error| {
                        if is_lost(&error) {
                            error.class = ErrorClass::Gone;
                        }
                        error
                    })?;
                    (next, items) = (page.next_link, page.value.into_iter());
                }
            },
        ))
    }

    async fn entry(&self, item: Item, attachments: bool) -> Result<DestEntry, MailError> {
        // `hasAttachments` says false for a message whose files are all inline.
        let attachments = if attachments {
            Attachments::Known(self.files_of(&item.id).await?)
        } else {
            Attachments::Unknown
        };
        Ok(DestEntry {
            key: item.key().and_then(parse_key),
            id: DestId(item.id),
            // As the source gives it: without the line break of a long header.
            message_id: item
                .internet_message_id
                .map(|id| String::from_utf8_lossy(&unfolded(id.as_bytes())).into_owned()),
            received_at: item
                .received_date_time
                .and_then(|date| OffsetDateTime::parse(&date, &Rfc3339).ok()),
            attachments,
        })
    }

    pub(super) async fn files_of(&self, id: &str) -> Result<Vec<AttachmentMeta>, MailError> {
        let path = format!("{}/attachments?$select=name,size,contentType", message(id));
        let (files, _) = self.all::<File>(path).await?;
        let meta = |file: File| {
            // Graph shows an attached email as an item, without a type.
            let item = file.kind.as_deref() == Some("#microsoft.graph.itemAttachment");
            let content_type = if item {
                Some("message/rfc822".to_owned())
            } else {
                file.content_type
            };
            let mail = content_type
                .as_ref()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("message/rfc822"));
            AttachmentMeta {
                // The ending that `upload` added.
                name: file.name.map(|name| match name.strip_suffix(EML) {
                    Some(own) if mail => own.to_owned(),
                    _ => name,
                }),
                content_type,
                size: file.size.and_then(|size| u64::try_from(size).ok()),
            }
        };
        Ok(files.into_iter().map(meta).collect())
    }

    /// Every item of a list, and the server's time in its last answer. A page without items is not
    /// the end: only a missing next link is.
    async fn all<T: DeserializeOwned>(
        &self,
        path: String,
    ) -> Result<(Vec<T>, Option<SystemTime>), MailError> {
        let (mut items, mut pages) = (Vec::new(), 0);
        let mut next = path;
        loop {
            let (page, server_time) = self.page(&next, &mut pages).await?;
            items.extend(page.value);
            match page.next_link {
                Some(link) => next = link,
                None => return Ok((items, server_time)),
            }
        }
    }

    async fn page<T: DeserializeOwned>(
        &self,
        path: &str,
        pages: &mut usize,
    ) -> Result<(Page<T>, Option<SystemTime>), MailError> {
        *pages += 1;
        if *pages > TOO_MANY {
            return Err(no_answer(NoAnswer::Lost));
        }
        let reply = self.call(Method::GET, path, Body::Empty).await?;
        let date = reply.headers.get(DATE).and_then(|date| date.to_str().ok());
        let date = date.and_then(|date| httpdate::parse_http_date(date).ok());
        Ok((read(&reply)?, date))
    }
}
