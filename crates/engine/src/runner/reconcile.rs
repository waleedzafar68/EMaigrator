//! Steps 3 and 4 in mode `Reconcile`: compares the two live mailboxes, copies what is missing and adds
//! missing attachments. The two listings decide. The ledger is where the result goes, and it remembers
//! which copy belongs to which message. Nothing here deletes or replaces mail; only `write` removes the half
//! copy that a stop left behind.
//!
//! The destination belongs to a person who works in it. When it is not certain which message or which file is
//! missing, nothing is changed and the row fails with a code. A copy with our key was complete, because the key
//! comes last, so it is never repaired: what the user took out of it stays out.
//!
//! Known limits:
//! - Copied again: a message with neither a Message-ID nor a key of ours. A message that lay in another folder
//!   than ours before the first reconcile, or was moved there while `note_copies` ran: the same Message-ID in
//!   another folder can be another message of the source. The mail of a folder that was renamed at the source.
//!   Mail that a retention rule moved to the online archive.
//! - Messages with one Message-ID that are equal in time, size, files and (where it is stored) subject count as
//!   one text, so each of their copies is right for each of them.
//! - One message and one entry with its Message-ID are a match, whatever they hold. So a draft that was written
//!   on after the other tool had copied it counts as copied, and of two equal Message-IDs in two source folders
//!   that go to one folder the wrong one can count as missing.
//! - A text part that the source marks as inline is no attachment (`mime::attachments`), so nobody misses it.

use std::collections::{BTreeMap, HashMap, HashSet};

use emaigrator_core::{
    AttachmentMeta, Attachments, DestEntry, DestId, ErrorClass, ErrorCode, Folder, IdentityKey,
    ListItem, ListQuery, MailError, MigrationKey, RawMessage, SourceRef, lower, mime,
};
use futures_util::{StreamExt, TryStreamExt};
use sqlx::PgTransaction;
use tokio::sync::SemaphorePermit;

use super::mailbox::{
    CHUNK, Names, Route, Unit, caught, copy_row, failure, find_moved, lock, or_gone, wanted,
};
use crate::ledger::{self, FolderRow, OpenRow, open_row};

type R<T> = Result<T, MailError>;

/// A message whose copy the destination should have, or gets now.
struct Row {
    message: OpenRow,
    key: MigrationKey,
    /// Migrated by this run or an earlier one.
    done: bool,
    /// The id of its copy, as the last run knew it.
    copy: Option<DestId>,
}

impl Row {
    /// The ledger says already that this is the copy.
    fn knows(&self, copy: &DestId) -> bool {
        self.done && self.copy.as_ref() == Some(copy)
    }

    /// The row had a copy, and none with its key is in its folder. `keys`: those that are there.
    fn lost(&self, keys: &HashSet<MigrationKey>) -> bool {
        self.copy.is_some() && !keys.contains(&self.key)
    }
}

#[derive(Clone)]
struct Place {
    /// `None`: in the own destination folder of its row.
    folder: Option<Folder>,
    id: DestId,
    /// It has our key.
    ours: bool,
}

/// This run has nothing to do in the folder.
fn is_over(unit: &Unit<'_>, folder: &FolderRow) -> bool {
    folder.reconciled_run == Some(unit.hold.run_no()) || folder.error.is_some()
}

/// Before the first folder is worked on. The copy of another tool has no key of ours, so once the user has moved
/// it only its id can tell whose copy it is. This stores the id of each one that is certain in its open row.
/// What the user moves before this pass has read its folder is copied again.
pub(super) async fn note_copies(
    unit: &Unit<'_>,
    folders: &[FolderRow],
    dests: &mut HashMap<i64, Folder>,
) -> R<()> {
    let hold = unit.hold;
    for folder in folders.iter().filter(|folder| !is_over(unit, folder)) {
        let (rows, foreign) = rows_of(unit, folder).await?;
        let is_new = |row: &Row| !row.done && row.copy.is_none();
        if !rows.iter().any(is_new) {
            continue;
        }
        let route = unit.route(folder, dests).await?;
        let mut entries = entries_of(unit, &route).await?;
        // Not there after a restart. Then fewer copies are certain here, and the folder itself lists again.
        let names = lock(&unit.names).remove(&folder.id);
        let none = Names::new();
        let mut found = Found::new(&rows, names.as_ref().unwrap_or(&none), foreign);
        found.by_held_id(&entries);
        found.by_match(unit, &route, &mut entries).await?;
        // Only these: a look that finds nothing new is no progress.
        let copies = rows.iter().zip(&found.places);
        let copies = copies.filter(|(row, _)| is_new(row));
        let copies =
            copies.filter_map(|(row, place)| Some((row.message.id, place.as_ref()?.id.0.clone())));
        let (ids, copies): (Vec<_>, Vec<_>) = copies.unzip();
        lock(&unit.names).extend(names.map(|names| (folder.id, names)));
        for (ids, copies) in ids.chunks(CHUNK).zip(copies.chunks(CHUNK)) {
            let mut tx = hold.fenced().await?;
            let store = sqlx::query_file!("src/sql/note_copies.sql", folder.id, ids, copies);
            hold.db(store.execute(&mut *tx)).await?;
            hold.db(tx.commit()).await?;
            hold.made_progress().await?;
        }
    }
    Ok(())
}

pub(super) async fn reconcile_folder(
    unit: &Unit<'_>,
    folder: FolderRow,
    dests: &mut HashMap<i64, Folder>,
) -> R<()> {
    let (hold, id) = (unit.hold, folder.id);
    if is_over(unit, &folder) {
        return Ok(());
    }
    let (mut rows, foreign) = rows_of(unit, &folder).await?;
    if !rows.is_empty() {
        let names = match names_of(unit, &folder).await {
            Err(error) if error.class == ErrorClass::Rejected => {
                return unit.leave_out(id, &error.code).await;
            }
            names => names?,
        };
        if names.is_none() {
            // The source has the folder no more, so nothing of it can be repaired.
            rows.retain(|row| !row.done);
        }
        if !rows.is_empty() {
            let route = unit.route(&folder, dests).await?;
            repair(unit, id, &route, &rows, foreign, &names.unwrap_or_default()).await?;
        }
    }
    let mut tx = hold.fenced().await?;
    let save = sqlx::query_file!("src/sql/save_reconciled.sql", id, hold.run_no());
    hold.db(save.execute(&mut *tx)).await?;
    hold.count(&mut tx).await?;
    hold.db(tx.commit()).await?;
    hold.made_progress().await
}

/// The rows to look at, and the ids at the destination that belong to other rows or are drafts.
async fn rows_of(unit: &Unit<'_>, folder: &FolderRow) -> R<(Vec<Row>, HashSet<DestId>)> {
    let hold = unit.hold;
    let read = async {
        let mut conn = hold.pool().acquire().await?;
        let elsewhere = sqlx::query_file_scalar!("src/sql/ids_elsewhere.sql", folder.id);
        let elsewhere = elsewhere.fetch_all(&mut *conn).await?;
        let mut foreign: HashSet<_> = elsewhere.into_iter().flatten().map(DestId).collect();
        let mut rows = Vec::new();
        let mut stored = sqlx::query_file!("src/sql/folder_rows.sql", folder.id).fetch(&mut *conn);
        while let Some(row) = stored.try_next().await? {
            let done = row.status == "Migrated";
            let is_open = matches!(row.status.as_str(), "Pending" | "Writing");
            let mut copy = row.dest_id.map(DestId);
            // The id of an open row that was ever written is its draft. A Failed one failed in this run.
            if (is_open && row.attempts > 0) || row.status == "Failed" {
                foreign.extend(copy.take());
            }
            if !done && !is_open {
                continue;
            }
            let message = open_row!(row);
            rows.push(Row {
                key: MigrationKey::new(&message.identity, &folder.source, message.occurrence),
                message,
                done,
                copy,
            });
        }
        Ok::<_, sqlx::Error>((rows, foreign))
    };
    hold.db(read).await
}

/// The attachments of each source message. An earlier claim may have listed the folder, so
/// it is listed once more then. `None`: the source has no such folder, or it cannot hold mail.
async fn names_of(unit: &Unit<'_>, folder: &FolderRow) -> R<Option<Names>> {
    let (hold, id) = (unit.hold, folder.id);
    let known = lock(&unit.names).remove(&id);
    if known.is_some() {
        return Ok(known);
    }
    let all = async || hold.call(|| unit.from.list_folders()).await;
    let all = unit.source_folders.get_or_try_init(all).await?;
    let source = all.iter().find(|at| at.path == folder.source);
    let Some(source) = source.filter(|at| at.selectable) else {
        return Ok(None);
    };
    let window = unit.settings.window;
    let query = ListQuery {
        window,
        attachments: true,
    };
    let list = async || {
        let mut items = unit.from.list_messages(source, query);
        while let Some(item) = items.next().await {
            if let ListItem::Message(meta) = item?
                && wanted(&meta, window)
            {
                unit.keep_names(id, &meta);
            }
        }
        Ok(())
    };
    or_gone(hold.call(list).await)?;
    Ok(Some(lock(&unit.names).remove(&id).unwrap_or_default()))
}

/// Finds the copy of each row, then does what is left to do for it.
async fn repair(
    unit: &Unit<'_>,
    folder: i64,
    route: &Route,
    rows: &[Row],
    foreign: HashSet<DestId>,
    names: &Names,
) -> R<()> {
    let hold = unit.hold;
    let found = find(unit, route, rows, foreign, names).await?;
    let (mut complete, mut work, mut unclear) = (Vec::new(), Vec::new(), Vec::new());
    for (at, (row, place)) in rows.iter().zip(&found.places).enumerate() {
        let files = files_of(names, row);
        match place {
            Some(place) if place.ours || has_none(files) => complete.push((row, &place.id)),
            None if found.unclear.contains(&at) => unclear.push((row, None)),
            place => work.push((row.message.identity.clone(), (row, place, files))),
        }
    }
    for chunk in complete.chunks(CHUNK) {
        hold.check().await?;
        settle(unit, folder, chunk).await?;
    }
    unit.in_groups(work, |(row, place, files)| async move {
        match place {
            Some(place) => add_missing(unit, folder, route, row, place, files).await,
            None => copy_again(unit, route, row).await,
        }
    })
    .await?;
    // Last and at once: when only some of them had failed, the next claim could take what is left for a match.
    fail(unit, &unclear, &ErrorCode::new("engine:same-message-id")).await
}

fn files_of<'a>(names: &'a Names, row: &Row) -> &'a Attachments {
    names.get(&row.message.at).unwrap_or(&Attachments::Unknown)
}

/// The message has nothing that a copy could lack.
fn has_none(files: &Attachments) -> bool {
    matches!(files, Attachments::Known(files) if files.iter().all(|file| is(file, &TAKEN_IN)))
}

async fn entries_of(unit: &Unit<'_>, route: &Route) -> R<Vec<DestEntry>> {
    let list = || unit.to.list_entries(&route.dest, false).try_collect();
    or_gone(unit.hold.call(list).await)
}

/// Where the copy of each row is. `foreign`: ids that are no copy of `rows`.
async fn find<'a>(
    unit: &Unit<'_>,
    route: &Route,
    rows: &'a [Row],
    foreign: HashSet<DestId>,
    names: &'a Names,
) -> R<Found<'a>> {
    let mut entries = entries_of(unit, route).await?;
    let known: HashSet<_> = {
        let mut found = Found::new(rows, names, foreign.clone());
        let keys = found.by_held_id(&entries);
        // When the user moved the copy of a row, an equal one here belongs to another row.
        let is_moved = |(row, place): (&Row, &Option<Place>)| place.is_none() && row.lost(&keys);
        if !rows.iter().zip(&found.places).any(is_moved) {
            found.by_match(unit, route, &mut entries).await?;
            if found.places.iter().all(Option::is_some) {
                return Ok(found);
            }
        }
        entries.iter().map(|entry| entry.id.clone()).collect()
    };

    // The pages of a list shift when the user deletes a message meanwhile, and then one is left out.
    let again = entries_of(unit, route).await?.into_iter();
    entries.extend(again.filter(|entry| !known.contains(&entry.id)));
    let mut found = Found::new(rows, names, foreign);
    let keys = found.by_held_id(&entries);
    found.moved(unit, |row| row.lost(&keys)).await?;
    found.by_match(unit, route, &mut entries).await?;
    found.moved(unit, |_| true).await?;
    Ok(found)
}

/// The copies found so far. No copy answers for two rows.
struct Found<'a> {
    rows: &'a [Row],
    names: &'a Names,
    places: Vec<Option<Place>>,
    /// Rows without a place that may have a copy all the same.
    unclear: HashSet<usize>,
    /// Without a key of ours an entry may be the copy of only one row.
    taken: HashSet<DestId>,
}

impl<'a> Found<'a> {
    fn new(rows: &'a [Row], names: &'a Names, taken: HashSet<DestId>) -> Self {
        Self {
            rows,
            names,
            places: vec![None; rows.len()],
            unclear: HashSet::new(),
            taken,
        }
    }

    /// A row keeps the copy that it had. One with the key of another row was never its own. Returns the keys
    /// that are here: `by_match` finds those.
    fn by_held_id(&mut self, entries: &[DestEntry]) -> HashSet<MigrationKey> {
        let keys: HashSet<_> = entries.iter().filter_map(|entry| entry.key).collect();
        let others = entries.iter().filter(|entry| entry.key.is_none());
        let others: HashSet<_> = others.map(|entry| &entry.id).collect();
        for (row, place) in self.rows.iter().zip(&mut self.places) {
            if let Some(id) = &row.copy
                && !keys.contains(&row.key)
                && others.contains(id)
                && self.taken.insert(id.clone())
            {
                *place = Some(Place {
                    folder: None,
                    id: id.clone(),
                    ours: false,
                });
            }
        }
        keys
    }

    async fn by_match(
        &mut self,
        unit: &Unit<'_>,
        route: &Route,
        entries: &mut [DestEntry],
    ) -> R<()> {
        let open = |at: &usize| self.places[*at].is_none();
        let open: Vec<_> = (0..self.rows.len()).filter(open).collect();
        let wanted = open.iter().map(|&at| Wanted {
            row: &self.rows[at],
            files: match files_of(self.names, &self.rows[at]) {
                Attachments::Known(files) => Some(files),
                Attachments::Unknown => None,
            },
        });
        let wanted: Vec<_> = wanted.collect();
        let is_free = |entry: &DestEntry| entry.key.is_some() || !self.taken.contains(&entry.id);
        let free = (0..entries.len()).filter(|&at| is_free(&entries[at]));
        let free: Vec<_> = free.collect();
        let look = |entries: &[DestEntry]| {
            let free: Vec<_> = free.iter().map(|&at| &entries[at]).collect();
            match_rows(&wanted, &free)
        };
        let mut found = look(entries);
        if !found.ask.is_empty() {
            for &at in &found.ask {
                let entry = &mut entries[free[at]];
                let files = || unit.to.attachments_of(&route.dest, &entry.id);
                match unit.hold.call(files).await {
                    // It vanished meanwhile, or the server cannot show it.
                    Err(error)
                        if matches!(error.class, ErrorClass::Rejected | ErrorClass::Gone) => {}
                    files => entry.attachments = files?,
                }
            }
            found = look(entries);
        }
        for (at, found) in open.into_iter().zip(found.rows) {
            match found {
                Match::Entry(entry) => {
                    let entry = &entries[free[entry]];
                    self.places[at] = Some(Place {
                        folder: None,
                        id: entry.id.clone(),
                        ours: entry.key.is_some(),
                    });
                }
                Match::Missing => {}
                Match::Unclear => _ = self.unclear.insert(at),
            }
        }
        Ok(())
    }

    /// Looks in every folder for the rows without a copy that `which` names.
    async fn moved(&mut self, unit: &Unit<'_>, which: impl Fn(&Row) -> bool) -> R<()> {
        for (row, place) in self.rows.iter().zip(&mut self.places) {
            if place.is_none() && which(row) {
                let held = row.copy.as_ref().filter(|&id| !self.taken.contains(id));
                let ours = find_moved(unit, row.key, None).await?;
                let (is_ours, there) = match ours {
                    None => (false, find_moved(unit, row.key, held).await?),
                    ours => (true, ours),
                };
                if let Some((folder, id)) = there {
                    self.taken.insert(id.clone());
                    *place = Some(Place {
                        folder: Some(folder),
                        id,
                        ours: is_ours,
                    });
                }
            }
        }
        Ok(())
    }
}

/// A row without a place yet, and the attachments of its message as the listing names them.
pub(super) struct Wanted<'a> {
    row: &'a Row,
    /// `None`: nobody knows.
    files: Option<&'a [AttachmentMeta]>,
}

impl Wanted<'_> {
    /// Nobody could tell the two messages apart, so each copy is right for either.
    fn is_like(&self, other: &Self) -> bool {
        let (one, two) = (&self.row.message, &other.row.message);
        (one.date, one.size, &one.subject) == (two.date, two.size, &two.subject)
            && self.files.is_some()
            && self.files == other.files
    }

    fn is_complete_in(&self, entry: &DestEntry) -> bool {
        self.files.is_some_and(|files| match &entry.attachments {
            _ if files.is_empty() => true,
            Attachments::Known(there) => has_all(files, there),
            Attachments::Unknown => false,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Match {
    /// The index of its copy.
    Entry(usize),
    Missing,
    Unclear,
}

pub(super) struct Matched {
    rows: Vec<Match>,
    /// Entries whose attachments would tell more.
    ask: Vec<usize>,
}

/// To compare the attachments of more pairs than this, only for messages with one Message-ID, takes too long.
const LARGEST_GROUP: usize = 10_000;

/// Pure: what the own destination folder has for each row. No entry is used twice. First by our key. Then by
/// Message-ID, but only an entry without a key: one with a key is the copy of another message.
pub(super) fn match_rows(rows: &[Wanted<'_>], entries: &[&DestEntry]) -> Matched {
    let mut by_key: HashMap<_, Vec<_>> = HashMap::new();
    let mut groups: BTreeMap<_, (Vec<_>, Vec<_>)> = BTreeMap::new();
    for (at, entry) in entries.iter().enumerate() {
        if let Some(key) = entry.key {
            by_key.entry(key).or_default().push(at);
        } else if let Some(id) = &entry.message_id
            && let Some(identity) = IdentityKey::from_message_id(id)
        {
            let group = groups.entry(identity.as_str().to_owned()).or_default();
            group.1.push(at);
        }
    }
    let mut found = Matched {
        rows: vec![Match::Missing; rows.len()],
        ask: Vec::new(),
    };
    for (at, Wanted { row, .. }) in rows.iter().enumerate() {
        if let Some(ours) = by_key.get(&row.key) {
            // The user can have made a second one.
            let own = ours
                .iter()
                .find(|&&at| Some(&entries[at].id) == row.copy.as_ref());
            found.rows[at] = Match::Entry(*own.unwrap_or(&ours[0]));
        } else if let Some(group) = groups.get_mut(row.message.identity.as_str()) {
            group.0.push(at);
        }
    }
    for (_, (open, free)) in groups {
        match_group(rows, entries, open, free, &mut found);
    }
    found
}

/// Pure: messages with one Message-ID, and the entries with it. Repeats what is certain until nothing changes.
fn match_group(
    rows: &[Wanted<'_>],
    entries: &[&DestEntry],
    mut open: Vec<usize>,
    mut free: Vec<usize>,
    found: &mut Matched,
) {
    loop {
        if open.is_empty() || free.is_empty() {
            return;
        }
        let mut pairs = by_date(rows, entries, &open, &free);
        if pairs.is_empty() {
            pairs = by_files(rows, entries, &open, &free);
        }
        if pairs.is_empty() {
            break;
        }
        for (row, entry) in pairs {
            found.rows[row] = Match::Entry(entry);
            open.retain(|&at| at != row);
            free.retain(|&at| at != entry);
        }
    }

    let is_equal = open.len() == 1 || open.iter().all(|&at| rows[at].is_like(&rows[open[0]]));
    let equal = is_equal && free.len() <= open.len();
    let pairs = if equal {
        Some(open.iter().copied().zip(free.iter().copied()).collect())
    } else {
        all_complete(rows, entries, &open, &free)
    };
    if let Some(pairs) = pairs {
        for (row, entry) in pairs {
            found.rows[row] = Match::Entry(entry);
        }
        return;
    }
    let has_files = open
        .iter()
        .any(|&at| rows[at].files.is_some_and(|files| !files.is_empty()));
    if has_files && open.len() * free.len() <= LARGEST_GROUP {
        let unknown = |at: &usize| entries[*at].attachments == Attachments::Unknown;
        found.ask.extend(free.into_iter().filter(unknown));
    }
    for at in open {
        found.rows[at] = Match::Unclear;
    }
}

/// One row and one entry were received in the same second, and no other one of the group.
fn by_date(
    rows: &[Wanted<'_>],
    entries: &[&DestEntry],
    open: &[usize],
    free: &[usize],
) -> Vec<(usize, usize)> {
    let mut dates: BTreeMap<_, (Vec<_>, Vec<_>)> = BTreeMap::new();
    for &at in open {
        if let Some(date) = rows[at].row.message.date {
            let date = dates.entry(date.unix_timestamp()).or_default();
            date.0.push(at);
        }
    }
    for &at in free {
        if let Some(date) = entries[at].received_at {
            let date = dates.entry(date.unix_timestamp()).or_default();
            date.1.push(at);
        }
    }
    let pair = |(rows, entries): (Vec<_>, Vec<_>)| match (&rows[..], &entries[..]) {
        (&[row], &[entry]) => Some((row, entry)),
        _ => None,
    };
    dates.into_values().filter_map(pair).collect()
}

/// An entry with a file that a message does not have is no copy of that message. When this leaves one row, the
/// entry is its copy, whatever it lacks.
fn by_files(
    rows: &[Wanted<'_>],
    entries: &[&DestEntry],
    open: &[usize],
    free: &[usize],
) -> Vec<(usize, usize)> {
    let mut copies: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for &at in free {
        let Attachments::Known(there) = &entries[at].attachments else {
            return Vec::new();
        };
        let mut can = Vec::new();
        for &row in open {
            let Some(files) = rows[row].files else {
                return Vec::new();
            };
            if has_all(there, files) {
                can.push(row);
            }
        }
        if let [row] = can[..] {
            copies.entry(row).or_default().push(at);
        }
    }
    let choose = |(row, copies): (usize, Vec<usize>)| {
        if let [one] = copies[..] {
            return Some((row, one));
        }
        let complete = |&at: &usize| rows[row].is_complete_in(entries[at]);
        Some((row, copies.into_iter().find(complete)?))
    };
    copies.into_iter().filter_map(choose).collect()
}

/// An entry for each row, and none of them lacks a file: then nothing is missing, whichever is whose.
fn all_complete(
    rows: &[Wanted<'_>],
    entries: &[&DestEntry],
    open: &[usize],
    free: &[usize],
) -> Option<Vec<(usize, usize)>> {
    if open.len() > free.len() {
        return None;
    }
    let (mut open, mut free) = (open.to_vec(), free.to_vec());
    // A row without files takes any entry, so it comes last.
    open.sort_by_key(|&at| std::cmp::Reverse(rows[at].files.map_or(0, <[_]>::len)));
    let choose = |row: usize| {
        let complete = |&at: &usize| rows[row].is_complete_in(entries[at]);
        Some((row, free.remove(free.iter().position(complete)?)))
    };
    open.into_iter().map(choose).collect()
}

/// Stores the copies that need nothing.
async fn settle(unit: &Unit<'_>, folder: i64, complete: &[(&Row, &DestId)]) -> R<()> {
    let hold = unit.hold;
    if complete.iter().all(|(row, id)| row.knows(id)) {
        return Ok(());
    }
    let mut tx = hold.fenced().await?;
    store_place(unit, &mut tx, folder, complete).await?;
    hold.db(tx.commit()).await?;
    let opened = complete.iter().filter(|(row, _)| !row.done).count();
    lock(&hold.progress).counts.skipped += i32::try_from(opened).unwrap_or(i32::MAX);
    hold.made_progress().await
}

/// An open row is done now. A done row gets the id that its copy has now, or the check at the end would call
/// the message missing.
async fn store_place(
    unit: &Unit<'_>,
    tx: &mut PgTransaction<'_>,
    folder: i64,
    found: &[(&Row, &DestId)],
) -> R<()> {
    let hold = unit.hold;
    let open = found.iter().filter(|(row, _)| !row.done);
    let open: Vec<_> = open
        .map(|(row, id)| (row.message.id, (*id).clone()))
        .collect();
    if !open.is_empty() {
        hold.db(ledger::adopt(tx, folder, hold.run_no(), &open))
            .await?;
    }
    for (row, id) in found {
        if row.done && !row.knows(id) {
            let store = sqlx::query_file!("src/sql/new_dest_id.sql", row.message.id, id.0);
            hold.db(store.execute(&mut **tx)).await?;
        }
    }
    Ok(())
}

/// The destination does not have the message.
async fn copy_again(unit: &Unit<'_>, route: &Route, row: &Row) -> R<()> {
    let hold = unit.hold;
    if row.done {
        // Right before its copy: after a stop the other rows still say what is there.
        let mut tx = hold.fenced().await?;
        hold.db(ledger::reopen_row(&mut tx, row.message.id, hold.run_no()))
            .await?;
        hold.db(tx.commit()).await?;
        not_done(unit);
    }
    copy_row(unit, route, &row.message).await
}

/// A row that counted as done does so no more. `count` at the end of the folder is exact.
fn not_done(unit: &Unit<'_>) {
    let counts = &mut lock(&unit.hold.progress).counts;
    counts.skipped = (counts.skipped - 1).max(0);
}

/// What the tries of one repair hand on.
#[derive(Default)]
struct Tries<'h> {
    opened: Option<(SemaphorePermit<'h>, RawMessage)>,
    /// The code of the last `add_attachments` that failed. Some files may have arrived.
    lost: Option<ErrorCode>,
    /// Something was sent.
    added: bool,
}

/// Adds the attachments that the copy lacks, and stores what happened. `Err`: the whole claim ends.
async fn add_missing(
    unit: &Unit<'_>,
    folder: i64,
    route: &Route,
    row: &Row,
    place: &Place,
    files: &Attachments,
) -> R<()> {
    let hold = unit.hold;
    let (mut tries, mut failures) = (Tries::default(), 0);
    while let Err(error) = caught(
        row.message.id,
        try_add(unit, route, row, place, files, &mut tries),
    )
    .await
    {
        if let Err(error) = hold.again(error, &mut failures).await {
            return match error.class {
                ErrorClass::Rejected | ErrorClass::Gone | ErrorClass::Transient { .. } => {
                    fail(unit, &[(row, Some(&place.id))], &error.code).await
                }
                _ => Err(error),
            };
        }
    }
    if !tries.added && row.knows(&place.id) {
        // No progress either: a claim that only looked would else be repeated for ever.
        return Ok(());
    }
    let mut tx = hold.fenced().await?;
    if tries.added {
        let count = sqlx::query_file!("src/sql/add_backfilled.sql", folder);
        hold.db(count.execute(&mut *tx)).await?;
    }
    store_place(unit, &mut tx, folder, &[(row, &place.id)]).await?;
    hold.db(tx.commit()).await?;
    if !row.done {
        lock(&hold.progress).counts.skipped += 1;
    }
    hold.made_progress().await
}

/// The message, opened once for all tries. `None`: the source has it no more, so its copy stays as it is.
async fn opened<'h>(
    unit: &Unit<'h>,
    route: &Route,
    row: &Row,
    tries: &mut Tries<'h>,
) -> R<Option<RawMessage>> {
    if tries.opened.is_none() {
        let memory = unit.hold.memory(row.message.size).await?;
        match unit.from.open(&route.source, &row.message.at).await {
            Err(error) if error.class == ErrorClass::Gone => return Ok(None),
            message => tries.opened = Some((memory, message?.raw)),
        }
    }
    Ok(tries.opened.as_ref().map(|(_, raw)| raw.clone()))
}

/// One try. It looks first: an answer that was lost may have come after the files had arrived.
async fn try_add<'h>(
    unit: &Unit<'h>,
    route: &Route,
    row: &Row,
    place: &Place,
    files: &Attachments,
    tries: &mut Tries<'h>,
) -> R<()> {
    if *files == Attachments::Unknown && opened(unit, route, row, tries).await?.is_none() {
        return Ok(());
    }
    let folder = place.folder.as_ref().unwrap_or(&route.dest);
    let there = unit.to.attachments_of(folder, &place.id).await?;
    if let (Attachments::Unknown, Some(code)) = (&there, &tries.lost) {
        // Nobody can tell what arrived.
        return Err(failure(ErrorClass::Rejected, code.as_str()));
    }
    if let (Attachments::Known(files), Attachments::Known(there)) = (files, &there)
        && (has_all(files, there) || (is_sealed(files, there) && !there.is_empty()))
    {
        return Ok(());
    }
    let Some(raw) = opened(unit, route, row, tries).await? else {
        return Ok(());
    };
    // The listing may read a file name in another way, and it does not know the sizes.
    let missing = match missing_files(&raw, &there) {
        Missing::Nothing => return Ok(()),
        Missing::These(files) => files,
        Missing::Unclear => {
            let code = "engine:attachments-differ";
            return Err(failure(ErrorClass::Rejected, code));
        }
    };
    let parts = mime::parts(&raw, &missing);
    let is_whole = parts.len() == missing.len();
    if !parts.is_empty() {
        tries.added = true;
        let added = unit.to.add_attachments(folder, &place.id, parts).await;
        added.inspect_err(|error| tries.lost = Some(error.code.clone()))?;
    }
    if is_whole {
        Ok(())
    } else {
        let code = "engine:attachment-unreadable";
        Err(failure(ErrorClass::Rejected, code))
    }
}

/// Rows that need a person, and their copies if they are known. All in one transaction.
async fn fail(unit: &Unit<'_>, rows: &[(&Row, Option<&DestId>)], code: &ErrorCode) -> R<()> {
    let hold = unit.hold;
    if rows.is_empty() {
        return Ok(());
    }
    let mut tx = hold.fenced().await?;
    let (run, code) = (hold.run_no(), code.as_str());
    for (row, copy) in rows {
        let (id, copy) = (row.message.id, copy.map(|copy| &*copy.0));
        let fail = sqlx::query_file!("src/sql/fail_repair.sql", id, run, code, copy);
        hold.db(fail.execute(&mut *tx)).await?;
    }
    hold.db(tx.commit()).await?;
    for (row, _) in rows {
        crate::metrics::parked();
        if row.done {
            not_done(unit);
        }
        lock(&hold.progress).counts.failed += 1;
    }
    Ok(())
}

/// A server changes a signed or encrypted message as a whole, and a repair would break it. Only what
/// `mime::is_sealed` does not find.
const SEALED: [&str; 4] = [
    "application/pkcs7-signature",
    "application/x-pkcs7-signature",
    "application/pgp-signature",
    "application/pgp-encrypted",
];

/// A mail server takes these into the message and does not show them as files, so nobody can say that one is missing.
const TAKEN_IN: [&str; 8] = [
    "message/delivery-status",
    "message/global-delivery-status",
    "message/disposition-notification",
    "message/global-disposition-notification",
    "application/ms-tnef",
    "application/applefile",
    "text/calendar",
    "application/ics",
];

const MAIL: [&str; 1] = ["message/rfc822"];

fn is(file: &AttachmentMeta, kinds: &[&str]) -> bool {
    let kind = file.content_type.as_deref().unwrap_or_default().trim();
    kinds.iter().any(|known| known.eq_ignore_ascii_case(kind))
}

/// What the copy lacks.
#[derive(Debug, PartialEq, Eq)]
enum Missing {
    Nothing,
    /// Places in `mime::attachments`.
    These(Vec<usize>),
    /// The two lists differ, and they do not say which file is missing.
    Unclear,
}

/// Pure: what the copy of this message lacks.
fn missing_files(raw: &RawMessage, there: &Attachments) -> Missing {
    let files = mime::attachments(raw);
    if mime::is_report(raw) || files.iter().all(|file| is(file, &TAKEN_IN)) {
        return Missing::Nothing;
    }
    match there {
        Attachments::Known(there) if is_sealed(&files, there) || mime::is_sealed(raw) => {
            if there.is_empty() {
                Missing::Unclear
            } else {
                Missing::Nothing
            }
        }
        Attachments::Known(there) => compare(&files, there, |one, two| {
            let parts = mime::parts(raw, &[one, two]);
            matches!(&parts[..], [one, two] if one.bytes == two.bytes)
        }),
        Attachments::Unknown => Missing::Unclear,
    }
}

fn is_sealed(source: &[AttachmentMeta], there: &[AttachmentMeta]) -> bool {
    source.iter().any(|file| is(file, &SEALED))
        || there.iter().any(|file| is(file, &["multipart/signed"]))
}

/// Pure: the second list has a file for each one of the first.
fn has_all(files: &[AttachmentMeta], there: &[AttachmentMeta]) -> bool {
    compare(files, there, |_, _| false) == Missing::Nothing
}

/// Microsoft 365 counts more than the bytes of the file: an example of its documentation has 4.5 % more, and a
/// small file has names and other properties around it. A larger allowance only makes more cases unclear.
fn has_size(file: &AttachmentMeta, there: &AttachmentMeta) -> bool {
    // That of an attached mail is not the size of its bytes.
    let sizes = file.size.zip(there.size).filter(|_| !is(file, &MAIL));
    sizes.is_some_and(|(bytes, shown)| (bytes..=bytes + bytes / 10 + 4096).contains(&shown))
}

/// What two files have in common when they are the same one.
type Rule<'a> = &'a dyn Fn(&AttachmentMeta) -> Option<String>;

/// Pure: pairs the files one to one by name and type, then by name, then an attached mail with an attached mail,
/// then by type and size. `same`: two files of the source have the same bytes.
fn compare(
    source: &[AttachmentMeta],
    there: &[AttachmentMeta],
    same: impl Fn(usize, usize) -> bool,
) -> Missing {
    let counts = |files: &[AttachmentMeta]| -> Vec<bool> {
        files.iter().map(|file| !is(file, &TAKEN_IN)).collect()
    };
    let (mut open, mut free) = (counts(source), counts(there));
    let text = |text: &Option<String>| lower(text.as_deref().unwrap_or_default().trim());
    let name = |file: &AttachmentMeta| Some(text(&file.name)).filter(|name| !name.is_empty());
    let rules: [Rule<'_>; 3] = [
        &|file| Some(format!("{}\0{}", name(file)?, text(&file.content_type))),
        &name,
        &|file| is(file, &MAIL).then(String::new),
    ];
    for rule in rules {
        let mut groups: BTreeMap<_, (Vec<_>, Vec<_>)> = BTreeMap::new();
        for at in (0..source.len()).filter(|&at| open[at]) {
            if let Some(key) = rule(&source[at]) {
                groups.entry(key).or_default().0.push(at);
            }
        }
        for at in (0..there.len()).filter(|&at| free[at]) {
            if let Some(key) = rule(&there[at]) {
                groups.entry(key).or_default().1.push(at);
            }
        }
        for (files, others) in groups.into_values() {
            let enough = files.len() <= others.len();
            for at in others {
                let fits = |&&file: &&usize| {
                    open[file]
                        && (enough
                            || is(&source[file], &MAIL)
                            || has_size(&source[file], &there[at]))
                };
                let fits: Vec<_> = files.iter().filter(fits).copied().collect();
                if let [first, rest @ ..] = &fits[..]
                    && (enough || rest.iter().all(|&other| same(*first, other)))
                {
                    (open[*first], free[at]) = (false, false);
                }
            }
        }
    }
    // A renamed file.
    let is_like = |file: usize, at: usize| {
        let kind = text(&there[at].content_type);
        !kind.is_empty()
            && kind == text(&source[file].content_type)
            && has_size(&source[file], &there[at])
    };
    let left = |of: &[bool]| -> Vec<_> { (0..of.len()).filter(|&at| of[at]).collect() };
    let (files, others) = (left(&open), left(&free));
    for &file in &files {
        let like: Vec<_> = others.iter().filter(|&&at| is_like(file, at)).collect();
        if let [&at] = like[..]
            && files.iter().filter(|&&file| is_like(file, at)).count() == 1
        {
            (open[file], free[at]) = (false, false);
        }
    }
    match (left(&open), left(&free)) {
        (files, _) if files.is_empty() => Missing::Nothing,
        (files, others) if others.is_empty() => Missing::These(files),
        _ => Missing::Unclear,
    }
}

#[cfg(test)]
mod tests {
    use emaigrator_core::{Attachments, FolderPath, MigrationKey, RawMessage};
    use time::{Duration, OffsetDateTime};

    use super::*;

    const PDF: &str = "application/pdf";
    const PNG: &str = "image/png";
    const TEXT: &str = "text/plain";
    const RFC822: &str = "message/rfc822";
    const KB: u64 = 1000;

    type File<'a> = (&'a str, &'a str, u64);

    fn files(list: &[File<'_>]) -> Vec<AttachmentMeta> {
        let text = |text: &str| (!text.is_empty()).then(|| text.to_owned());
        let file = |&(name, kind, size): &File<'_>| AttachmentMeta {
            name: text(name),
            content_type: text(kind),
            size: (size > 0).then_some(size),
        };
        list.iter().map(file).collect()
    }

    #[test]
    fn graph_new_5_names_changed_by_the_destination_add_nothing() {
        let source = [
            ("photo.png", PNG, 0),
            ("", RFC822, 0),
            ("Q1: plan.pdf", PDF, 9 * KB),
        ];
        let there = [
            ("Photo.png", "image/x-png", 0),
            ("Offer", RFC822, 0),
            ("Q1_ plan.pdf", PDF, 9 * KB),
        ];
        assert!(has_all(&files(&source), &files(&there)));
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one table of cases")]
    fn only_what_is_certainly_missing_is_added() {
        use Missing::{Nothing, These, Unclear};
        let cases: &[(&[File<'_>], &[File<'_>], Missing)] = &[
            // By name and type, in any letter case.
            (
                &[("a.pdf", PDF, 0), ("b.pdf", PDF, 0)],
                &[(" A.PDF ", "Application/PDF", 0)],
                These(vec![1]),
            ),
            // One more at the destination does no harm.
            (
                &[("a.pdf", PDF, 0)],
                &[("x.txt", TEXT, 0), ("a.pdf", PDF, 0)],
                Nothing,
            ),
            (&[("a.pdf", PDF, 0)], &[], These(vec![0])),
            // By name, and each file answers for one only.
            (
                &[("p.png", PNG, 0)],
                &[("p.png", "image/x-png", 0)],
                Nothing,
            ),
            (
                &[("b.pdf", PDF, 0), ("p.png", PNG, 0)],
                &[("P.png ", "image/x-png", 0)],
                These(vec![0]),
            ),
            (
                &[("p.png", PNG, 0), ("p.png", "image/gif", 0)],
                &[("p.png", "image/x-png", 0)],
                Unclear,
            ),
            // An attached mail, whatever its name is. The size says nothing.
            (&[("", RFC822, 0)], &[("Re: plan", RFC822, 0)], Nothing),
            (
                &[("b.pdf", PDF, 0), ("x", RFC822, 9)],
                &[("Re: plan", RFC822, 90)],
                These(vec![0]),
            ),
            (
                &[("x", RFC822, 90 * KB), ("y", RFC822, 9 * KB)],
                &[("z", RFC822, 9 * KB)],
                Unclear,
            ),
            // By type and size.
            (
                &[("a.pdf", PDF, 90 * KB), ("b.pdf", PDF, 9 * KB)],
                &[("c.pdf", PDF, 91 * KB)],
                These(vec![1]),
            ),
            (
                &[("a.pdf", PDF, 90 * KB), ("b.pdf", PDF, 91 * KB)],
                &[("c.pdf", PDF, 92 * KB)],
                Unclear,
            ),
            (
                &[("a.pdf", PDF, 9 * KB)],
                &[("c.pdf", PDF, 9 * KB), ("d.pdf", PDF, 9 * KB)],
                Unclear,
            ),
            (
                &[("a.pdf", PDF, 9 * KB)],
                &[("c.png", PNG, 9 * KB)],
                Unclear,
            ),
            (&[("a", "", 9 * KB)], &[("c", "", 9 * KB)], Unclear),
            (
                &[("a.txt", TEXT, 0), ("b.txt", TEXT, 0)],
                &[("c.txt", TEXT, 0), ("d.txt", TEXT, 0)],
                Unclear,
            ),
            // One name: the size says which. It is never smaller than the bytes.
            (
                &[("x.png", PNG, 9 * KB), ("x.png", PNG, 90 * KB)],
                &[("x.png", PNG, 95 * KB)],
                These(vec![0]),
            ),
            (
                &[("x.png", PNG, 9 * KB), ("x.png", PNG, 90 * KB)],
                &[("x.png", PNG, 89 * KB)],
                Unclear,
            ),
            (
                &[("x.png", PNG, 9 * KB), ("x.png", PNG, 90 * KB)],
                &[("x.png", PNG, 104 * KB)],
                Unclear,
            ),
            (
                &[("x.png", PNG, 9 * KB), ("x.png", PNG, 10 * KB)],
                &[("x.png", PNG, 10 * KB)],
                Unclear,
            ),
            (
                &[("x.png", PNG, 0), ("x.png", PNG, 0)],
                &[("x.png", PNG, 0)],
                Unclear,
            ),
            // The two of 50 kB have the same bytes, see below.
            (
                &[("x.png", PNG, 50 * KB), ("x.png", PNG, 50 * KB)],
                &[("x.png", PNG, 50 * KB)],
                These(vec![1]),
            ),
            // What a server takes in is on neither side.
            (
                &[
                    ("winmail.dat", "Application/MS-TNEF ", 0),
                    ("a.pdf", PDF, 0),
                ],
                &[],
                These(vec![1]),
            ),
            (&[("i.ics", "application/ics", 0)], &[], Nothing),
            (
                &[("a.pdf", PDF, 0)],
                &[("i.ics", "text/calendar", 0)],
                These(vec![0]),
            ),
        ];
        for (source, there, expected) in cases {
            let (source, there) = (files(source), files(there));
            let same = |one: usize, two: usize| {
                [one, two]
                    .iter()
                    .all(|&at| source[at].size == Some(50 * KB))
            };
            assert_eq!(
                compare(&source, &there, same),
                *expected,
                "{source:?} {there:?}"
            );
        }
    }

    #[test]
    fn a_sealed_message_or_a_bounce_lacks_nothing() {
        let part = |kind: &str| format!("--b\r\nContent-Type: {kind}\r\n\r\nabc\r\n");
        let mail = |kind: &str, parts: &str| {
            let head = format!("Content-Type: {kind}; boundary=b\r\n\r\n");
            RawMessage(format!("{head}{parts}--b--\r\n").into())
        };
        let pdf = part("application/pdf; name=a.pdf");
        let known = |list: &[File<'_>]| Attachments::Known(files(list));
        let (none, one) = (known(&[]), known(&[("x", "application/x", 0)]));
        for kind in SEALED
            .into_iter()
            .chain(["application/pkcs7-mime", "application/x-pkcs7-mime"])
        {
            let sealed = mail(
                "multipart/mixed",
                &(pdf.clone() + &part(&kind.to_uppercase())),
            );
            assert_eq!(missing_files(&sealed, &one), Missing::Nothing, "{kind}");
            assert_eq!(missing_files(&sealed, &none), Missing::Unclear, "{kind}");
        }
        let signed = pdf.clone() + &part("application/octet-stream; name=smime.p7s");
        let signed = mail("multipart/signed", &signed);
        assert_eq!(missing_files(&signed, &one), Missing::Nothing);
        assert_eq!(missing_files(&signed, &none), Missing::Unclear);

        // Microsoft 365 shows a signed message so.
        let plain = mail("multipart/mixed", &pdf);
        let whole = known(&[("smime.p7m", "Multipart/Signed", 0)]);
        assert_eq!(missing_files(&plain, &whole), Missing::Nothing);
        assert_eq!(missing_files(&plain, &one), Missing::Unclear);
        assert_eq!(missing_files(&plain, &none), Missing::These(vec![0]));
        assert_eq!(
            missing_files(&plain, &Attachments::Unknown),
            Missing::Unclear
        );

        let bounce = mail("multipart/report", &pdf);
        assert_eq!(missing_files(&bounce, &none), Missing::Nothing);
        for kind in TAKEN_IN {
            let taken = mail("multipart/mixed", &part(kind));
            assert_eq!(missing_files(&taken, &none), Missing::Nothing, "{kind}");
            assert_eq!(
                missing_files(&taken, &Attachments::Unknown),
                Missing::Nothing,
                "{kind}"
            );
        }
    }

    const SAME: &str = "same@example.com";

    fn at(second: i64) -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH + Duration::seconds(second)
    }

    fn row(n: u32, second: i64) -> Row {
        let identity = IdentityKey::from_message_id(SAME).unwrap();
        let folder = FolderPath(vec!["Inbox".into()]);
        Row {
            key: MigrationKey::new(&identity, &folder, n),
            message: OpenRow {
                id: n.into(),
                identity,
                occurrence: n,
                at: SourceRef(n.to_string()),
                message_id: Some(SAME.into()),
                size: Some(1),
                date: Some(at(second)),
                subject: None,
            },
            done: false,
            copy: None,
        }
    }

    /// Two equal messages need no more than their number. The program must know that they are equal.
    #[test]
    fn messages_that_differ_in_anything_known_are_not_equal() {
        let (one, two) = (row(1, 1), row(2, 1));
        let (mut size, mut subject) = (row(2, 1), row(2, 1));
        size.message.size = Some(2);
        subject.message.subject = Some("Re: plan".into());
        let is_like =
            |row: &Row, files| Wanted { row, files }.is_like(&Wanted { row: &one, files });
        assert!(is_like(&two, Some(&[])));
        assert!(!is_like(&two, None), "nobody knows their files");
        assert!(!is_like(&size, Some(&[])));
        assert!(!is_like(&subject, Some(&[])));
        // One and one are a match all the same.
        let entry = DestEntry {
            id: DestId("1".into()),
            message_id: Some(SAME.into()),
            key: None,
            received_at: None,
            attachments: Attachments::Unknown,
        };
        let row = Wanted {
            row: &one,
            files: None,
        };
        assert_eq!(match_rows(&[row], &[&entry]).rows, [Match::Entry(0)]);
    }

    /// Received in this second, with these files.
    type One<'a> = (i64, &'a [File<'a>]);

    /// All have one Message-ID. An entry without files is `Unknown` where `asked` is false.
    fn matched(rows: &[One<'_>], entries: &[One<'_>], asked: bool) -> (Vec<Match>, Vec<usize>) {
        let known: Vec<_> = rows.iter().map(|(_, list)| files(list)).collect();
        let rows = (1..).zip(rows).map(|(n, (date, _))| row(n, *date));
        let rows: Vec<_> = rows.collect();
        let wanted = rows.iter().zip(&known);
        let wanted = wanted.map(|(row, files)| Wanted {
            row,
            files: Some(files),
        });
        let wanted: Vec<_> = wanted.collect();
        let entries = entries
            .iter()
            .enumerate()
            .map(|(n, (date, list))| DestEntry {
                id: DestId(n.to_string()),
                message_id: Some(SAME.into()),
                key: None,
                received_at: Some(at(*date) + Duration::milliseconds(300)),
                attachments: if asked {
                    Attachments::Known(files(list))
                } else {
                    Attachments::Unknown
                },
            });
        let entries: Vec<_> = entries.collect();
        let found = match_rows(&wanted, &entries.iter().collect::<Vec<_>>());
        (found.rows, found.ask)
    }

    #[test]
    fn several_messages_with_one_message_id_are_paired_only_when_it_is_certain() {
        use Match::{Entry, Missing, Unclear};
        const NONE: &[File<'_>] = &[];
        const A: &[File<'_>] = &[("a.pdf", PDF, 0)];
        const B: &[File<'_>] = &[("b.pdf", PDF, 0)];
        const AB: &[File<'_>] = &[("a.pdf", PDF, 0), ("b.pdf", PDF, 0)];
        let cases: &[(&[One<'_>], &[One<'_>], &[Match])] = &[
            // One and one are a match, whatever they hold.
            (&[(1, A)], &[(9, B)], &[Entry(0)]),
            (&[(1, A)], &[], &[Missing]),
            // The date.
            (
                &[(1, A), (2, NONE)],
                &[(2, NONE), (1, NONE)],
                &[Entry(1), Entry(0)],
            ),
            (&[(1, NONE), (2, NONE)], &[(2, NONE)], &[Missing, Entry(0)]),
            // What is left of it is one and one.
            (
                &[(1, A), (2, NONE)],
                &[(8, NONE), (2, NONE)],
                &[Entry(0), Entry(1)],
            ),
            // No file is missing, whichever is whose.
            (
                &[(1, NONE), (1, NONE)],
                &[(8, NONE), (9, NONE), (9, A)],
                &[Entry(0), Entry(1)],
            ),
            (
                &[(1, NONE), (1, A)],
                &[(9, AB), (9, NONE)],
                &[Entry(1), Entry(0)],
            ),
            // The files.
            (
                &[(1, NONE), (1, A)],
                &[(9, A), (9, NONE)],
                &[Entry(1), Entry(0)],
            ),
            (&[(1, A), (1, NONE)], &[(9, A)], &[Entry(0), Missing]),
            (&[(1, AB), (1, NONE)], &[(9, B)], &[Entry(0), Missing]),
            (&[(1, A)], &[(9, NONE), (9, A)], &[Entry(1)]),
            // An entry without files can be the copy of any of them.
            (
                &[(1, A), (1, NONE)],
                &[(9, NONE), (9, NONE)],
                &[Unclear, Unclear],
            ),
            (&[(1, A), (1, NONE)], &[(9, NONE)], &[Unclear, Unclear]),
            (
                &[(1, A), (1, B), (1, NONE)],
                &[(9, NONE), (9, B)],
                &[Unclear, Entry(1), Unclear],
            ),
            (&[(1, A)], &[(9, NONE), (9, NONE)], &[Unclear]),
            (&[(1, A), (1, AB)], &[(9, A)], &[Unclear, Unclear]),
            // Equal messages.
            (
                &[(1, A), (1, A), (1, A)],
                &[(9, NONE), (9, A)],
                &[Entry(0), Entry(1), Missing],
            ),
            (&[(1, NONE), (2, NONE)], &[(9, NONE)], &[Unclear, Unclear]),
        ];
        for (rows, entries, expected) in cases {
            let (found, ask) = matched(rows, entries, true);
            assert_eq!(
                (&found[..], &ask[..]),
                (*expected, &[][..]),
                "{rows:?} {entries:?}"
            );
        }
        // Only where the files would tell more.
        let entries: &[One<'_>] = &[(9, A), (9, NONE)];
        assert_eq!(matched(&[(1, A), (1, NONE)], entries, false).1, [0, 1]);
        assert_eq!(
            matched(&[(1, NONE), (2, NONE), (2, NONE)], entries, false).1,
            [0; 0]
        );
        assert_eq!(
            matched(&[(1, A), (9, NONE)], &[(9, A), (1, NONE)], false).1,
            [0; 0]
        );
        let many = vec![(1, A); 101];
        assert_eq!(matched(&many, &[(9, NONE); 102], false).1, [0; 0]);
    }
}
