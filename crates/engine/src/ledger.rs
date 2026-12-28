//! One row for each message, folder and occurrence. It says what happened to the message.
//!
//! Every function takes a connection, so the caller chooses the transaction. No database error is caught here.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
};

use emaigrator_core::{
    Attempt, DestId, ErrorCode, Folder, FolderPath, FolderRole, IdentityKey, MigrationKey,
    SourceRef,
};
use serde::Serialize;
use sqlx::{PgConnection, types::JsonValue};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{Counts, jobs::word, store::decode};

/// What the `message_id` column takes. The raw message still carries a longer one.
const MAX_MESSAGE_ID_BYTES: usize = 998;
/// How many waiting messages get a number in one transaction.
const REST: usize = 1000;

/// `error`: the source refused to list this folder in this run.
pub struct FolderRow {
    pub id: i64,
    pub source: FolderPath,
    pub native: String,
    pub role: FolderRole,
    pub dest: FolderPath,
    pub enumerated_run: Option<i32>,
    pub reconciled_run: Option<i32>,
    pub verified_run: Option<i32>,
    pub error: Option<ErrorCode>,
    /// The destination's own id of the folder, once it was found or made.
    pub dest_ref: Option<String>,
}

/// One listed message, before it has a number.
pub struct NewRow {
    pub identity: IdentityKey,
    pub at: SourceRef,
    pub message_id: Option<String>,
    pub size: Option<u64>,
    pub date: Option<OffsetDateTime>,
    /// `None` unless the job stores subjects.
    pub subject: Option<String>,
}

/// One line of `rows_of`.
pub struct KnownRow {
    pub identity: IdentityKey,
    pub occurrence: u32,
    pub at: SourceRef,
    pub size: Option<u64>,
    /// Ended with `engine:source-gone`.
    pub gone: bool,
    /// The source has the message in another folder now.
    pub moved: bool,
}

/// `key`: that of the copy. It is made with the first folder of the message, wherever the message is now.
pub struct OpenRow {
    pub id: i64,
    pub key: MigrationKey,
    pub identity: IdentityKey,
    pub occurrence: u32,
    pub at: SourceRef,
    pub message_id: Option<String>,
    pub size: Option<u64>,
    pub date: Option<OffsetDateTime>,
    pub subject: Option<String>,
}

/// The one way to build it from a row of a query.
macro_rules! open_row {
    ($row:expr) => {{
        let identity = IdentityKey::stored($row.identity_key);
        let occurrence = $crate::ledger::occurrence($row.occurrence)?;
        let first = $crate::store::decode($row.first_path)?;
        $crate::ledger::OpenRow {
            id: $row.id,
            key: MigrationKey::new(&identity, &first, occurrence),
            identity,
            occurrence,
            at: SourceRef($row.source_ref),
            message_id: $row.message_id,
            size: $crate::ledger::size($row.size_bytes),
            date: $row.message_date,
            subject: $row.subject,
        }
    }};
}
pub(crate) use open_row;

pub enum Outcome<'a> {
    /// The copy, and what is worth knowing about it. `None`: the note that came with the draft stays.
    Migrated(&'a DestId, Option<&'a ErrorCode>),
    Skipped(&'a ErrorCode),
    Failed(&'a ErrorCode),
}

/// The numbers of equal messages (CONTRACTS section 3, "Occurrence"). Pure. One for each listing of a folder.
/// Holds every reference listed so far, and the messages that wait.
#[derive(Default)]
pub struct Numbers {
    listed: HashSet<SourceRef>,
    /// Apart from `listed`: a message that the same listing also gives in readable form is not a repeat.
    unreadable: HashSet<SourceRef>,
    waiting: VecDeque<NewRow>,
}

impl Numbers {
    /// One chunk of the listing, and `rows_of` its identities. Gives what can be stored now, with its number; the rest waits.
    pub fn take(&mut self, chunk: Vec<NewRow>, rows: &[KnownRow]) -> Vec<(u32, NewRow)> {
        let has_rows: HashSet<_> = rows.iter().map(|row| &row.identity).collect();
        let own: HashMap<_, _> = rows
            .iter()
            .map(|row| ((&row.identity, &row.at), row.occurrence))
            .collect();
        let mut counted: HashMap<IdentityKey, u32> = HashMap::new();
        let mut numbered = Vec::new();
        for message in chunk {
            // The pages of a server can shift, so a message can come twice.
            if !self.listed.insert(message.at.clone()) {
                continue;
            }
            if let Some(number) = own.get(&(&message.identity, &message.at)) {
                numbered.push((*number, message));
            } else if has_rows.contains(&message.identity) {
                // Only the end of the listing tells which references are gone.
                self.waiting.push_back(message);
            } else {
                let number = counted.entry(message.identity.clone()).or_default();
                *number += 1;
                numbered.push((*number, message));
            }
        }
        numbered
    }

    /// The reference of an unreadable entry is listed too, so no other message may take its row.
    pub fn unreadable(&mut self, at: &SourceRef) {
        self.unreadable.insert(at.clone());
    }

    /// The first 1,000 messages that wait.
    pub fn waiting(&self) -> &[NewRow] {
        let front = self.waiting.as_slices().0;
        &front[..front.len().min(REST)]
    }

    /// Only after the whole folder is listed: takes `waiting` out and numbers it. `rows` is `rows_of` its identities, read just before.
    pub fn rest(&mut self, rows: &[KnownRow]) -> Vec<(u32, NewRow)> {
        // For each identity the highest number, and the rows whose message is no longer listed.
        let mut known: HashMap<IdentityKey, (u32, Vec<&KnownRow>)> = HashMap::new();
        for row in rows {
            let (highest, free) = known.entry(row.identity.clone()).or_default();
            *highest = row.occurrence.max(*highest);
            let is_listed = self.listed.contains(&row.at) || self.unreadable.contains(&row.at);
            if !is_listed && !row.moved {
                free.push(row);
            }
        }
        for (_, free) in known.values_mut() {
            // A gone row would be copied again, so a done row goes first.
            free.sort_by_key(|row| (row.gone, row.occurrence));
        }
        let count = self.waiting().len();
        self.waiting
            .drain(..count)
            .map(|message| {
                let (highest, free) = known.entry(message.identity.clone()).or_default();
                // An unknown size never fits a known one: a new message could take the row of a
                // copied one, and never be copied.
                let fits = |row: &&KnownRow| row.size == message.size;
                let number = if let Some(index) = free.iter().position(fits) {
                    free.remove(index).occurrence
                } else {
                    *highest += 1;
                    *highest
                };
                (number, message)
            })
            .collect()
    }
}

/// The columns that both reads of `folders` give.
struct FolderColumns {
    id: i64,
    source_path: JsonValue,
    native: String,
    role: String,
    dest_path: JsonValue,
    enumerated_run: Option<i32>,
    reconciled_run: Option<i32>,
    verified_run: Option<i32>,
    error_code: Option<String>,
    dest_ref: Option<String>,
}

impl TryFrom<FolderColumns> for FolderRow {
    type Error = sqlx::Error;

    fn try_from(row: FolderColumns) -> sqlx::Result<Self> {
        Ok(Self {
            id: row.id,
            source: decode(row.source_path)?,
            native: row.native,
            role: word(row.role)?,
            dest: decode(row.dest_path)?,
            enumerated_run: row.enumerated_run,
            reconciled_run: row.reconciled_run,
            verified_run: row.verified_run,
            error: row.error_code.map(|code| ErrorCode::new(&code)),
            dest_ref: row.dest_ref,
        })
    }
}

/// PostgreSQL refuses U+0000 in text.
fn without_nul(text: &str) -> String {
    text.replace('\0', "")
}

pub(crate) fn occurrence(stored: i32) -> sqlx::Result<u32> {
    u32::try_from(stored).map_err(|error| sqlx::Error::Decode(error.into()))
}

/// A size that does not fit counts as unknown.
pub(crate) fn size(stored: Option<i64>) -> Option<u64> {
    stored.and_then(|size| u64::try_from(size).ok())
}

fn identities(messages: &[NewRow]) -> Vec<&str> {
    messages.iter().map(|m| m.identity.as_str()).collect()
}

/// A stored `dest_path` wins over `dest`.
pub async fn save_folder(
    c: &mut PgConnection,
    mailbox: Uuid,
    folder: &Folder,
    dest: &FolderPath,
) -> sqlx::Result<FolderRow> {
    sqlx::query_file_as!(
        FolderColumns,
        "src/sql/save_folder.sql",
        mailbox,
        JsonValue::from(folder.path.segments()),
        folder.native,
        fmt::from_fn(|f| folder.role.serialize(f)).to_string(),
        JsonValue::from(dest.segments())
    )
    .fetch_one(c)
    .await?
    .try_into()
}

pub async fn folders(c: &mut PgConnection, mailbox: Uuid) -> sqlx::Result<Vec<FolderRow>> {
    sqlx::query_file_as!(FolderColumns, "src/sql/folders_of.sql", mailbox)
        .fetch_all(c)
        .await?
        .into_iter()
        .map(FolderRow::try_from)
        .collect()
}

/// Before `seed_chunk` and `seed_failed`, and only for a source with `ids_survive_moves`. Takes the messages out that have a
/// row in another folder already. That row says now that its message is in this one.
pub async fn moved_here(
    c: &mut PgConnection,
    mailbox: Uuid,
    folder: i64,
    run: i32,
    chunk: &mut Vec<NewRow>,
    unreadable: &mut Vec<(SourceRef, ErrorCode)>,
) -> sqlx::Result<()> {
    let read = chunk.iter().map(|m| (&*m.at.0, Some(m.identity.as_str())));
    let all = read.chain(unreadable.iter().map(|(at, _)| (&*at.0, None)));
    let (at, identities): (Vec<_>, Vec<_>) = all.unzip();
    let rows = sqlx::query_file!(
        "src/sql/moved_here.sql",
        mailbox,
        folder,
        run,
        &at as &[&str],
        &identities as &[Option<&str>]
    );
    let rows = rows.fetch_all(c).await?.into_iter();
    let rows = rows.filter(|row| row.is_elsewhere == Some(true));
    let elsewhere: HashSet<_> = rows.map(|row| SourceRef(row.source_ref)).collect();
    chunk.retain(|message| !elsewhere.contains(&message.at));
    unreadable.retain(|(at, _)| !elsewhere.contains(at));
    Ok(())
}

/// `rows_of`, `Numbers::take`, `seed`, `readable_again`. At most 1,000 messages.
/// After an error `numbers` is of no use any more: list the folder again.
pub async fn seed_chunk(
    c: &mut PgConnection,
    mailbox: Uuid,
    folder: i64,
    run: i32,
    numbers: &mut Numbers,
    chunk: Vec<NewRow>,
) -> sqlx::Result<()> {
    let at: Vec<_> = chunk.iter().map(|message| message.at.clone()).collect();
    let rows = rows_of(c, folder, &identities(&chunk)).await?;
    seed(c, mailbox, folder, run, &numbers.take(chunk, &rows)).await?;
    readable_again(c, folder, &at).await?;
    Ok(())
}

/// `rows_of`, `Numbers::rest`, `seed`, `readable_again`. `false`: no message was waiting. Called until then, after the last chunk and before `close_gone`.
pub async fn seed_rest(
    c: &mut PgConnection,
    mailbox: Uuid,
    folder: i64,
    run: i32,
    numbers: &mut Numbers,
) -> sqlx::Result<bool> {
    if numbers.waiting().is_empty() {
        return Ok(false);
    }
    let rows = rows_of(c, folder, &identities(numbers.waiting())).await?;
    // The entry may have come as unreadable too, while its message waited.
    let at: Vec<_> = numbers.waiting().iter().map(|m| m.at.clone()).collect();
    seed(c, mailbox, folder, run, &numbers.rest(&rows)).await?;
    readable_again(c, folder, &at).await?;
    Ok(true)
}

pub async fn rows_of(
    c: &mut PgConnection,
    folder: i64,
    identities: &[&str],
) -> sqlx::Result<Vec<KnownRow>> {
    sqlx::query_file!("src/sql/rows_of.sql", folder, identities as &[&str])
        .fetch_all(c)
        .await?
        .into_iter()
        .map(|row| {
            Ok(KnownRow {
                identity: IdentityKey::stored(row.identity_key),
                occurrence: occurrence(row.occurrence)?,
                at: SourceRef(row.source_ref),
                size: size(row.size_bytes),
                gone: row.gone.unwrap_or_default(),
                moved: row.moved.unwrap_or_default(),
            })
        })
        .collect()
}

pub async fn seed(
    c: &mut PgConnection,
    mailbox: Uuid,
    folder: i64,
    run: i32,
    rows: &[(u32, NewRow)],
) -> sqlx::Result<()> {
    let numbers = rows
        .iter()
        .map(|(number, _)| i32::try_from(*number))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| sqlx::Error::Encode(error.into()))?;
    let messages = || rows.iter().map(|(_, message)| message);
    let identities: Vec<_> = messages().map(|m| m.identity.as_str()).collect();
    let at: Vec<_> = messages().map(|m| m.at.0.as_str()).collect();
    let message_ids: Vec<_> = messages()
        .map(|m| {
            let id = m.message_id.as_deref().map(without_nul);
            id.filter(|id| id.len() <= MAX_MESSAGE_ID_BYTES)
        })
        .collect();
    let sizes: Vec<_> = messages()
        .map(|m| m.size.and_then(|size| i64::try_from(size).ok()))
        .collect();
    let dates: Vec<_> = messages().map(|m| m.date).collect();
    let subjects: Vec<_> = messages()
        .map(|m| m.subject.as_deref().map(without_nul))
        .collect();
    sqlx::query_file!(
        "src/sql/seed.sql",
        mailbox,
        folder,
        run,
        &identities as &[&str],
        &numbers,
        &at as &[&str],
        &message_ids as &[Option<String>],
        &sizes as &[Option<i64>],
        &dates as &[Option<OffsetDateTime>],
        &subjects as &[Option<String>]
    )
    .execute(c)
    .await?;
    Ok(())
}

/// Stores nothing when this run already has a row for the reference that did not end as gone, or when its message is Migrated.
pub async fn seed_failed(
    c: &mut PgConnection,
    mailbox: Uuid,
    folder: i64,
    run: i32,
    at: &SourceRef,
    code: &ErrorCode,
) -> sqlx::Result<()> {
    let identity = IdentityKey::unreadable(at);
    sqlx::query_file!(
        "src/sql/seed_failed.sql",
        mailbox,
        folder,
        run,
        identity.as_str(),
        at.0,
        code.as_str()
    )
    .execute(c)
    .await?;
    Ok(())
}

/// Deletes the rows that `seed_failed` made for these references: the messages can be read now, and `seed` gave them rows of their own.
pub async fn readable_again(
    c: &mut PgConnection,
    folder: i64,
    at: &[SourceRef],
) -> sqlx::Result<u64> {
    let keys: Vec<_> = at.iter().map(IdentityKey::unreadable).collect();
    let keys: Vec<_> = keys.iter().map(IdentityKey::as_str).collect();
    let done = sqlx::query_file!("src/sql/readable_again.sql", folder, &keys as &[&str])
        .execute(c)
        .await?;
    Ok(done.rows_affected())
}

pub async fn close_gone(c: &mut PgConnection, folder: i64, run: i32) -> sqlx::Result<u64> {
    let done = sqlx::query_file!("src/sql/close_gone.sql", folder, run)
        .execute(c)
        .await?;
    Ok(done.rows_affected())
}

/// Also sets the repairs of the folder back to 0.
pub async fn folder_listed(c: &mut PgConnection, folder: i64, run: i32) -> sqlx::Result<()> {
    sqlx::query_file!("src/sql/folder_listed.sql", folder, run)
        .execute(c)
        .await?;
    Ok(())
}

pub async fn mailbox_listed(c: &mut PgConnection, mailbox: Uuid, run: i32) -> sqlx::Result<()> {
    sqlx::query_file!("src/sql/mailbox_listed.sql", mailbox, run)
        .execute(c)
        .await?;
    Ok(())
}

/// Belongs into a claim that will list.
pub async fn clear_folder_errors(c: &mut PgConnection, mailbox: Uuid) -> sqlx::Result<()> {
    sqlx::query_file!("src/sql/clear_folder_errors.sql", mailbox)
        .execute(c)
        .await?;
    Ok(())
}

/// Stores the code. The open rows of the folder are Failed with it.
pub async fn folder_refused(
    c: &mut PgConnection,
    folder: i64,
    run: i32,
    code: &ErrorCode,
) -> sqlx::Result<()> {
    sqlx::query_file!("src/sql/folder_refused.sql", folder, run, code.as_str())
        .execute(c)
        .await?;
    Ok(())
}

/// The first code of the mailbox.
pub async fn folder_error(c: &mut PgConnection, mailbox: Uuid) -> sqlx::Result<Option<ErrorCode>> {
    let code = sqlx::query_file_scalar!("src/sql/folder_error.sql", mailbox)
        .fetch_optional(c)
        .await?;
    Ok(code.flatten().map(|code| ErrorCode::new(&code)))
}

/// What the check of this run found.
pub struct VerifyResult {
    /// Copies that are at no place of the destination.
    pub missing: i32,
    /// A folder has no number, though the source lets us read it.
    pub unchecked: bool,
    /// The source has mail that this run did not list.
    pub source_changed: bool,
}

pub async fn verify_result(c: &mut PgConnection, mailbox: Uuid) -> sqlx::Result<VerifyResult> {
    let found = sqlx::query_file!("src/sql/verify_result.sql", mailbox)
        .fetch_one(c)
        .await?;
    // `coalesce` is never null, but `sqlx` cannot see that.
    Ok(VerifyResult {
        missing: found.missing.unwrap_or_default(),
        unchecked: found.unchecked.unwrap_or_default(),
        source_changed: found.source_changed.unwrap_or_default(),
    })
}

/// The messages that the source has in the folder, 1,000 at a time, after the row `after`.
pub async fn open_rows(
    c: &mut PgConnection,
    mailbox: Uuid,
    folder: i64,
    after: i64,
) -> sqlx::Result<Vec<OpenRow>> {
    sqlx::query_file!("src/sql/open_rows.sql", mailbox, folder, after)
        .fetch_all(c)
        .await?
        .into_iter()
        .map(|row| Ok(open_row!(row)))
        .collect()
}

/// Mail that the destination already has. A row in `Writing` counts as copied by `run`, any other as already there.
pub async fn adopt(
    c: &mut PgConnection,
    folder: i64,
    run: i32,
    found: &[(i64, DestId)],
) -> sqlx::Result<u64> {
    let (rows, ids): (Vec<_>, Vec<_>) = found.iter().map(|(row, id)| (*row, id.0.as_str())).unzip();
    let done = sqlx::query_file!("src/sql/adopt.sql", folder, run, &rows, &ids as &[&str])
        .execute(c)
        .await?;
    Ok(done.rows_affected())
}

/// `None`: already done.
pub async fn begin_write(c: &mut PgConnection, row: i64) -> sqlx::Result<Option<Attempt>> {
    let row = sqlx::query_file!("src/sql/begin_write.sql", row)
        .fetch_optional(c)
        .await?;
    Ok(row.map(|row| match row.attempts {
        1 => Attempt::First,
        _ => Attempt::Repeat {
            draft: row.dest_id.map(DestId),
        },
    }))
}

/// Stores where the copies of the folder lie.
pub async fn folder_dest(c: &mut PgConnection, folder: i64, native: &str) -> sqlx::Result<()> {
    sqlx::query_file!("src/sql/folder_dest.sql", folder, native)
        .execute(c)
        .await?;
    Ok(())
}

/// The copies of the other messages with the identity of this row, in every folder.
pub async fn taken_ids(c: &mut PgConnection, row: i64) -> sqlx::Result<Vec<DestId>> {
    let ids = sqlx::query_file_scalar!("src/sql/taken_ids.sql", row);
    Ok(ids.fetch_all(c).await?.into_iter().map(DestId).collect())
}

/// Takes the last `begin_write` back: the destination refused the message, and stores no key.
pub async fn write_refused(c: &mut PgConnection, row: i64) -> sqlx::Result<()> {
    sqlx::query_file!("src/sql/write_refused.sql", row)
        .execute(c)
        .await?;
    Ok(())
}

/// Whether a copy that no row has can be that of another message with the identity of this row.
pub async fn has_open_twin(c: &mut PgConnection, row: i64) -> sqlx::Result<bool> {
    let is_there = sqlx::query_file_scalar!("src/sql/has_open_twin.sql", row);
    is_there.fetch_one(c).await
}

/// `note`: what the message will be told of when it has arrived. The next run can find the copy without another write.
pub async fn note_draft(
    c: &mut PgConnection,
    row: i64,
    id: &DestId,
    note: Option<&ErrorCode>,
) -> sqlx::Result<()> {
    let note = note.map(ErrorCode::as_str);
    sqlx::query_file!("src/sql/note_draft.sql", row, id.0, note)
        .execute(c)
        .await?;
    Ok(())
}

/// `false`: it was done before.
pub async fn finish_row(
    c: &mut PgConnection,
    row: i64,
    run: i32,
    outcome: Outcome<'_>,
) -> sqlx::Result<bool> {
    let (status, id, code) = match outcome {
        Outcome::Migrated(id, note) => {
            let note = note.map(ErrorCode::as_str);
            ("Migrated", Some(id.0.as_str()), note)
        }
        Outcome::Skipped(code) => ("Skipped", None, Some(code.as_str())),
        Outcome::Failed(code) => ("Failed", None, Some(code.as_str())),
    };
    let done = sqlx::query_file!("src/sql/finish_row.sql", row, status, id, code, run)
        .execute(c)
        .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn counts(c: &mut PgConnection, mailbox: Uuid, run: i32) -> sqlx::Result<Counts> {
    let row = sqlx::query_file!("src/sql/counts.sql", mailbox, run)
        .fetch_one(c)
        .await?;
    // `count` is never null, but `sqlx` cannot see that.
    Ok(Counts {
        total: row.total.unwrap_or_default(),
        migrated: row.migrated.unwrap_or_default(),
        skipped: row.skipped.unwrap_or_default(),
        failed: row.failed.unwrap_or_default(),
    })
}

/// For the repair of a message that the destination lost. Leaves an open row as it is, because that row may know its draft.
pub async fn reopen_row(c: &mut PgConnection, row: i64, run: i32) -> sqlx::Result<()> {
    sqlx::query_file!("src/sql/reopen_row.sql", row, run)
        .execute(c)
        .await?;
    Ok(())
}
