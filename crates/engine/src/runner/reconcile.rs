//! Steps 3 and 4 in mode `Reconcile`: compares the two live mailboxes, copies what is missing and adds
//! missing attachments. The two listings decide. The ledger is where the result goes, and it remembers
//! which copy belongs to which message. Nothing here deletes or replaces mail; only `write` removes the half
//! copy that a stop left behind.
//!
//! The destination belongs to a person who works in it. When it is not certain which message or which file is
//! missing, nothing is changed and the row fails with a code. A copy with our key was complete, because the key
//! comes last, so it is never repaired: what the user took out of it stays out.
//!
//! A file is added only when the program knows one message for this destination folder and one entry in it with the
//! Message-ID. When their seconds differ, the source must also have listed every folder and shown every message for
//! this destination folder, and no message for another folder that the program knows may have the Message-ID. Several
//! messages with one Message-ID are paired by the same second and the same files. An entry with the second of a
//! message for another folder, for which the ledger knows no copy of a tool, is the copy of that message.
//!
//! A message that moved at a source that keeps its id is one of the folder where it is now, with the key of its first
//! folder (`ledger::moved_here`). Its copy is looked for in every folder, and stays where it is.
//!
//! A destination that stores no key (`MailDestination::stores_key`) shows only the Message-ID of a copy, so there the rules above are for all
//! copies, our own too, and mode `Migrate` uses them as well, without the files. The rows look in turns (`TURNS`), and no row takes an
//! entry that another one holds, may hold or waits for. A message whose write was cut off takes only an entry with its second, and in mode
//! `Migrate` so does one that was never written. So what is said below about lost dates is for the other ones of mode `Reconcile` there.
//! Gmail shows no second at all: there the Message-ID alone decides in both modes, also between messages that came days apart. No
//! id survives a move at an IMAP server, so a copy that the person moved is lost there. At Gmail each one does.
//!
//! Known limits, by what the person sees in the end. "The other message" has the same Message-ID.
//!
//! A message is missing, and counts as copied:
//! - It took the only copy of the other message, and can add its own file to it. The other message goes to another
//!   folder and came in the same second. It goes to another folder and could not be read. It goes to this folder,
//!   could not be read and came in the same second. It lies outside the folders or dates of this migration, or left
//!   the source before the program saw it. It is in the second of two old mailboxes that go into one new one.
//! - The same without adding a file, when the other message goes to this folder and could not be read, or its folder
//!   was refused: this message has no file, or the copy has all its files. A file with the same name counts, whatever
//!   is in it, and so does one of the same type and nearly the same size.
//! - A tool copied the other message twice and this one not at all. It lost the dates, or both came in one second, or
//!   the second copy lies here and the other message goes to another folder.
//! - A tool lost the dates, and the only copy of the other message, which goes to another folder, lies here. This
//!   message has no file, or that copy has all its files.
//! - A tool lost the dates, and the person deleted the other message at the source between two runs: its copy counts.
//! - A tool stored the time of the Date field, and the other message came in just that second.
//! - It has the size of the other message, which left this folder at the source: the ledger takes it for that one come back.
//! - Which of two copies that look alike belongs to which message is stored, also when nobody can know it. When the
//!   person deletes one of them, or it loses a file, the answer can be that of the wrong message.
//!
//! A file is missing, and nobody is told: when a tool cut it off, because only its name is compared. When the source
//! marks a text part as inline, because that is no attachment (`mime::attachments`).
//!
//! A message is there twice:
//! - It has neither a Message-ID nor a key of ours. Or its copy lay in another folder than ours before the first
//!   reconcile, or was moved there while `note_copies` ran, or before the turn of its folder, when the other message
//!   is possible: the same Message-ID in another folder can be another message of the source. The copy of another tool
//!   is also lost when its repair failed after we wrote the row once, and the user moved it.
//! - It moved at a source that gives it a new id then (IMAP), or its folder was renamed there. A retention rule moved
//!   its copy to the online archive. The user moved it to Drafts.
//! - At a source that keeps its id (Microsoft 365, Gmail): it is a draft that was moved, thrown away or sent after its
//!   listing. Or its lost copy was written again while it lay in Drafts, and then it moved on. Or it moved, and later the
//!   whole mailbox got new ids, as after a restore.
//! - A tool stored the time of the Date field, and the other message came in just that second. When that one goes to
//!   another folder, only if the ledger does not hold a copy there that a tool made: it has another name, there are
//!   several, or we wrote or tried to write it.
//! - The half copy that a stop left behind stays when the row takes the copy of another tool afterwards. Only `write`
//!   removes one.
//!
//! Nothing is missing, or the person did it by hand, and the row stays open:
//! - `SAME_MESSAGE_ID` after a copy by hand, when the messages have different files or came in one second.
//! - The server shows a file under another name, and several messages have the Message-ID.
//! - Several files of the message have one name and nearly one size, and the server shows one of them under another name.
//! - The tool lost the dates, and the person sorted one of the copies.
//! - A group is larger than `MOST_PAIRS`: those without a copy fail.
//! - An answer was lost for a message that an earlier claim had tried already, at a destination that stores no key, and the other message
//!   was sent and is not done, or left the old mailbox after that.
//! - Of two folders that become one only the files of the messages in the folder at work are known. So the warning can
//!   be at the wrong message of them.
//!
//! A moved copy without its file, when the other message is possible: the row stays open until the person adds it.
//!
//! At a destination that stores no key, besides these:
//! - Missing, and counts as copied, whatever the seconds are: the person deleted its copy, the server numbered the folder anew, and one
//!   other entry there has the Message-ID.
//! - Missing, and counts as copied, when the other message came in the same second, and at Gmail whenever it came:
//!   - The person moved the copy of the other message to the folder where this one goes, and this one was not copied yet.
//!   - The person deleted its copy, and the server numbered the folder anew. Mostly both rows fail then. Not when the other message left
//!     the source, when a check and repair stopped between two folders that become one, or when the two copies had changed places
//!     before: two that look alike can do that each time the server numbers the folder anew.
//!   - All answers were lost for the other message, and then one for this one, at a server that does not tell `UIDNEXT`, or at Gmail when
//!     Google does not know its history any more.
//!   - An answer was lost for the other message, and then that one moved at the source.
//! - There twice: it has no Message-ID, and an answer was lost or the server numbered the folder anew. An answer was lost, the server had
//!   numbered the folder anew at any time since our last write into it, and its search finds no Message-ID. The person moved its copy (at
//!   Gmail: before a row had its id). It moved at the source after a lost answer, or between two folders that become one there, or the
//!   server numbered the folder of its copy anew after the move. An answer that came too late was applied after the search. The number of the
//!   copy of the other message stayed unknown, because the connection broke or the person moved it at once, and then an answer was lost for
//!   this one. Mode
//!   `Migrate`: the copy of the person or of a tool has another second. The server stores another second than ours: after a lost answer, and
//!   in each new migration, which then writes the whole mailbox again.
//! - The row stays open: an answer was lost for the other message, the server then refused that one for good and numbered the folder anew.
//! - Mode `Migrate` compares no files, so the copy of another tool counts also when it lacks one.
//!
//! Messages with one Message-ID that are equal in time, size, files and (where it is stored) subject count as one
//! text, so each of their copies is right for each of them.
//!
//! Time: after each stop `note_copies` starts again, and a folder that misses a message is listed again. A destination
//! folder that refuses its listing ends the mailbox at the first folder that misses a message, because that message is
//! looked for in every folder.

use std::{
    cell::LazyCell,
    collections::{BTreeMap, HashMap, HashSet},
};

use emaigrator_core::{
    AttachmentMeta, Attachments, DestEntry, DestId, ErrorClass, ErrorCode, Folder, IdentityKey,
    ListItem, ListQuery, MailDestination, MailError, MigrationKey, RawMessage, SourceRef, lower,
    mime, standard_folder,
};
use futures_util::{StreamExt, TryStreamExt};
use sqlx::PgTransaction;
use time::OffsetDateTime;
use tokio::sync::SemaphorePermit;

use super::{
    Failures,
    mailbox::{
        CHUNK, Names, Route, Seen, Unit, caught, copy_row, failure, find_moved, lock, or_gone,
        wanted,
    },
};
use crate::ledger::{self, FolderRow, OpenRow, Outcome, open_row};

type R<T> = Result<T, MailError>;

/// A message whose copy the destination should have, or gets now.
struct Row {
    message: OpenRow,
    /// Migrated by this run or an earlier one.
    done: bool,
    /// We tried to write it, and nobody knows what became of that.
    begun: bool,
    /// We wrote it, or tried to.
    written: bool,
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
        self.copy.is_some() && !keys.contains(&self.message.key)
    }

    /// `now`: an entry of the folder. The id of the copy is from before the server numbered this folder anew.
    fn is_renumbered(&self, to: &dyn MailDestination, now: Option<&DestEntry>) -> bool {
        let ids = self.copy.as_ref().zip(now);
        ids.is_some_and(|(copy, now)| to.is_renumbered(copy, Some(&now.id)))
    }

    /// `None`: its copy was here or in another folder, and nothing that is here now can be it.
    fn turn(&self, to: &dyn MailDestination, now: Option<&DestEntry>) -> Option<Turn> {
        match (self.done, self.begun) {
            (true, _) => self.is_renumbered(to, now).then_some(Turn::Renumbered),
            (false, true) => Some(Turn::Begun),
            (false, false) => Some(Turn::New),
        }
    }
}

/// The order in which the rows look for their copies at a destination that stores no key. An entry says there only which Message-ID it
/// has. So the message that has a copy for certain goes first, and the one that may have none goes last: it is written then.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Turn {
    /// It has a copy, and the server has numbered the folder anew.
    Renumbered,
    Begun,
    New,
}

/// And back: when all copies are there, that is certain only after the later ones have theirs.
const TURNS: [Option<Turn>; 5] = [
    Some(Turn::Renumbered),
    Some(Turn::Begun),
    Some(Turn::New),
    Some(Turn::Begun),
    Some(Turn::Renumbered),
];

/// What the ledger says before the look at a destination folder.
struct Rows {
    here: Vec<Row>,
    /// Messages with a Message-ID of these rows that go to the same destination folder and need no answer here,
    /// with their copies. They come from other folders, failed in this run, or left the source. At a destination that stores no key also
    /// those whose copy was written with one of these folders before the message moved.
    others: Vec<Row>,
    /// Ids that are no copy of the rows here: other rows hold them, or they are drafts.
    foreign: HashSet<DestId>,
    /// Message-IDs of these rows that a message for another destination folder has too.
    elsewhere: HashSet<IdentityKey>,
    /// Of these the ones for which no tool made a copy, with their second. No message of this folder has both.
    strangers: HashSet<(IdentityKey, i64)>,
    /// The source refused a folder, or did not show every message that goes to this destination folder.
    is_partial: bool,
}

impl Rows {
    /// Its copy can be that of another message, when it has not the second of this one.
    fn has_twin(&self, row: &Row) -> bool {
        self.is_partial || self.elsewhere.contains(&row.message.identity)
    }
}

#[derive(Clone)]
struct Place {
    /// `None`: in the own destination folder of its row.
    folder: Option<Folder>,
    id: DestId,
    /// It has the second of its message. `false` too when nobody knows.
    has_date: bool,
    /// It has our key.
    ours: bool,
    /// Nothing else can be its copy.
    is_sure: bool,
}

/// The folders that go to one destination folder.
#[derive(Clone, Default)]
pub(super) struct Merged {
    folders: Vec<i64>,
    /// The source refuses to list a folder of the mailbox. The copy of a message in it can lie anywhere.
    is_refused: bool,
}

/// By folder all those that go to its destination folder. The names are compared as in `resolve_destinations`,
/// because the ledger can have several spellings of one folder. A destination that stores no key can keep `Foo` and `foo` apart, or
/// have one folder for two paths, so there its own id counts.
pub(super) fn merged(folders: &[FolderRow], stores_key: bool) -> HashMap<i64, Merged> {
    let is_refused = folders.iter().any(|folder| folder.error.is_some());
    let mut merged: HashMap<_, Merged> = HashMap::new();
    for folder in folders {
        let there = folder.dest_ref.as_ref().filter(|_| !stores_key);
        let place = there.ok_or_else(|| {
            let (role, named) = standard_folder(&folder.dest);
            let rest = folder.dest.segments()[named..].iter();
            (role, rest.map(|name| lower(name)).collect::<Vec<_>>())
        });
        let merged = merged.entry(place).or_default();
        merged.folders.push(folder.id);
        merged.is_refused = is_refused;
    }
    let by_folder =
        |all: Merged| (all.folders.clone().into_iter()).map(move |id| (id, all.clone()));
    merged.into_values().flat_map(by_folder).collect()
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
    merged: &HashMap<i64, Merged>,
    dests: &mut HashMap<i64, Folder>,
) -> R<()> {
    let hold = unit.hold;
    for folder in folders.iter().filter(|folder| !is_over(unit, folder)) {
        let rows = rows_of(unit, folder, &merged[&folder.id]).await?;
        let is_new = |row: &Row| !row.done && row.copy.is_none();
        if !rows.here.iter().any(is_new) {
            continue;
        }
        let route = unit.route(folder, dests).await?;
        let mut entries = match entries_of(unit, &route.dest).await {
            // Its own turn says so, after the folders before it.
            Err(error) if matches!(error.class, ErrorClass::Rejected | ErrorClass::Fatal) => {
                continue;
            }
            entries => entries?,
        };
        // Not there after a restart. Then fewer copies are certain here, and the folder itself lists again.
        let names = lock(&unit.names).remove(&folder.id);
        let none = Names::new();
        let mut found = Found::new(&rows, Some(names.as_ref().unwrap_or(&none)));
        found.by_ledger(&*unit.to, &entries);
        found.by_match(unit, &route.dest, &mut entries).await?;
        let copies = rows.here.iter().zip(&found.places);
        let copies = copies.filter(|(row, _)| is_new(row));
        let copies = copies.filter_map(|(row, place)| {
            let place = place.as_ref().filter(|place| place.is_sure)?;
            // After a stop nobody would ask again whose copy it is.
            if !place.has_date && rows.has_twin(row) {
                return None;
            }
            Some((row.message.id, place.id.0.clone()))
        });
        let (ids, copies): (Vec<_>, Vec<_>) = copies.unzip();
        lock(&unit.names).extend(names.map(|names| (folder.id, names)));
        for (ids, copies) in ids.chunks(CHUNK).zip(copies.chunks(CHUNK)) {
            let mut tx = hold.fenced().await?;
            let store = sqlx::query_file!("src/sql/note_copies.sql", folder.id, ids, copies);
            let noted = hold.db(store.execute(&mut *tx)).await?.rows_affected();
            hold.db(tx.commit()).await?;
            // A look that finds nothing new is no progress.
            if noted > 0 {
                hold.made_progress().await?;
            }
        }
    }
    Ok(())
}

pub(super) async fn reconcile_folder(
    unit: &Unit<'_>,
    folder: &FolderRow,
    merged: &Merged,
    dests: &mut HashMap<i64, Folder>,
) -> R<()> {
    let (hold, id) = (unit.hold, folder.id);
    if is_over(unit, folder) {
        return Ok(());
    }
    let mut rows = rows_of(unit, folder, merged).await?;
    if !rows.here.is_empty() {
        let names = match names_of(unit, folder).await {
            Err(error) if error.class == ErrorClass::Rejected => {
                return unit.leave_out(id, &error.code).await;
            }
            names => names?,
        };
        if names.is_none() {
            // The source has the folder no more, so nothing of it can be repaired.
            for row in rows.here.extract_if(.., |row| row.done) {
                rows.foreign.extend(row.copy.clone());
                rows.others.push(row);
            }
        }
        if !rows.here.is_empty() {
            let mut route = unit.route(folder, dests).await?;
            let names = names.unwrap_or_default();
            repair(unit, id, &mut route, &rows, Some(&names)).await?;
        }
    }
    let mut tx = hold.fenced().await?;
    let save = sqlx::query_file!("src/sql/save_reconciled.sql", id, hold.run_no());
    hold.db(save.execute(&mut *tx)).await?;
    hold.count(&mut tx).await?;
    hold.db(tx.commit()).await?;
    hold.made_progress().await
}

/// Steps 3 and 4 in mode `Migrate`, at a destination that stores no key: what is there counts by its Message-ID, with the rules of the
/// module comment, but nobody compares files. What cannot be told apart fails, and the rest is copied.
pub(super) async fn copy_by_message_id(
    unit: &Unit<'_>,
    folder: &FolderRow,
    merged: &Merged,
    dests: &mut HashMap<i64, Folder>,
) -> R<()> {
    let hold = unit.hold;
    let rows = rows_of(unit, folder, merged).await?;
    let mut route = unit.route(folder, dests).await?;
    repair(unit, folder.id, &mut route, &rows, None).await?;
    let mut tx = hold.fenced().await?;
    hold.count(&mut tx).await?;
    hold.db(tx.commit()).await
}

/// For the check, at a destination that stores no key: stores the new number of each copy in a folder that the server has numbered anew.
/// Returns the rows that have one.
pub(super) async fn numbered_anew(
    unit: &Unit<'_>,
    folder: &FolderRow,
    merged: &Merged,
    dest: &Folder,
) -> R<HashSet<i64>> {
    let rows = rows_of(unit, folder, merged).await?;
    let entries = entries_of(unit, dest).await?;
    let mut found = Found::new(&rows, None);
    found.by_ledger(&*unit.to, &entries);
    let turn = Some(Turn::Renumbered);
    let matched = found.matched(&entries, turn);
    found.take(matched, &entries, turn);
    let anew: Vec<_> = rows
        .here
        .iter()
        .zip(&found.places)
        .filter_map(|(row, place)| Some((row, &place.as_ref()?.id)))
        .filter(|(row, id)| row.done && !row.knows(id))
        .collect();
    for chunk in anew.chunks(CHUNK) {
        settle(unit, folder.id, chunk).await?;
    }
    Ok(anew.into_iter().map(|(row, _)| row.message.id).collect())
}

async fn rows_of(unit: &Unit<'_>, folder: &FolderRow, merged: &Merged) -> R<Rows> {
    let (hold, stores_key) = (unit.hold, unit.to.stores_key());
    let read = async {
        let mut conn = hold.pool().acquire().await?;
        let (mut here, mut others) = (Vec::new(), Vec::new());
        let (mut foreign, mut elsewhere) = (HashSet::new(), HashSet::new());
        let mut strangers = HashSet::new();
        let query = sqlx::query_file!("src/sql/rows_elsewhere.sql", folder.id, &merged.folders);
        let mut stored = query.fetch(&mut *conn);
        while let Some(row) = stored.try_next().await? {
            let done = row.status == "Migrated";
            let (begun, written) = (row.status == "Writing", row.attempts > 0);
            let is_draft = written && !done;
            // One of our own says nothing: that of the tool can lie here all the same. And where no copy has our key, the one that the
            // ledger knows can lie here with a new id.
            let has_copy = stores_key && row.dest_id.is_some() && row.attempts == 0;
            let copy = row.dest_id.filter(|_| row.status != "Skipped");
            let copy = copy.map(DestId);
            foreign.extend(copy.clone());
            if row.is_merged || !stores_key && row.lies_here {
                others.push(Row {
                    message: open_row!(row),
                    done,
                    begun,
                    written,
                    copy: copy.filter(|_| !is_draft),
                });
            } else {
                let identity = IdentityKey::stored(row.identity_key);
                let date = second(row.message_date).filter(|_| !has_copy);
                strangers.extend(date.map(|date| (identity.clone(), date)));
                elsewhere.insert(identity);
            }
        }
        drop(stored);
        let mut stored = sqlx::query_file!("src/sql/folder_rows.sql", folder.id).fetch(&mut *conn);
        while let Some(row) = stored.try_next().await? {
            let done = row.status == "Migrated";
            let is_open = matches!(row.status.as_str(), "Pending" | "Writing");
            let (begun, written) = (row.status == "Writing", row.attempts > 0);
            let is_draft = written && !done;
            let mut copy = row.dest_id.map(DestId);
            if !done && !is_open {
                // It failed in this run, or the source has it no more. Then another row can get its copy.
                let copy = copy.filter(|_| row.status == "Failed");
                foreign.extend(copy.clone());
                others.push(Row {
                    message: open_row!(row),
                    done,
                    begun,
                    written,
                    copy: copy.filter(|_| !is_draft),
                });
                continue;
            }
            if is_draft {
                foreign.extend(copy.take());
            }
            here.push(Row {
                message: open_row!(row),
                done,
                begun,
                written,
                copy,
            });
        }
        for row in &here {
            if let Some(date) = second(row.message.date) {
                strangers.remove(&(row.message.identity.clone(), date));
            }
        }
        // One that left the source counts: its copy stays.
        let is_unreadable = |row: &Row| row.message.identity.as_str().starts_with("ref:");
        let is_partial = merged.is_refused || others.iter().any(is_unreadable);
        Ok::<_, sqlx::Error>(Rows {
            here,
            others,
            foreign,
            elsewhere,
            strangers,
            is_partial,
        })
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
    let all = unit.source_folders.get_or_try_init(|| unit.shown_folders());
    let all = all.await?;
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

/// Finds the copy of each row, then does what is left to do for it. `names`: `None` in mode `Migrate`. Then nobody compares files, and
/// a message that counts as done stays as it is, also when its copy is gone: the check says so.
async fn repair(
    unit: &Unit<'_>,
    folder: i64,
    route: &mut Route,
    rows: &Rows,
    names: Option<&Names>,
) -> R<()> {
    let hold = unit.hold;
    let found = find(unit, route, rows, names).await?;
    let route = &*route;
    let (mut complete, mut work, mut unclear) = (Vec::new(), Vec::new(), Vec::new());
    for (at, (row, place)) in rows.here.iter().zip(&found.places).enumerate() {
        let files = files_of(names, row);
        // A moved copy is not among the entries here.
        let is_moved = place.as_ref().is_some_and(|place| place.folder.is_some());
        let whose = if rows.has_twin(row) && place.as_ref().is_some_and(|place| !place.has_date) {
            Whose::Unknown
        } else if found.crowd[at] + usize::from(is_moved) > 1 {
            Whose::OneOfSeveral
        } else {
            Whose::Own
        };
        match place {
            None if names.is_none() && row.done => {}
            Some(place) if names.is_none() || place.ours || has_none(files) => {
                complete.push((row, &place.id));
            }
            None if found.unclear.contains(&at) => unclear.push((row, None)),
            place => work.push((row.message.identity.clone(), (row, place, files, whose))),
        }
    }
    for chunk in complete.chunks(CHUNK) {
        hold.check().await?;
        settle(unit, folder, chunk).await?;
    }
    // `open` finds a message by its id in every folder, also in one that the job leaves out, and a draft that was sent.
    let is_lost = |row: &Row, place: &Option<Place>| row.done && place.is_none();
    let caps = unit.from.caps();
    if caps.ids_survive_moves && work.iter().any(|(_, (row, place, ..))| is_lost(row, place)) {
        if !caps.cheap_listing {
            // `list_refs` answers from the last list of folders.
            unit.shown_folders().await?;
        }
        let shown = match hold.call(|| shown(unit, &route.source)).await {
            Err(error) if error.class == ErrorClass::Rejected => {
                return unit.leave_out(folder, &error.code).await;
            }
            shown => shown?,
        };
        let left = work.extract_if(.., |(_, (row, place, ..))| {
            is_lost(row, place) && !shown.contains(&row.message.at)
        });
        for (_, (row, ..)) in left {
            forget(unit, row.message.id).await?;
        }
    }
    unit.in_groups(work, |(row, place, files, whose)| async move {
        match place {
            Some(place) => add_missing(unit, folder, route, row, place, files, whose).await,
            None => copy_again(unit, route, row).await,
        }
    })
    .await?;
    // Last and at once: when only some of them had failed, the next claim could take what is left for a match.
    fail(unit, &unclear, &ErrorCode::new("engine:same-message-id")).await
}

fn files_of<'a>(names: Option<&'a Names>, row: &Row) -> &'a Attachments {
    let files = names.and_then(|names| names.get(&row.message.at));
    files.unwrap_or(&Attachments::Unknown)
}

/// The message has nothing that a copy could lack.
fn has_none(files: &Attachments) -> bool {
    matches!(files, Attachments::Known(files) if files.iter().all(|file| is(file, &TAKEN_IN)))
}

async fn entries_of(unit: &Unit<'_>, dest: &Folder) -> R<Vec<DestEntry>> {
    let list = || unit.to.list_entries(dest).try_collect();
    or_gone(unit.hold.call(list).await)
}

/// Where the copy of each row is.
async fn find<'a>(
    unit: &Unit<'_>,
    route: &mut Route,
    rows: &'a Rows,
    names: Option<&'a Names>,
) -> R<Found<'a>> {
    let to = &*unit.to;
    let mut entries = entries_of(unit, &route.dest).await?;
    let known: HashSet<_> = {
        let mut found = Found::new(rows, names);
        let keys = found.by_ledger(&*unit.to, &entries);
        // When the user moved the copy of a row, an equal one here belongs to another row.
        let is_moved = |(row, place): (&Row, &Option<Place>)| place.is_none() && row.lost(&keys);
        if names.is_none() || !rows.here.iter().zip(&found.places).any(is_moved) {
            found.by_match(unit, &route.dest, &mut entries).await?;
            let is_over = names.is_none() || found.places.iter().all(Option::is_some);
            if is_over {
                route.seen = found.seen(to, &entries);
                return Ok(found);
            }
        }
        entries.iter().map(|entry| entry.id.clone()).collect()
    };

    // The pages of a list shift when the user deletes a message meanwhile, and then one is left out.
    let again = entries_of(unit, &route.dest).await?.into_iter();
    entries.extend(again.filter(|entry| !known.contains(&entry.id)));
    let mut found = Found::new(rows, names);
    let keys = found.by_ledger(&*unit.to, &entries);
    let now = entries.first().cloned();
    let is_moved = |row: &Row| row.lost(&keys) && !row.is_renumbered(to, now.as_ref());
    found.moved(unit, is_moved).await?;
    found.by_match(unit, &route.dest, &mut entries).await?;
    found.moved(unit, |_| true).await?;
    route.seen = found.seen(to, &entries);
    Ok(found)
}

/// The copies found so far. No copy answers for two rows.
struct Found<'a> {
    rows: &'a Rows,
    /// `None`: nobody compares files.
    names: Option<&'a Names>,
    places: Vec<Option<Place>>,
    /// Only at a destination that stores no key: the turn of each row, those of `Rows::others` after those of `Rows::here`. `None`: its
    /// copy was here or in another folder, and nothing that is here now can be it.
    turns: Vec<Option<Turn>>,
    /// Those of `Rows::others`, counted in the same way, that have found their copy here.
    held: HashSet<usize>,
    /// Rows without a place that may have a copy all the same.
    unclear: HashSet<usize>,
    /// For each row the entries and the other messages with its Message-ID.
    crowd: Vec<usize>,
    /// Without a key of ours an entry may be the copy of only one row.
    taken: HashSet<DestId>,
}

impl<'a> Found<'a> {
    fn new(rows: &'a Rows, names: Option<&'a Names>) -> Self {
        Self {
            rows,
            names,
            places: vec![None; rows.here.len()],
            turns: Vec::new(),
            held: HashSet::new(),
            unclear: HashSet::new(),
            crowd: Vec::new(),
            taken: rows.foreign.clone(),
        }
    }

    /// The entry with the key of a row is its copy, else the one that it had. One with the key of another row
    /// was never its own. Returns the keys that are here.
    fn by_ledger(
        &mut self,
        to: &dyn MailDestination,
        entries: &[DestEntry],
    ) -> HashSet<MigrationKey> {
        let stores_key = to.stores_key();
        let rows = self.rows.here.iter().chain(&self.rows.others);
        let turn = |row: &Row| row.turn(to, entries.first());
        self.turns = rows.map(turn).collect();
        let mut keys: HashMap<_, Vec<_>> = HashMap::new();
        for entry in entries {
            keys.entry(entry.key).or_default().push(entry);
        }
        let others = keys.remove(&None).into_iter().flatten();
        let others: HashMap<_, _> = others.map(|entry| (&entry.id, entry)).collect();
        for (row, place) in self.rows.here.iter().zip(&mut self.places) {
            let held = row.copy.as_ref();
            let entry = match keys.get(&Some(row.message.key)) {
                // The user can have made a second one.
                Some(ours) => ours
                    .iter()
                    .find(|entry| Some(&entry.id) == held)
                    .or(ours.first()),
                None => held
                    .and_then(|id| others.get(id))
                    .filter(|entry| self.taken.insert(entry.id.clone())),
            };
            *place = entry.map(|entry| Place {
                folder: None,
                id: entry.id.clone(),
                has_date: has_date(row, entry),
                // Such a destination takes a message whole or not at all.
                ours: entry.key.is_some() || !stores_key && row.done && row.written,
                is_sure: true,
            });
        }
        keys.into_keys().flatten().collect()
    }

    /// What is there with the Message-ID of a row without a copy.
    fn seen(&self, to: &dyn MailDestination, entries: &[DestEntry]) -> Seen {
        let mut seen = Seen::default();
        if to.stores_key() {
            return seen;
        }
        for (row, place) in self.rows.here.iter().zip(&self.places) {
            if place.is_none() {
                let identity = row.message.identity.clone();
                seen.entries.entry(identity).or_default();
            }
        }
        for entry in entries {
            let id = entry.message_id.as_deref();
            let id = id.and_then(IdentityKey::from_message_id);
            if let Some(there) = id.and_then(|id| seen.entries.get_mut(&id)) {
                there.push(entry.id.clone());
            }
        }
        let now = entries.first().map(|entry| &entry.id);
        for row in self.rows.here.iter().chain(&self.rows.others) {
            if seen.entries.contains_key(&row.message.identity) {
                let copy = row.copy.iter();
                (seen.held).extend(copy.filter(|id| to.is_renumbered(id, now)).cloned());
            }
        }
        seen
    }

    /// The copies that only their Message-ID can tell.
    async fn by_match(
        &mut self,
        unit: &Unit<'_>,
        dest: &Folder,
        entries: &mut [DestEntry],
    ) -> R<()> {
        let one = [None];
        let turns = if unit.to.stores_key() {
            &one[..]
        } else {
            &TURNS
        };
        for &turn in turns {
            let mut found = self.matched(entries, turn);
            if !found.ask.is_empty() {
                for &at in &found.ask {
                    let entry = &mut entries[at];
                    let files = || unit.to.attachments_of(dest, &entry.id);
                    match unit.hold.call(files).await {
                        // It vanished meanwhile, or the server cannot show it.
                        Err(error)
                            if matches!(error.class, ErrorClass::Rejected | ErrorClass::Gone) => {}
                        files => entry.attachments = files?,
                    }
                }
                found = self.matched(entries, turn);
            }
            self.take(found, entries, turn);
        }
        Ok(())
    }

    /// Pure. `turn`: only these rows get a copy. `None`: the destination stores our key, and there is only one turn.
    fn matched(&mut self, entries: &[DestEntry], turn: Option<Turn>) -> Matched {
        // A copy that we made, or began to make, is whole. So its files say nothing, and those of the messages in other folders are not known.
        let is_ours = turn.is_some_and(|turn| turn < Turn::New);
        let needs = match self.names {
            // Nobody knows whether this one arrived. When it did, it has the second that we sent.
            _ if turn == Some(Turn::Begun) => Needs::Second,
            _ if is_ours => Needs::Nothing,
            None => Needs::Second,
            Some(_) => Needs::Files,
        };
        let is_bare = needs != Needs::Files;

        let rows = self.rows;
        // What the row has here, and whether it looks for its copy now. One that has had its turn still waits for a copy. One whose
        // turn comes later, or never, does not: nothing says yet that there is a copy of it.
        let part = |at: usize, has_copy: bool, may_look: bool| match (turn, self.turns[at]) {
            (None, _) => (has_copy, may_look),
            (Some(turn), Some(own)) if own <= turn => {
                (has_copy, may_look && own == turn && !has_copy)
            }
            _ => (true, false),
        };
        let here = rows.here.iter().zip(&self.places).enumerate();
        let here = here.map(|(at, (row, place))| {
            let is_here = |place: &Place| place.folder.is_none() || turn.is_some();
            let is_here = place.as_ref().is_some_and(is_here);
            let (has_copy, looks) = part(at, is_here, place.is_none());
            Wanted {
                message: &row.message,
                files: match files_of(self.names, row) {
                    _ if is_bare => Some(&[]),
                    Attachments::Known(files) => Some(files),
                    Attachments::Unknown => None,
                },
                has_copy,
                is_other: !looks,
            }
        });
        let there: HashSet<_> = entries.iter().map(|entry| &entry.id).collect();
        let others = rows.others.iter().zip(rows.here.len()..).map(|(row, at)| {
            let is_there = row.copy.as_ref().is_some_and(|copy| there.contains(copy));
            // So that no message of this folder takes their copy.
            let has_copy = is_there || self.held.contains(&at);
            let may_have_one = !row.done && !row.begun && (row.written || row.copy.is_some());
            let (has_copy, looks) = match turn {
                // It failed after we sent it. Its copy can be there, so it waits from the first turn on.
                Some(_) if may_have_one => (has_copy, false),
                _ => part(at, has_copy, is_ours),
            };
            Wanted {
                message: &row.message,
                files: is_bare.then_some(&[]),
                has_copy,
                is_other: !looks,
            }
        });
        let wanted: Vec<_> = here.chain(others).collect();
        for entry in entries {
            let id = entry.message_id.as_deref();
            let id = id.and_then(IdentityKey::from_message_id);
            let of = id.zip(second(entry.received_at));
            if of.is_some_and(|of| rows.strangers.contains(&of)) {
                self.taken.insert(entry.id.clone());
            }
        }
        match_rows(&wanted, entries, &self.taken, needs)
    }

    /// Gives the rows what `matched` has found for them.
    fn take(&mut self, found: Matched, entries: &[DestEntry], turn: Option<Turn>) {
        let here = self.rows.here.len();
        for (row, found) in found.rows.into_iter().enumerate() {
            match found {
                Match::Entry { at, is_sure } => {
                    let id = entries[at].id.clone();
                    self.taken.insert(id.clone());
                    let Some(place) = self.places.get_mut(row) else {
                        self.held.insert(row);
                        continue;
                    };
                    let row = &self.rows.here[row];
                    *place = Some(Place {
                        folder: None,
                        id,
                        has_date: has_date(row, &entries[at]),
                        ours: turn.is_some() && row.done && row.written,
                        is_sure,
                    });
                }
                Match::Unclear if row < here => _ = self.unclear.insert(row),
                Match::Unclear | Match::Missing => {}
            }
        }
        self.crowd = found.crowd;
    }

    /// Looks in every folder for the rows without a copy that `which` names.
    async fn moved(&mut self, unit: &Unit<'_>, which: impl Fn(&Row) -> bool) -> R<()> {
        let stores_key = unit.to.stores_key();
        for (row, place) in self.rows.here.iter().zip(&mut self.places) {
            // Without a key only an id can tell.
            if place.is_none() && which(row) && (stores_key || row.copy.is_some()) {
                let held = row.copy.as_ref().filter(|&id| !self.taken.contains(id));
                let ours = find_moved(unit, row.message.key, None).await?;
                let (is_ours, there) = match ours {
                    None => (false, find_moved(unit, row.message.key, held).await?),
                    ours => (true, ours),
                };
                if let Some((folder, id)) = there {
                    self.taken.insert(id.clone());
                    *place = Some(Place {
                        folder: Some(folder),
                        id,
                        has_date: false,
                        ours: is_ours,
                        is_sure: true,
                    });
                }
            }
        }
        Ok(())
    }
}

/// Two times are the same when their second is: no list of a server says more.
fn second(date: Option<OffsetDateTime>) -> Option<i64> {
    date.map(OffsetDateTime::unix_timestamp)
}

fn has_date(row: &Row, entry: &DestEntry) -> bool {
    let sent = second(row.message.date);
    sent.is_some() && sent == second(entry.received_at)
}

/// A message that goes to this destination folder, from this source folder or another one.
struct Wanted<'a> {
    message: &'a OpenRow,
    /// `None`: nobody knows.
    files: Option<&'a [AttachmentMeta]>,
    /// Its copy is in this destination folder.
    has_copy: bool,
    /// Its row needs no answer here: it is in another folder, or its copy is.
    is_other: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Match {
    /// The index of its copy. `is_sure`: no other entry and no other message can be meant.
    Entry {
        at: usize,
        is_sure: bool,
    },
    Missing,
    Unclear,
}

struct Matched {
    rows: Vec<Match>,
    /// For each message how many entries and other messages have its Message-ID.
    crowd: Vec<usize>,
    /// Entries whose attachments would tell more.
    ask: Vec<usize>,
}

/// To compare more files with one another than this, only for one Message-ID, takes too long.
const MOST_PAIRS: usize = 10_000;

/// What an entry needs besides the Message-ID to be the copy of a message.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Needs {
    /// Its files, where they can tell something.
    Files,
    Nothing,
    /// Nothing says that the message has a copy, and nobody compares files. A wrong match loses a message then, and a
    /// missed one only doubles it. So an entry of another second is not its copy.
    Second,
}

/// Pure: what the destination folder has for each message without a copy, by Message-ID. `taken`: entries
/// that have a row.
fn match_rows(
    all: &[Wanted<'_>],
    entries: &[DestEntry],
    taken: &HashSet<DestId>,
    needs: Needs,
) -> Matched {
    let mut groups: HashMap<_, (Vec<_>, Vec<_>)> = HashMap::new();
    for (at, wanted) in all.iter().enumerate() {
        let group = groups.entry(&wanted.message.identity).or_default();
        group.0.push(at);
    }
    for (at, entry) in entries.iter().enumerate() {
        let id = entry.message_id.as_deref();
        let id = id.and_then(IdentityKey::from_message_id);
        if let Some(group) = id.and_then(|id| groups.get_mut(&id)) {
            group.1.push(at);
        }
    }
    let mut found = Matched {
        rows: vec![Match::Missing; all.len()],
        crowd: vec![0; all.len()],
        ask: Vec::new(),
    };
    for (twins, there) in groups.into_values() {
        for &at in &twins {
            found.crowd[at] = twins.len() - 1 + there.len();
        }
        let is_free = |at: &usize| entries[*at].key.is_none() && !taken.contains(&entries[*at].id);
        let mut free: Vec<_> = there.iter().copied().filter(is_free).collect();
        if needs == Needs::Second && !free.is_empty() {
            let open = twins.iter().map(|&at| &all[at]);
            let open = open.filter(|wanted| !wanted.has_copy && !wanted.is_other);
            let dates: HashSet<_> = open.map(|wanted| second(wanted.message.date)).collect();
            free.retain(|&at| {
                let date = second(entries[at].received_at);
                date.is_none() || dates.contains(&None) || dates.contains(&date)
            });
        }
        match_group(all, &twins, entries, &there, free, needs, &mut found);
    }
    found
}

/// Pure: the messages and the entries with one Message-ID. `free`: the entries without a row. What is not
/// certain is unclear.
fn match_group(
    all: &[Wanted<'_>],
    twins: &[usize],
    entries: &[DestEntry],
    there: &[usize],
    mut free: Vec<usize>,
    needs: Needs,
    found: &mut Matched,
) {
    let is_open = |at: &usize| !all[*at].has_copy && !all[*at].is_other;
    let open: Vec<_> = twins.iter().copied().filter(is_open).collect();
    if open.is_empty() || free.is_empty() {
        return;
    }
    let is_alone = twins.len() == 1;
    if is_alone && free.len() == 1 {
        let is_sure = there.len() == 1;
        found.rows[open[0]] = Match::Entry {
            at: free[0],
            is_sure,
        };
        return;
    }
    for &at in &open {
        found.rows[at] = Match::Unclear;
    }
    let files = |at: usize| all[at].files.unwrap_or_default();
    let shown = |at: usize| match &entries[at].attachments {
        _ if needs != Needs::Files => Some(&[][..]),
        Attachments::Known(files) => Some(&files[..]),
        Attachments::Unknown => None,
    };
    let left: usize = open.iter().map(|&at| files(at).len() + 1).sum();
    let size = |at: &usize| shown(*at).map_or(1, |files| files.len() + 1);
    if left * free.iter().map(size).sum::<usize>() > MOST_PAIRS {
        return;
    }
    found
        .ask
        .extend(free.iter().filter(|&&at| shown(at).is_none()));
    let is_whole = |row: usize, at: usize| {
        all[row].files.is_some() && is_whole(files(row), shown(at).unwrap_or_default())
    };
    let is_same = |row: usize, at: usize| {
        let is_signed = files(row).iter().any(|file| is(file, &SEALED));
        let is_one = |there| is_signed && is_wrapped(there) || has_all(there, files(row));
        is_whole(row, at) && shown(at).is_some_and(is_one)
    };
    let sent = |at: usize| second(all[at].message.date);
    let received = |at: usize| second(entries[at].received_at);
    if is_alone {
        // The one of its second, then one without other files.
        let whole = free.into_iter().filter(|&at| is_whole(open[0], at));
        if let Some(at) =
            whole.min_by_key(|&at| (received(at) != sent(open[0]), !is_same(open[0], at)))
        {
            found.rows[open[0]] = Match::Entry { at, is_sure: false };
        }
        return;
    }

    let dates: HashSet<_> = twins.iter().filter_map(|&at| sent(at)).collect();
    let has_date = |at: usize| received(at).is_some_and(|date| dates.contains(&date));
    let is_dated = there.iter().any(|&at| has_date(at));
    // A tool that lost the dates says nothing with them: then all are as of one second.
    let mut seconds: Vec<_> = open.iter().map(|&row| sent(row)).collect();
    seconds.sort_unstable();
    seconds.dedup();
    seconds.truncate(if is_dated { seconds.len() } else { 1 });
    for date in seconds {
        let is_near = |other: Option<i64>| !is_dated || (other == date && date.is_some());
        let near = |rows: &[usize]| -> Vec<_> {
            rows.iter()
                .copied()
                .filter(|&at| is_near(sent(at)))
                .collect()
        };
        let (twins, open) = (near(twins), near(&open));
        let there: Vec<_> = there.iter().filter(|&&at| is_near(received(at))).collect();
        let mut left = free.clone();
        left.retain(|&at| is_near(received(at)));
        let copies = left.len();
        let mut pairs = Vec::new();
        for &row in &open {
            if let Some(at) = left.iter().position(|&at| is_same(row, at)) {
                pairs.push((row, left.remove(at)));
            }
        }
        // Several messages have either all their copies or none that is certain: one that lost a file can look
        // like the copy of another. And beside our own copy of a message may lie that of another tool.
        let waiting = twins.iter().filter(|&&at| !all[at].has_copy).count();
        let is_whole = pairs.len() == open.len()
            && copies == waiting
            && there.iter().all(|&&at| entries[at].key.is_none());
        let text = |at: usize| (sent(at), all[at].message.size, &all[at].message.subject);
        let is_one_text = twins
            .iter()
            .all(|&at| all[at].message.size.is_some() && text(at) == text(twins[0]));
        if twins.len() == 1 || is_whole || is_one_text {
            let is_sure = twins.len() == 1 && there.len() == 1;
            for (row, at) in pairs {
                found.rows[row] = Match::Entry { at, is_sure };
                free.retain(|&other| other != at);
            }
        }
    }
    for row in open {
        // Each entry that is left has the date of another message.
        let is_elsewhere =
            |&at: &usize| sent(row).is_some() && has_date(at) && received(at) != sent(row);
        if found.rows[row] == Match::Unclear && free.iter().all(is_elsewhere) {
            found.rows[row] = Match::Missing;
        }
    }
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

/// The message left the folder, and somebody deleted its copy.
async fn forget(unit: &Unit<'_>, row: i64) -> R<()> {
    let hold = unit.hold;
    hold.check().await?;
    let gone = ErrorCode::new("engine:source-gone");
    // Both at once: the next claim would copy an open row.
    let mut tx = hold.fenced().await?;
    hold.db(ledger::reopen_row(&mut tx, row, hold.run_no()))
        .await?;
    let end = ledger::finish_row(&mut tx, row, hold.run_no(), Outcome::Skipped(&gone));
    hold.db(end).await?;
    hold.db(tx.commit()).await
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

/// What the Message-ID says about the copy of a row. Only its own one gets files.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Whose {
    /// No other message and no other entry has it.
    Own,
    OneOfSeveral,
    /// It can be the copy of a message in another folder, or of one that the source did not show. So a row that
    /// fails does not get its id.
    Unknown,
}

/// Adds the attachments that the copy lacks, and stores what happened. `Err`: the whole claim ends.
async fn add_missing(
    unit: &Unit<'_>,
    folder: i64,
    route: &Route,
    row: &Row,
    place: &Place,
    files: &Attachments,
    whose: Whose,
) -> R<()> {
    let hold = unit.hold;
    let (mut tries, mut failures) = (Tries::default(), Failures::default());
    while let Err(error) = caught(
        row.message.id,
        try_add(unit, route, row, place, files, whose, &mut tries),
    )
    .await
    {
        if let Err(error) = hold.again(error, &mut failures).await {
            return match error.class {
                ErrorClass::Rejected | ErrorClass::Gone | ErrorClass::Transient { .. } => {
                    // An id that the row had stays: without it a copy that the user moved would be made again.
                    let is_known = row.copy.as_ref() == Some(&place.id);
                    let copy = (is_known || whose != Whose::Unknown).then_some(&place.id);
                    fail(unit, &[(row, copy)], &error.code).await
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

/// The message, opened once for all tries. `None`: the source has it no more, so its copy stays as it is. When the folder
/// still shows it, a second "not found" is a failure: nobody may call a copy whole that lacks a file.
async fn opened<'h>(
    unit: &Unit<'h>,
    route: &Route,
    row: &Row,
    tries: &mut Tries<'h>,
) -> R<Option<RawMessage>> {
    if tries.opened.is_none() {
        let memory = unit.hold.memory(row.message.size).await?;
        let at = &row.message.at;
        let mut message = unit.from.open(&route.source, at).await;
        if matches!(&message, Err(error) if error.class == ErrorClass::Gone) {
            // Gmail answers `list_refs` from the last list of folders.
            unit.from.list_folders().await?;
            if !shown(unit, &route.source).await?.contains(at) {
                return Ok(None);
            }
            message = unit.from.open(&route.source, at).await;
        }
        let failed = |error: MailError| match error.class {
            ErrorClass::Gone => failure(ErrorClass::Rejected, error.code.as_str()),
            _ => error,
        };
        tries.opened = Some((memory, message.map_err(failed)?.raw));
    }
    Ok(tries.opened.as_ref().map(|(_, raw)| raw.clone()))
}

/// The messages that the folder of the source has now.
async fn shown(unit: &Unit<'_>, folder: &Folder) -> R<HashSet<SourceRef>> {
    or_gone(unit.from.list_refs(folder).try_collect().await)
}

/// One try. It looks first: an answer that was lost may have come after the files had arrived.
async fn try_add<'h>(
    unit: &Unit<'h>,
    route: &Route,
    row: &Row,
    place: &Place,
    files: &Attachments,
    whose: Whose,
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
        && is_whole(files, there)
    {
        return Ok(());
    }
    let Some(raw) = opened(unit, route, row, tries).await? else {
        return Ok(());
    };
    // The listing may read a file name in another way, and it does not know the sizes.
    let missing = match missing_files(&raw, &there) {
        Missing::Nothing => return Ok(()),
        Missing::These(files) if whose == Whose::Own => files,
        Missing::These(_) => {
            let code = "engine:same-message-id";
            return Err(failure(ErrorClass::Rejected, code));
        }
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
            if has_all(&files, there) || is_wrapped(there) {
                Missing::Nothing
            } else {
                Missing::Unclear
            }
        }
        Attachments::Known(there) => {
            let every: Vec<_> = (0..files.len()).collect();
            let parts = LazyCell::new(|| mime::parts(raw, &every));
            // One that is damaged is left out, and then no place is right.
            let same = |one: usize, two: usize| {
                parts.len() == files.len() && parts[one].bytes == parts[two].bytes
            };
            compare(&files, there, same)
        }
        Attachments::Unknown => Missing::Unclear,
    }
}

fn is_sealed(source: &[AttachmentMeta], there: &[AttachmentMeta]) -> bool {
    source.iter().any(|file| is(file, &SEALED))
        || there.iter().any(|file| is(file, &["multipart/signed"]))
}

/// Microsoft 365 shows a signed or encrypted message as one file.
fn is_wrapped(there: &[AttachmentMeta]) -> bool {
    let is_whole = |file: &AttachmentMeta| {
        let kind = lower(file.content_type.as_deref().unwrap_or_default().trim());
        let name = lower(file.name.as_deref().unwrap_or_default().trim());
        kind == "multipart/signed" || kind.ends_with("pkcs7-mime") || name == "smime.p7m"
    };
    matches!(there, [file] if is_whole(file))
}

/// Pure: the copy with these files lacks none.
fn is_whole(files: &[AttachmentMeta], there: &[AttachmentMeta]) -> bool {
    has_all(files, there) || (is_sealed(files, there) && is_wrapped(there))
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
    // Pairs by name that say little: the copy has no bytes, or it has the size of another file.
    let (mut is_empty, mut is_other) = (false, false);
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
                    let (file, there) = (&source[*first], &there[at]);
                    if !is(file, &MAIL) {
                        is_empty |= there.size == Some(0) && file.size != Some(0);
                        is_other |= file.size.and(there.size).is_some() && !has_size(file, there);
                    }
                }
            }
        }
    }
    // A renamed file. `ATT00001.txt` is the name of a server for a part that had none.
    let is_numbered = |file: &AttachmentMeta| {
        let name = text(&file.name);
        name.strip_prefix("att")
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    let is_like = |file: usize, at: usize| {
        let kind = text(&there[at].content_type);
        let has_own_name = name(&source[file]).is_some() && !is_numbered(&source[file]);
        !(kind.is_empty() || has_own_name && is_numbered(&there[at]))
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
    // The files of one name and nearly one size: nobody knows which is which, but none is missing.
    let is_any = |file: usize, at: usize| {
        let named = name(&source[file]);
        named.is_some() && named == name(&there[at]) && has_size(&source[file], &there[at])
    };
    let are_all = |files: &[usize], others: &[usize]| {
        let is_one = |&file: &usize| others.iter().all(|&at| is_any(file, at));
        files.len() <= others.len() && files.iter().all(is_one)
    };
    match (left(&open), left(&free)) {
        _ if is_empty => Missing::Unclear,
        (files, others) if are_all(&files, &others) => Missing::Nothing,
        (files, others) if others.is_empty() && !is_other => Missing::These(files),
        _ => Missing::Unclear,
    }
}

#[cfg(test)]
mod tests {
    use emaigrator_core::{Attachments, FolderPath, FolderRole, MigrationKey, RawMessage};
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
            // Two of one size: only when both are there none is missing. A third one is not added beside them.
            (
                &[
                    ("x.png", PNG, 60 * KB),
                    ("x.png", PNG, 9),
                    ("x.png", PNG, 61 * KB),
                ],
                &[
                    ("y.png", PNG, 9),
                    ("x.png", PNG, 63 * KB),
                    ("x.png", PNG, 63 * KB),
                ],
                Nothing,
            ),
            (
                &[
                    ("x.png", PNG, 60 * KB),
                    ("x.png", PNG, 9),
                    ("x.png", PNG, 61 * KB),
                ],
                &[("y.png", PNG, 9), ("x.png", PNG, 63 * KB)],
                Unclear,
            ),
            (
                &[
                    ("x.png", PNG, 60 * KB),
                    ("x.png", PNG, 9),
                    ("x.png", PNG, 61 * KB),
                ],
                &[("x.png", PNG, 63 * KB), ("x.png", PNG, 63 * KB)],
                Unclear,
            ),
            // One of them was cut off.
            (
                &[
                    ("x.png", PNG, 60 * KB),
                    ("x.png", PNG, 9),
                    ("x.png", PNG, 61 * KB),
                ],
                &[
                    ("y.png", PNG, 9),
                    ("x.png", PNG, 63 * KB),
                    ("x.png", PNG, 40 * KB),
                ],
                Unclear,
            ),
            // No name is not one name.
            (
                &[("", PNG, 60 * KB), ("", PNG, 61 * KB)],
                &[("", PNG, 63 * KB), ("", PNG, 63 * KB)],
                Unclear,
            ),
            // The two of 50 kB have the same bytes, see below.
            (
                &[("x.png", PNG, 50 * KB), ("x.png", PNG, 50 * KB)],
                &[("x.png", PNG, 50 * KB)],
                These(vec![1]),
            ),
            // `a:b` was stored as `a_b`, and the real `a_b` is lost.
            (
                &[("a:b.pdf", PDF, 90 * KB), ("a_b.pdf", PDF, 9 * KB)],
                &[("a_b.pdf", PDF, 90 * KB)],
                Unclear,
            ),
            (
                &[("a.pdf", PDF, 9 * KB)],
                &[("a.pdf", PDF, 90 * KB)],
                Nothing,
            ),
            // A name that a server gave to a part without one.
            (
                &[("notes.txt", TEXT, KB)],
                &[("ATT00001.txt", TEXT, KB)],
                Unclear,
            ),
            (&[("", TEXT, KB)], &[("ATT00001.txt", TEXT, KB)], Nothing),
            (
                &[("ATT00007.txt", TEXT, KB)],
                &[("ATT00001.txt", TEXT, KB)],
                Nothing,
            ),
            (&[("n.txt", TEXT, KB)], &[("attic.txt", TEXT, KB)], Nothing),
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
        // No bytes at all, and nobody knows whether that is right.
        let (mut full, mut empty) = (files(&[("a.pdf", PDF, KB)]), files(&[("a.pdf", PDF, 0)]));
        empty[0].size = Some(0);
        assert_eq!(compare(&full, &empty, |_, _| false), Unclear);
        full[0].size = None;
        assert_eq!(compare(&full, &empty, |_, _| false), Unclear);
        full[0].size = Some(0);
        assert_eq!(compare(&full, &empty, |_, _| false), Nothing);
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
        // Microsoft 365 shows a signed message as one of these.
        let wrapped = [
            ("x", "Multipart/Signed", 0),
            ("x", "application/x-pkcs7-mime", 0),
            ("SMIME.p7m", "application/x", 0),
        ];
        for kind in SEALED
            .into_iter()
            .chain(["application/pkcs7-mime", "application/x-pkcs7-mime"])
        {
            let sealed = mail(
                "multipart/mixed",
                &(pdf.clone() + &part(&(kind.to_uppercase() + "; name=s"))),
            );
            for file in wrapped {
                let whole = missing_files(&sealed, &known(&[file]));
                assert_eq!(whole, Missing::Nothing, "{kind} {file:?}");
                let more = missing_files(&sealed, &known(&[file, file]));
                assert_eq!(more, Missing::Unclear, "{kind} {file:?}");
            }
            let every = known(&[("a.pdf", PDF, 0), ("s", kind, 0)]);
            assert_eq!(missing_files(&sealed, &every), Missing::Nothing, "{kind}");
            for part in [&one, &none, &known(&[("a.pdf", PDF, 0)])] {
                assert_eq!(missing_files(&sealed, part), Missing::Unclear, "{kind}");
            }
        }
        let signed = pdf.clone() + &part("application/octet-stream; name=smime.p7s");
        let signed = mail("multipart/signed", &signed);
        assert_eq!(
            missing_files(&signed, &known(&wrapped[..1])),
            Missing::Nothing
        );
        assert_eq!(missing_files(&signed, &one), Missing::Unclear);
        assert_eq!(missing_files(&signed, &none), Missing::Unclear);

        // Only the copy says that it was signed.
        let plain = mail("multipart/mixed", &pdf);
        assert_eq!(
            missing_files(&plain, &known(&wrapped[..1])),
            Missing::Nothing
        );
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

    /// Two messages of the same size are equal when their second is.
    fn message(n: u32, second: i64, size: u64) -> OpenRow {
        let identity = IdentityKey::from_message_id(SAME).unwrap();
        OpenRow {
            id: n.into(),
            key: MigrationKey::new(&identity, &FolderPath(vec!["Inbox".into()]), n),
            identity,
            occurrence: n,
            at: SourceRef(n.to_string()),
            message_id: Some(SAME.into()),
            size: Some(size),
            date: Some(at(second)),
            subject: None,
        }
    }

    /// Received in this second, with these files.
    type One<'a> = (i64, &'a [File<'a>]);

    /// All have one Message-ID. `others`: messages of another folder, and whether they have a copy.
    /// Without `asked` nobody knows the files of the entries.
    fn matched(
        rows: &[One<'_>],
        others: &[(i64, bool)],
        entries: &[One<'_>],
        asked: bool,
    ) -> (Vec<Match>, usize) {
        let known: Vec<_> = rows.iter().map(|(_, list)| files(list)).collect();
        let here = (1..)
            .zip(rows)
            .map(|(n, (date, _))| message(n, *date, n.into()));
        let here: Vec<_> = here.collect();
        let there = (100..)
            .zip(others)
            .map(|(n, (date, _))| message(n, *date, n.into()));
        let there: Vec<_> = there.collect();
        let wanted = |message, files, has_copy, is_other| Wanted {
            message,
            files,
            has_copy,
            is_other,
        };
        let here = here.iter().zip(&known);
        let here = here.map(|(message, files)| wanted(message, Some(&files[..]), false, false));
        let there = there.iter().zip(others);
        let there = there.map(|(message, (_, has_copy))| wanted(message, None, *has_copy, true));
        let wanted: Vec<_> = here.chain(there).collect();
        let entries = (0..).zip(entries).map(|(n, (date, list))| DestEntry {
            attachments: if asked {
                Attachments::Known(files(list))
            } else {
                Attachments::Unknown
            },
            ..entry(n, *date)
        });
        let entries: Vec<_> = entries.collect();
        let mut found = match_rows(&wanted, &entries, &HashSet::new(), Needs::Files);
        found.rows.truncate(rows.len());
        (found.rows, found.ask.len())
    }

    fn entry(n: u32, second: i64) -> DestEntry {
        DestEntry {
            id: DestId(n.to_string()),
            message_id: Some(SAME.into()),
            key: None,
            received_at: Some(at(second) + Duration::milliseconds(300)),
            attachments: Attachments::Known(vec![]),
        }
    }

    /// The one and only, and one that can be changed for another one.
    const fn sure(at: usize) -> Match {
        Match::Entry { at, is_sure: true }
    }

    const fn one(at: usize) -> Match {
        Match::Entry { at, is_sure: false }
    }

    const NONE: &[File<'_>] = &[];
    const PDF_A: &[File<'_>] = &[("a.pdf", PDF, 0)];
    const PDF_B: &[File<'_>] = &[("b.pdf", PDF, 0)];
    const BOTH: &[File<'_>] = &[("a.pdf", PDF, 0), ("b.pdf", PDF, 0)];

    #[test]
    #[expect(clippy::too_many_lines, reason = "one table of cases")]
    fn several_messages_with_one_message_id_are_paired_only_when_it_is_certain() {
        use Match::{Missing, Unclear};
        const A: &[File<'_>] = PDF_A;
        const B: &[File<'_>] = PDF_B;
        type Case<'a> = (&'a [One<'a>], &'a [(i64, bool)], &'a [One<'a>], &'a [Match]);
        let cases: &[Case<'_>] = &[
            // One message. One entry is its copy, whatever it holds.
            (&[(1, A)], &[], &[(9, B)], &[sure(0)]),
            (&[(1, A)], &[], &[], &[Missing]),
            // Of several the one that lacks nothing: that of its second, then one with no other file.
            (&[(1, A)], &[], &[(9, NONE), (9, A)], &[one(1)]),
            (&[(1, A)], &[], &[(9, A), (1, BOTH)], &[one(1)]),
            (&[(1, NONE)], &[], &[(9, A), (9, NONE)], &[one(1)]),
            (&[(1, A)], &[], &[(1, NONE), (9, B)], &[Unclear]),
            // Several messages: the second and the files.
            (
                &[(1, A), (2, NONE)],
                &[],
                &[(2, NONE), (1, A)],
                &[sure(1), sure(0)],
            ),
            (
                &[(1, A), (2, NONE)],
                &[],
                &[(2, NONE), (1, NONE)],
                &[Unclear, sure(0)],
            ),
            (
                &[(1, A), (2, NONE)],
                &[],
                &[(2, NONE), (1, BOTH)],
                &[Unclear, sure(0)],
            ),
            // Missing: each entry that is left has the date of another message.
            (
                &[(1, NONE), (2, NONE)],
                &[],
                &[(2, NONE)],
                &[Missing, sure(0)],
            ),
            (
                &[(1, NONE), (2, NONE)],
                &[],
                &[(2, NONE), (2, NONE)],
                &[Missing, one(0)],
            ),
            (&[(1, NONE), (2, A)], &[], &[(2, NONE)], &[Missing, Unclear]),
            (
                &[(1, NONE), (2, NONE)],
                &[],
                &[(2, NONE), (9, NONE)],
                &[Unclear, sure(0)],
            ),
            (&[(1, NONE), (2, NONE)], &[], &[], &[Missing, Missing]),
            // One second, and other texts.
            (
                &[(1, NONE), (1, A)],
                &[],
                &[(1, A), (1, NONE)],
                &[one(1), one(0)],
            ),
            (&[(1, NONE), (1, A)], &[], &[(1, A)], &[Unclear, Unclear]),
            (
                &[(1, NONE), (1, NONE)],
                &[],
                &[(1, NONE)],
                &[Unclear, Unclear],
            ),
            (
                &[(1, NONE), (1, NONE)],
                &[],
                &[(1, NONE); 3],
                &[Unclear, Unclear],
            ),
            // The tool lost the dates.
            (
                &[(1, NONE), (1, A)],
                &[],
                &[(8, A), (9, NONE)],
                &[one(1), one(0)],
            ),
            (
                &[(1, B), (2, A)],
                &[],
                &[(8, A), (9, NONE)],
                &[Unclear, Unclear],
            ),
            (&[(1, NONE), (2, A)], &[], &[(9, A)], &[Unclear, Unclear]),
            (
                &[(1, NONE), (2, NONE)],
                &[],
                &[(9, NONE); 3],
                &[Unclear, Unclear],
            ),
            // Messages of other folders count, and their files are not known.
            (&[(1, A)], &[(2, false)], &[(2, NONE)], &[Missing]),
            (
                &[(1, A)],
                &[(2, false)],
                &[(1, NONE), (2, NONE)],
                &[Unclear],
            ),
            (&[(1, A)], &[(2, true)], &[(9, NONE)], &[Unclear]),
            (&[(1, NONE)], &[(1, false)], &[(1, NONE)], &[Unclear]),
            (&[(1, NONE)], &[(1, true)], &[(1, NONE)], &[one(0)]),
            (&[(1, A)], &[(2, false)], &[(8, NONE), (9, A)], &[one(1)]),
            (&[(1, A)], &[(2, false)], &[(9, A)], &[Unclear]),
        ];
        for (rows, others, entries, expected) in cases {
            let (found, _) = matched(rows, others, entries, true);
            assert_eq!(found, *expected, "{rows:?} {others:?} {entries:?}");
        }

        // One and one need no look at the files, and too many are left alone at once.
        assert_eq!(matched(&[(1, A)], &[], &[(9, A)], false).1, 0);
        assert_eq!(
            matched(&[(1, A), (2, A)], &[], &[(1, A), (2, A)], false).1,
            2
        );
        let (rows, entries) = ([(1, BOTH); 40], [(1, BOTH); 40]);
        assert_eq!(
            matched(&rows, &[], &entries, true).0,
            [one(0); 40].map(|_| Unclear)
        );
        assert_eq!(matched(&rows[1..], &[], &entries[..1], true).0.len(), 39);
    }

    /// Two equal messages need no more than their number. The program must know that they are equal.
    #[test]
    fn equal_messages_share_their_copies() {
        let copies = |two: &OpenRow| {
            let one = message(1, 1, 1);
            let wanted = [&one, two].map(|message| Wanted {
                message,
                files: Some(&[]),
                has_copy: false,
                is_other: false,
            });
            match_rows(&wanted, &[entry(0, 1)], &HashSet::new(), Needs::Files).rows
        };
        let unclear = [Match::Unclear; 2];
        assert_eq!(copies(&message(2, 1, 1)), [one(0), Match::Missing]);
        assert_eq!(copies(&message(2, 1, 2)), unclear);
        let subject = Some("Re: plan".into());
        let other = OpenRow {
            subject,
            ..message(2, 1, 1)
        };
        assert_eq!(copies(&other), unclear);
        let unknown = OpenRow {
            size: None,
            ..message(2, 1, 1)
        };
        assert_eq!(copies(&unknown), unclear);
        let one = OpenRow {
            size: None,
            ..message(1, 1, 1)
        };
        let wanted = [&one, &unknown].map(|message| Wanted {
            message,
            files: Some(&[]),
            has_copy: false,
            is_other: false,
        });
        let found = match_rows(&wanted, &[entry(0, 1)], &HashSet::new(), Needs::Files);
        assert_eq!(found.rows, unclear, "two unknown sizes are not equal");
    }

    /// Microsoft 365 shows a signed message as one file. That is the copy of no message without files.
    #[test]
    fn a_wrapped_file_is_the_copy_of_a_signed_message_only() {
        use Match::Unclear;
        const SIGNED: &[File<'_>] = &[
            ("a.pdf", PDF, 0),
            ("smime.p7s", "application/pkcs7-signature", 0),
        ];
        const WRAPPED: &[File<'_>] = &[("smime.p7m", "multipart/signed", 9_000)];
        let rows = [(1, NONE), (2, SIGNED)];
        for (entries, expected) in [
            ([(8, WRAPPED), (9, NONE)], [one(1), one(0)]),
            ([(8, NONE), (9, WRAPPED)], [one(0), one(1)]),
            ([(8, WRAPPED), (9, WRAPPED)], [Unclear, Unclear]),
        ] {
            assert_eq!(matched(&rows, &[], &entries, true).0, expected);
        }
    }

    #[test]
    fn two_unknown_dates_are_not_the_same() {
        let has_date = |date, received_at| {
            let message = OpenRow {
                date,
                ..message(1, 1, 1)
            };
            let row = Row {
                message,
                begun: false,
                written: false,
                done: false,
                copy: None,
            };
            let entry = DestEntry {
                received_at,
                ..entry(0, 1)
            };
            has_date(&row, &entry)
        };
        assert!(has_date(Some(at(1)), Some(at(1))));
        assert!(!has_date(Some(at(1)), Some(at(2))));
        assert!(!has_date(None, None));
    }

    #[test]
    fn folders_with_one_destination_are_merged() {
        let folder = |id: i64, dest: &[&str], refused: i64| FolderRow {
            id,
            source: FolderPath(vec![id.to_string()]),
            native: String::new(),
            role: FolderRole::None,
            dest: FolderPath(dest.iter().map(ToString::to_string).collect()),
            enumerated_run: None,
            reconciled_run: None,
            verified_run: None,
            error: (id == refused).then(|| ErrorCode::new("imap:command-no")),
            dest_ref: None,
        };
        // None, the first and the last. One that is refused holds for all.
        for refused in [0, 1, 6] {
            let all = [
                folder(1, &["Inbox"], refused),
                folder(2, &["Sent"], refused),
                folder(3, &["Sent Items"], refused),
                folder(4, &["Work"], refused),
                folder(5, &["work"], refused),
                folder(6, &["Inbox", "Work"], refused),
            ];
            let merged = merged(&all, true);
            for (id, folders) in [
                (1, vec![1]),
                (2, vec![2, 3]),
                (3, vec![2, 3]),
                (4, vec![4, 5]),
                (6, vec![6]),
            ] {
                assert_eq!(merged[&id].folders, folders);
                assert_eq!(merged[&id].is_refused, refused > 0);
            }
        }
    }

    /// Another tool copied message 1, and so did we. Its twin of the same second has no copy.
    #[test]
    fn an_entry_beside_our_own_copy_is_not_certain() {
        let [first, second] = [message(1, 1, 1), message(2, 1, 2)];
        let wanted = [(&first, true), (&second, false)].map(|(message, has_copy)| Wanted {
            message,
            files: Some(&[]),
            has_copy,
            is_other: false,
        });
        let ours = DestEntry {
            key: Some(first.key),
            ..entry(0, 1)
        };
        let entries = [ours, entry(1, 1)];
        let found = match_rows(&wanted, &entries, &HashSet::new(), Needs::Files);
        assert_eq!(found.rows[1], Match::Unclear);
        // What a row holds is not free.
        let taken = HashSet::from([entries[1].id.clone()]);
        let found = match_rows(&wanted, &entries, &taken, Needs::Files);
        assert_eq!(found.rows[1], Match::Missing);
        assert_eq!(found.crowd, [3, 3]);
        // The same for a message that has its Message-ID alone.
        let found = match_rows(&wanted[1..], &entries, &HashSet::new(), Needs::Files);
        assert_eq!(found.rows, [one(1)]);
        // The copy that a row holds has the right date, so this tool keeps dates, and the other entry is a stranger.
        let entries = [entry(0, 1), entry(1, 9)];
        let taken = HashSet::from([entries[0].id.clone()]);
        let found = match_rows(&wanted, &entries, &taken, Needs::Files);
        assert_eq!(found.rows[1], Match::Unclear);
    }

    /// Message-ID, second, turn and the copy that the ledger knows.
    type Known<'a> = (&'a str, i64, Option<Turn>, Option<&'a str>);

    /// The copies of these rows, those that are unclear, and the entries that are left. No key is stored here.
    fn in_turns(
        here: &[Known<'_>],
        others: usize,
        entries: &[(&str, &str, i64)],
    ) -> (Vec<Option<String>>, Vec<usize>, Vec<String>) {
        let row = |(n, &(id, date, turn, copy)): (u32, &Known<'_>)| {
            let identity = IdentityKey::from_message_id(id).unwrap();
            Row {
                message: OpenRow {
                    identity,
                    ..message(n, date, n.into())
                },
                done: matches!(turn, None | Some(Turn::Renumbered)),
                begun: turn == Some(Turn::Begun),
                written: true,
                copy: copy.map(|copy| DestId(copy.into())),
            }
        };
        let mut all: Vec<_> = (1..).zip(here).map(row).collect();
        let others = all.split_off(all.len() - others);
        let foreign = others.iter().filter_map(|row| row.copy.clone()).collect();
        let rows = Rows {
            here: all,
            others,
            foreign,
            elsewhere: HashSet::new(),
            strangers: HashSet::new(),
            is_partial: false,
        };
        let entries = entries.iter().map(|&(id, message_id, date)| DestEntry {
            id: DestId(id.into()),
            message_id: Some(message_id.into()),
            ..entry(0, date)
        });
        let entries: Vec<_> = entries.collect();
        let mut found = Found::new(&rows, None);
        found.turns = here.iter().map(|row| row.2).collect();
        for entry in &entries {
            let mut places = rows.here.iter().zip(&mut found.places);
            if let Some((_, place)) = places.find(|(row, _)| row.copy.as_ref() == Some(&entry.id)) {
                found.taken.insert(entry.id.clone());
                *place = Some(Place {
                    folder: None,
                    id: entry.id.clone(),
                    has_date: true,
                    ours: true,
                    is_sure: true,
                });
            }
        }
        for turn in TURNS {
            let matched = found.matched(&entries, turn);
            found.take(matched, &entries, turn);
        }
        let id = |place: &Option<Place>| place.as_ref().map(|place| place.id.0.clone());
        let is_open = |row: &usize| found.places[*row].is_none();
        let mut unclear: Vec<_> = found.unclear.iter().copied().filter(is_open).collect();
        unclear.sort_unstable();
        let free = entries
            .iter()
            .filter(|entry| !found.taken.contains(&entry.id));
        let free = free.map(|entry| entry.id.0.clone()).collect();
        (found.places.iter().map(id).collect(), unclear, free)
    }

    const A: &str = "<a@example.com>";
    const B: &str = "<b@example.com>";

    #[test]
    fn free_entries_leaves_what_no_done_row_holds() {
        let entries = [
            ("7:1:X", A, 1),
            ("7:2:X", A, 1),
            ("7:3:X", B, 1),
            ("7:4:X", B, 1),
        ];
        // The second one has an id from before the folder was numbered anew, so it takes one of the two.
        let held = [
            (A, 1, None, Some("7:2:X")),
            (B, 1, Some(Turn::Renumbered), Some("6:9:X")),
        ];
        assert_eq!(in_turns(&held, 0, &entries).2, ["7:1:X", "7:4:X"]);
        // The same for rows of another folder with this destination.
        assert_eq!(in_turns(&held, 2, &entries).2, ["7:1:X", "7:4:X"]);
        // The copy of the second one lies in another folder, or its user deleted it.
        let held = [held[0], (B, 1, None, Some("6:9:Y"))];
        for others in [0, 2] {
            let free = in_turns(&held, others, &entries).2;
            assert_eq!(free, ["7:1:X", "7:3:X", "7:4:X"]);
        }
        let ids = entries.map(|entry| entry.0);
        assert_eq!(in_turns(&[], 0, &entries).2, ids);
    }

    #[test]
    fn what_surely_has_a_copy_looks_for_it_first() {
        use Turn::{Begun, New, Renumbered};
        let old = Some("6:9:X");
        let one = [("7:1:X", A, 1)];
        let is_first = (vec![None, Some("7:1:X".to_owned())], vec![], vec![]);
        // Of two messages of one second only the other one has a copy.
        let new = (A, 1, Some(New), None);
        for sure in [(A, 1, Some(Renumbered), old), (A, 1, Some(Begun), None)] {
            assert_eq!(in_turns(&[new, sure], 0, &one), is_first);
            // That one is of another source folder: nothing is left for this one.
            let nothing = (vec![None], vec![], vec![]);
            assert_eq!(in_turns(&[new, sure], 1, &one), nothing);
        }
        let begun = (A, 1, Some(Begun), None);
        let renumbered = (A, 1, Some(Renumbered), old);
        assert_eq!(in_turns(&[begun, renumbered], 0, &one), is_first);
        // The user deleted the copy of the first one, so what is there is that of the second one.
        let deleted = (A, 1, None, Some("7:0:X"));
        assert_eq!(in_turns(&[deleted, new], 0, &one), is_first);
        // Nobody can tell which of two that are in the same turn has the copy.
        for twin in [new, begun, renumbered] {
            let unclear = (vec![None, None], vec![0, 1], vec!["7:1:X".to_owned()]);
            assert_eq!(in_turns(&[twin, twin], 0, &one), unclear);
        }
        // But the second does.
        let later = (A, 2, Some(New), None);
        assert_eq!(in_turns(&[later, new], 0, &one), is_first);
        // It has the date of a message whose copy is gone. So it is that message, put back, and not the later one.
        let missing = (vec![None, None], vec![], vec!["7:1:X".to_owned()]);
        assert_eq!(in_turns(&[later, deleted], 0, &one), missing);
        // All copies are there. That is certain only when the last one has looked.
        let three = [("7:1:X", A, 1), ("7:2:X", A, 1), ("7:3:X", A, 1)];
        let (places, unclear, free) = in_turns(&[renumbered, begun, new], 0, &three);
        assert!(places.iter().all(Option::is_some));
        assert_eq!((unclear, free), (vec![], vec![]));
        // One too many: whose is it?
        let (places, unclear, _) = in_turns(&[renumbered, begun], 0, &three);
        assert_eq!((places, unclear), (vec![None, None], vec![0, 1]));
    }

    #[test]
    fn a_folder_of_the_server_counts_and_not_its_name() {
        let folder = |id: i64, dest: &[&str], native: Option<&str>| FolderRow {
            id,
            source: FolderPath(vec![id.to_string()]),
            native: String::new(),
            role: FolderRole::None,
            dest: FolderPath(dest.iter().map(ToString::to_string).collect()),
            enumerated_run: None,
            reconciled_run: None,
            verified_run: None,
            error: None,
            dest_ref: native.map(str::to_owned),
        };
        let all = [
            folder(1, &["Foo"], Some("INBOX.Foo")),
            folder(2, &["foo"], Some("INBOX.foo")),
            // The prefix of the server is INBOX.
            folder(3, &["INBOX", "Foo"], Some("INBOX.Foo")),
            // From before anybody asked.
            folder(4, &["Bar"], None),
            folder(5, &["bar"], None),
        ];
        let of = |stores_key| {
            let merged = merged(&all, stores_key);
            [1, 2, 3, 4, 5].map(|id| merged[&id].folders.clone())
        };
        let by_id = [vec![1, 3], vec![2], vec![1, 3], vec![4, 5], vec![4, 5]];
        assert_eq!(of(false), by_id);
        let by_name = [vec![1, 2], vec![1, 2], vec![3], vec![4, 5], vec![4, 5]];
        assert_eq!(of(true), by_name);
    }

    /// Without our key and without a look at the files.
    #[test]
    fn a_new_message_takes_no_entry_of_another_second() {
        use Match::{Missing, Unclear};
        let undated = |entry| DestEntry {
            received_at: None,
            ..entry
        };
        let found = |dates: &[Option<i64>], entries: &[DestEntry]| {
            let messages = (1..).zip(dates).map(|(n, date)| OpenRow {
                date: date.map(at),
                ..message(n, 0, n.into())
            });
            let messages: Vec<_> = messages.collect();
            let wanted = messages.iter().map(|message| Wanted {
                message,
                files: Some(&[]),
                has_copy: false,
                is_other: false,
            });
            let wanted: Vec<_> = wanted.collect();
            match_rows(&wanted, entries, &HashSet::new(), Needs::Second).rows
        };
        let (first, later) = (Some(1), Some(2));
        assert_eq!(found(&[first], &[entry(0, 9)]), [Missing]);
        assert_eq!(found(&[first], &[entry(0, 9), entry(1, 1)]), [one(1)]);
        let both = [first, later];
        assert_eq!(found(&both, &[entry(0, 9)]), [Missing, Missing]);
        let only_later = [Missing, sure(1)];
        assert_eq!(found(&both, &[entry(0, 9), entry(1, 2)]), only_later);
        // Gmail shows no date, and then the Message-ID has to do.
        assert_eq!(found(&[first], &[undated(entry(0, 9))]), [sure(0)]);
        assert_eq!(found(&both, &[undated(entry(0, 9))]), [Unclear, Unclear]);
        assert_eq!(found(&[None], &[entry(0, 9)]), [sure(0)]);
    }

    #[test]
    fn a_message_without_a_date_is_not_missing_beside_a_copy_of_its_twin() {
        let undated = OpenRow {
            date: None,
            ..message(2, 1, 2)
        };
        let dated = message(1, 1, 1);
        let wanted = [&dated, &undated].map(|message| Wanted {
            message,
            files: Some(&[]),
            has_copy: false,
            is_other: false,
        });
        let found = match_rows(
            &wanted,
            &[entry(0, 1), entry(1, 1)],
            &HashSet::new(),
            Needs::Files,
        );
        assert_eq!(found.rows, [one(0), Match::Unclear]);
    }
}
