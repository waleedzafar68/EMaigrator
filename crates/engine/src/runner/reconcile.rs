//! Steps 3 and 4 in mode `Reconcile`: compares the two live mailboxes, copies what is missing and adds
//! missing attachments. The two listings decide. The ledger is where the result goes, and it remembers
//! which copy belongs to which message. Nothing at the destination is replaced or deleted.
//!
//! Two kinds of mail that another tool moved cannot be recognised, so they are copied:
//! - a message with neither a Message-ID nor a key of ours;
//! - a message that lies in another folder than the one we write to when the first reconcile runs. The
//!   same Message-ID in another folder can be another message of the source, so it is not taken as a match.

use std::{
    borrow::Borrow,
    collections::{HashMap, HashSet, VecDeque},
};

use emaigrator_core::{
    AttachmentMeta, Attachments, DestEntry, DestId, ErrorClass, ErrorCode, Folder, IdentityKey,
    ListItem, ListQuery, MailError, MigrationKey, Opened, SourceRef, lower, mime,
    missing_attachments,
};
use futures_util::{StreamExt, TryStreamExt};
use sqlx::PgTransaction;
use tokio::sync::SemaphorePermit;

use super::mailbox::{
    CHUNK, Names, Route, Unit, caught, copy_row, failure, find_moved, lock, or_gone, wanted,
};
use crate::ledger::{self, FolderRow, OpenRow};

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
}

/// Where a copy is. `None`: in the own destination folder of its row.
type Place = (Option<Folder>, DestId);

pub(super) async fn reconcile_folder(
    unit: &Unit<'_>,
    folder: FolderRow,
    dests: &mut HashMap<i64, Folder>,
) -> R<()> {
    let (hold, id) = (unit.hold, folder.id);
    if folder.reconciled_run == Some(hold.run_no()) || folder.error.is_some() {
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
            let route = unit.route(folder, dests).await?;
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
            let message = OpenRow {
                id: row.id,
                identity: IdentityKey::stored(row.identity_key),
                occurrence: ledger::occurrence(row.occurrence)?,
                at: SourceRef(row.source_ref),
                message_id: row.message_id,
                size: ledger::size(row.size_bytes),
                date: row.message_date,
                subject: row.subject,
            };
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

/// The attachments of each source message that has some. An earlier claim may have listed the folder, so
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
    let places = find(unit, route, rows, foreign).await?;
    let (mut complete, mut work) = (Vec::new(), Vec::new());
    for (row, place) in rows.iter().zip(&places) {
        let files = names.get(&row.message.at);
        match (place, files) {
            (Some((_, id)), None) => complete.push((row, id)),
            (place, files) => work.push((row.message.identity.clone(), (row, place, files))),
        }
    }
    for chunk in complete.chunks(CHUNK) {
        settle(unit, folder, chunk).await?;
    }
    unit.in_groups(work, |(row, place, files)| async move {
        match (place, files) {
            (Some(place), Some(files)) => add_missing(unit, folder, route, row, place, files).await,
            _ => copy_again(unit, route, row).await,
        }
    })
    .await
}

/// Where the copy of each row is. `foreign`: ids that are no copy of `rows`.
async fn find(
    unit: &Unit<'_>,
    route: &Route,
    rows: &[Row],
    foreign: HashSet<DestId>,
) -> R<Vec<Option<Place>>> {
    let list = async || {
        let list = || unit.to.list_entries(&route.dest, false).try_collect();
        or_gone::<Vec<DestEntry>>(unit.hold.call(list).await)
    };
    let mut entries = list().await?;
    let mut found = Found {
        rows,
        places: vec![None; rows.len()],
        taken: foreign,
    };
    let mut first = found.clone();
    first.by_held_id(&entries);
    first.by_match(&entries);
    if first.places.iter().all(Option::is_some) {
        return Ok(first.places);
    }

    // The pages of a list shift when the user deletes a message meanwhile, and then one is left out.
    let known: HashSet<_> = entries.iter().map(|entry| entry.id.clone()).collect();
    let again = list().await?.into_iter();
    entries.extend(again.filter(|entry| !known.contains(&entry.id)));
    let keys = found.by_held_id(&entries);
    // Before `by_match`: when the user moved the copy of this row, an equal one here belongs to another row.
    found
        .moved(unit, |row| row.copy.is_some() && !keys.contains(&row.key))
        .await?;
    found.by_match(&entries);
    found.moved(unit, |_| true).await?;
    Ok(found.places)
}

/// The copies found so far. No copy answers for two rows.
#[derive(Clone)]
struct Found<'a> {
    rows: &'a [Row],
    places: Vec<Option<Place>>,
    /// Without a key of ours an entry may be the copy of only one row.
    taken: HashSet<DestId>,
}

impl Found<'_> {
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
                *place = Some((None, id.clone()));
            }
        }
        keys
    }

    fn by_match(&mut self, entries: &[DestEntry]) {
        let free = |entry: &&DestEntry| entry.key.is_some() || !self.taken.contains(&entry.id);
        let entries: Vec<_> = entries.iter().filter(free).collect();
        let open = |at: &usize| self.places[*at].is_none();
        let open: Vec<_> = (0..self.rows.len()).filter(open).collect();
        let rows = open.iter().map(|&at| &self.rows[at]);
        let rows: Vec<_> = rows
            .map(|row| (row.message.identity.clone(), row.key))
            .collect();
        for (at, entry) in open.into_iter().zip(match_rows(&rows, &entries)) {
            if let Some(entry) = entry {
                let id = &entries[entry].id;
                self.taken.insert(id.clone());
                self.places[at] = Some((None, id.clone()));
            }
        }
    }

    /// Looks in every folder for the rows without a copy that `which` names.
    async fn moved(&mut self, unit: &Unit<'_>, which: impl Fn(&Row) -> bool) -> R<()> {
        for (row, place) in self.rows.iter().zip(&mut self.places) {
            if place.is_none() && which(row) {
                let held = row.copy.as_ref().filter(|&id| !self.taken.contains(id));
                if let Some((folder, id)) = find_moved(unit, row.key, held).await? {
                    self.taken.insert(id.clone());
                    *place = Some((Some(folder), id));
                }
            }
        }
        Ok(())
    }
}

/// Pure: for each row the index of its entry in the row's own destination folder. No entry is used twice.
/// First by our key. Then by Message-ID, but only an entry without a key: one with a key is the copy of
/// another message.
pub(super) fn match_rows(
    rows: &[(IdentityKey, MigrationKey)],
    entries: &[impl Borrow<DestEntry>],
) -> Vec<Option<usize>> {
    let mut by_key = HashMap::new();
    let mut by_identity: HashMap<IdentityKey, VecDeque<usize>> = HashMap::new();
    for (at, entry) in entries.iter().map(Borrow::borrow).enumerate() {
        if let Some(key) = entry.key {
            by_key.insert(key, at);
        } else if let Some(id) = &entry.message_id
            && let Some(identity) = IdentityKey::from_message_id(id)
        {
            by_identity.entry(identity).or_default().push_back(at);
        }
    }
    let by_key = |(_, key): &(_, MigrationKey)| by_key.remove(key);
    let mut found: Vec<_> = rows.iter().map(by_key).collect();
    for ((identity, _), found) in rows.iter().zip(&mut found) {
        if found.is_none() {
            *found = by_identity.get_mut(identity).and_then(VecDeque::pop_front);
        }
    }
    found
}

/// Stores the copies that need nothing.
async fn settle(unit: &Unit<'_>, folder: i64, complete: &[(&Row, &DestId)]) -> R<()> {
    let hold = unit.hold;
    if complete.iter().all(|(row, id)| row.knows(id)) {
        return Ok(());
    }
    let mut tx = hold.fenced().await?;
    store_place(unit, &mut tx, folder, complete).await?;
    hold.count(&mut tx).await?;
    hold.db(tx.commit()).await?;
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
    opened: Option<(SemaphorePermit<'h>, Opened)>,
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
    files: &[AttachmentMeta],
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
                    fail(unit, row, &place.1, &error.code).await
                }
                _ => Err(error),
            };
        }
    }
    if !tries.added && row.knows(&place.1) {
        // No progress either: a claim that only looked would else be repeated for ever.
        return Ok(());
    }
    let mut tx = hold.fenced().await?;
    if tries.added {
        let count = sqlx::query_file!("src/sql/add_backfilled.sql", folder);
        hold.db(count.execute(&mut *tx)).await?;
    }
    store_place(unit, &mut tx, folder, &[(row, &place.1)]).await?;
    hold.db(tx.commit()).await?;
    if !row.done {
        lock(&hold.progress).counts.skipped += 1;
    }
    hold.made_progress().await
}

/// One try. It looks first: an answer that was lost may have come after the files had arrived.
async fn try_add<'h>(
    unit: &Unit<'h>,
    route: &Route,
    row: &Row,
    (folder, id): &Place,
    files: &[AttachmentMeta],
    tries: &mut Tries<'h>,
) -> R<()> {
    let hold = unit.hold;
    let folder = folder.as_ref().unwrap_or(&route.dest);
    let there = unit.to.attachments_of(folder, id).await?;
    if let (Attachments::Unknown, Some(code)) = (&there, &tries.lost) {
        // Nobody can tell what arrived.
        return Err(failure(ErrorClass::Rejected, code.as_str()));
    }
    if to_add(files, &there).is_empty() {
        return Ok(());
    }
    let message = if let Some((_, message)) = &tries.opened {
        message
    } else {
        let memory = hold.memory(row.message.size).await?;
        let message = match unit.from.open(&route.source, &row.message.at).await {
            // The copy stays as it is.
            Err(error) if error.class == ErrorClass::Gone => return Ok(()),
            message => message?,
        };
        &tries.opened.insert((memory, message)).1
    };
    // Once more, because the listing may read an encoded file name in another way than `parts`.
    let missing = to_add(&mime::attachments(&message.raw), &there);
    let parts = mime::parts(&message.raw, &missing);
    let is_whole = parts.len() == missing.len();
    if !parts.is_empty() {
        tries.added = true;
        let added = unit.to.add_attachments(folder, id, parts).await;
        added.inspect_err(|error| tries.lost = Some(error.code.clone()))?;
    }
    if is_whole {
        Ok(())
    } else {
        let code = "engine:attachment-unreadable";
        Err(failure(ErrorClass::Rejected, code))
    }
}

/// The copy is there, but not with everything.
async fn fail(unit: &Unit<'_>, row: &Row, copy: &DestId, code: &ErrorCode) -> R<()> {
    let hold = unit.hold;
    let mut tx = hold.fenced().await?;
    let (run, code) = (hold.run_no(), code.as_str());
    let fail = sqlx::query_file!("src/sql/fail_repair.sql", row.message.id, run, code, copy.0);
    hold.db(fail.execute(&mut *tx)).await?;
    hold.db(tx.commit()).await?;
    crate::metrics::parked();
    if row.done {
        not_done(unit);
    }
    lock(&hold.progress).counts.failed += 1;
    Ok(())
}

/// A server changes a signed or encrypted message as a whole, and a repair would break it.
const SEALED: [&str; 6] = [
    "application/pkcs7-signature",
    "application/x-pkcs7-signature",
    "application/pkcs7-mime",
    "application/x-pkcs7-mime",
    "application/pgp-signature",
    "application/pgp-encrypted",
];

/// Pure: which attachments to add to one message that is already there. A destination may change names and
/// types, so this returns too few rather than a file that is there under another name.
pub(super) fn to_add(source: &[AttachmentMeta], dest: &Attachments) -> Vec<AttachmentMeta> {
    let Attachments::Known(dest) = dest else {
        return Vec::new();
    };
    let is = |file: &AttachmentMeta, kinds: &[&str]| {
        let kind = file.content_type.as_deref().unwrap_or_default().trim();
        kinds.iter().any(|known| known.eq_ignore_ascii_case(kind))
    };
    if source.iter().any(|file| is(file, &SEALED))
        || dest.iter().any(|file| is(file, &["multipart/signed"]))
    {
        return Vec::new();
    }
    let name = |file: &AttachmentMeta| lower(file.name.as_deref().unwrap_or_default().trim());
    let is_mail = |file: &AttachmentMeta| is(file, &["message/rfc822"]);
    let mut unused = missing_attachments(dest, source);
    let mut missing = missing_attachments(source, dest);
    missing.retain(|file| {
        let same = unused.iter().position(|other| {
            (is_mail(file) && is_mail(other))
                || (!name(file).is_empty() && name(file) == name(other))
        });
        same.map(|at| unused.swap_remove(at)).is_none()
    });
    // Files are added in their order, so the last ones are those that a broken try left out.
    let room = source.len().saturating_sub(dest.len());
    missing.split_off(missing.len().saturating_sub(room))
}

#[cfg(test)]
mod tests {
    use emaigrator_core::{AttachmentMeta, Attachments};

    use super::to_add;

    fn files(list: &[(&str, &str)]) -> Vec<AttachmentMeta> {
        let text = |text: &str| (!text.is_empty()).then(|| text.to_owned());
        let file = |&(name, kind): &(&str, &str)| AttachmentMeta {
            name: text(name),
            content_type: text(kind),
            size: None,
        };
        list.iter().map(file).collect()
    }

    #[test]
    fn graph_new_5_names_changed_by_the_destination_add_nothing() {
        const PDF: &str = "application/pdf";
        const PNG: &str = "image/png";
        const TEXT: &str = "text/plain";
        const MAIL: &str = "message/rfc822";
        const SIGNATURE: &str = "application/pkcs7-signature";
        type Files<'a> = &'a [(&'a str, &'a str)];
        let cases: &[(Files<'_>, Files<'_>, Files<'_>)] = &[
            (
                &[("a.pdf", PDF), ("b.pdf", PDF)],
                &[("A.PDF", PDF)],
                &[("b.pdf", PDF)],
            ),
            (&[("photo.png", PNG)], &[("photo.png", "image/x-png")], &[]),
            (&[("", MAIL)], &[("Re: plan", MAIL)], &[]),
            (
                &[("x.png", PNG), ("x.png", PNG)],
                &[("x.png", PNG)],
                &[("x.png", PNG)],
            ),
            (
                &[("a.txt", TEXT), ("b.txt", TEXT)],
                &[("c.txt", TEXT), ("d.txt", TEXT)],
                &[],
            ),
            (
                &[("b.pdf", PDF), ("photo.png", PNG)],
                &[("photo.png", "image/x-png")],
                &[("b.pdf", PDF)],
            ),
            (
                &[("b.pdf", PDF), ("", MAIL)],
                &[("Re: plan", MAIL)],
                &[("b.pdf", PDF)],
            ),
            (
                &[("a.pdf", PDF), ("b.pdf", PDF), ("c.pdf", PDF)],
                &[("renamed.pdf", PDF)],
                &[("b.pdf", PDF), ("c.pdf", PDF)],
            ),
            (&[("smime.p7s", SIGNATURE), ("a.pdf", PDF)], &[], &[]),
            (
                &[("a.pdf", PDF), ("b.pdf", PDF)],
                &[("", "multipart/signed")],
                &[],
            ),
        ];
        for (source, dest, expected) in cases {
            let dest = Attachments::Known(files(dest));
            assert_eq!(to_add(&files(source), &dest), files(expected), "{source:?}");
        }
        let one = files(&[("a.pdf", PDF)]);
        assert_eq!(to_add(&one, &Attachments::Unknown), []);
    }
}
