//! Step 5: counts what the source and the destination hold now. It reads both live mailboxes and
//! changes neither. A customer deletes the old mailbox because these numbers match.
//!
//! A copy is found by its key or its id. At a destination that stores no key only the id is left, and after the server has numbered a folder
//! anew no id of it is right any more: then the rules of `reconcile` say which copy belongs to which row, and the new ids are stored. Without
//! that the whole folder would be called missing. Known limit: when the person had deleted one of two copies with one Message-ID and one
//! second before that, nobody can know which one is left, and both rows are called missing.

use std::collections::{HashMap, HashSet};

use emaigrator_core::{
    DestId, ErrorClass, ErrorCode, Folder, FolderPath, FolderRole, IdentityKey, ListItem,
    ListQuery, MailError, MigrationKey, SourceRef, Window, in_scope, standard_folder,
};
use futures_util::{StreamExt, TryStreamExt};
use sqlx::types::JsonValue;
use time::OffsetDateTime;

use super::{
    Failures,
    mailbox::{CHUNK, Entries, Unit, caught, entries, lock, may_hold_moved, wanted},
    reconcile::{Merged, merged, numbered_anew},
};
use crate::ledger::{FolderRow, OpenRow, open_row};

type R<T> = Result<T, MailError>;

/// A Migrated row whose copy is not found yet. `is_live`: its message is still at the source.
struct Lost {
    row: i64,
    key: MigrationKey,
    id: Option<DestId>,
    at: SourceRef,
    is_live: bool,
    /// Copied from this folder of drafts. Other mail can lie there for a while.
    is_draft: bool,
}

struct Checked {
    folder: i64,
    /// Before the first listing.
    since: OffsetDateTime,
    source_count: usize,
    /// The source holds a message that this run neither copied nor reported, or the folder vanished.
    has_new: bool,
    migrated: usize,
    lost: Vec<Lost>,
    /// The own destination folder, when it refused its listing: its native name and the code.
    refused: Option<(String, ErrorCode)>,
}

impl Checked {
    fn find_in(&mut self, there: &Entries) {
        self.lost.retain(|row| {
            let by_id = row.id.as_ref().is_some_and(|id| there.others.contains(id));
            !by_id && !there.keys.contains_key(&row.key)
        });
    }
}

/// `dests`: the destination folders that this claim knows, by the id of the row of `folders`.
pub(super) async fn verify_mailbox(unit: &Unit<'_>, dests: &HashMap<i64, Folder>) -> R<()> {
    forget_old(unit).await?;
    check(unit, dests).await?;
    // A server may have named a wait of hours in the middle. Only once more, because the check of a very large
    // mailbox may itself take hours and must end.
    if forget_old(unit).await? > 0 {
        check(unit, dests).await?;
    }
    Ok(())
}

/// Takes back the numbers that say nothing about now. Returns how many folders had some.
async fn forget_old(unit: &Unit<'_>) -> R<u64> {
    let hold = unit.hold;
    let mut tx = hold.fenced().await?;
    let forget = sqlx::query_file!("src/sql/forget_verify.sql", hold.mailbox, hold.run_no());
    let old = hold.db(forget.execute(&mut *tx)).await?;
    hold.db(tx.commit()).await?;
    Ok(old.rows_affected())
}

/// Counts every folder that has no number of this run.
async fn check(unit: &Unit<'_>, dests: &HashMap<i64, Folder>) -> R<()> {
    let (hold, settings) = (unit.hold, &unit.settings);
    let mut source = unit.shown_folders().await?;
    source.retain(|folder| in_scope(&folder.path, &settings.include, &settings.exclude));
    let source = source.into_iter().filter(|folder| folder.selectable);
    let mut source: HashMap<_, _> = source.map(|f| (f.path.clone(), f)).collect();

    let mut tree = None;
    let (mut incomplete, mut counted) = (Vec::new(), Vec::new());
    let mut moved = HashSet::new();
    let folders = unit.folders().await?;
    let merged = merged(&folders, unit.to.stores_key());
    for row in folders {
        let now = source.remove(&row.source);
        // The source refused a folder with an error, so nobody can count it.
        if row.error.is_some() {
            continue;
        }
        if row.verified_run == Some(hold.run_no()) {
            counted.extend(now.map(|folder| (row.id, folder)));
            continue;
        }
        lock(&hold.progress).folder = Some(row.source.clone());
        let since = sqlx::query_file_scalar!("src/sql/server_time.sql").fetch_one(hold.pool());
        let since = hold.db(since).await?;
        let live = match &now {
            Some(folder) => hold.call(|| live_refs(unit, folder)).await,
            None => Ok(Some(HashSet::new())),
        };
        let live = match live {
            Err(error) if error.class == ErrorClass::Rejected => {
                unit.leave_out(row.id, &error.code).await?;
                continue;
            }
            live => live?,
        };
        let vanished = live.is_none();
        let live = live.unwrap_or_default();
        let mut checked = compare(unit, &row, now.as_ref(), since, &live, &mut moved).await?;
        checked.has_new |= vanished;
        if !checked.lost.is_empty() {
            let mut dest = dests.get(&row.id);
            if dest.is_none() {
                // `ensure_folder` would make a folder again that the user has renamed.
                if tree.is_none() {
                    tree = Some(hold.call(|| unit.to.list_folders()).await?);
                }
                let mut all = tree.iter().flatten();
                let is_own = |folder: &Folder| match &row.dest_ref {
                    // It can have another path there than the one that was asked for.
                    Some(native) if !unit.to.stores_key() => folder.native == *native,
                    _ => is_at(folder, &row.dest),
                };
                dest = all.find(|folder| folder.selectable && is_own(folder));
            }
            if let Some(dest) = dest {
                find_here(unit, &row, &merged[&row.id], dest, &mut checked).await?;
            }
        }
        if checked.lost.is_empty() {
            save(unit, &checked).await?;
        } else {
            incomplete.push(checked);
        }
    }

    // What is left has no row: a folder that came after the listing.
    note_new_folders(unit, source.into_values(), &mut moved).await?;
    if incomplete.is_empty() {
        return Ok(());
    }
    find_live(unit, &mut incomplete, counted, moved).await?;
    // The user may have moved the rest. After every other read, so that a message moved during the
    // check is found too. Opened again, because a connector keeps the folders that it has read.
    let to = hold.destination(&unit.dest).await?;
    let folders = hold.call(|| to.list_folders()).await?;
    let mut all_read = true;
    for folder in folders.iter().filter(|folder| may_hold_moved(folder)) {
        match hold.call(|| entries(&*to, folder, true)).await {
            Err(error) if refuses(&error) => {
                pass_over(&error.code);
                all_read = false;
            }
            there => {
                let there = there?;
                for checked in &mut incomplete {
                    checked.find_in(&there);
                }
            }
        }
    }
    for checked in &incomplete {
        // The drafts are not among the folders above.
        let own = checked.refused.as_ref().filter(|(native, _)| {
            let mut others = folders.iter().filter(|folder| !may_hold_moved(folder));
            others.any(|folder| folder.native == *native)
        });
        if let Some((_, code)) = own {
            pass_over(code);
        }
        // The copy may be in a folder that nobody could read. Then the folder has no number.
        if checked.lost.is_empty() || (all_read && own.is_none()) {
            save(unit, checked).await?;
        }
    }
    Ok(())
}

/// Looks for the copies in their own destination folder.
async fn find_here(
    unit: &Unit<'_>,
    row: &FolderRow,
    merged: &Merged,
    dest: &Folder,
    checked: &mut Checked,
) -> R<()> {
    let there = match unit.hold.call(|| entries(&*unit.to, dest, true)).await {
        // The look for moved mail reads it again.
        Err(error) if refuses(&error) => {
            checked.refused = Some((dest.native.clone(), error.code));
            return Ok(());
        }
        there => there?,
    };
    checked.find_in(&there);
    // To learn the new numbers costs a read of each message in the folder.
    let is_old = |lost: &Lost| {
        let ids = lost.id.as_ref().zip(there.others.iter().next());
        ids.is_some_and(|(id, now)| unit.to.is_renumbered(id, Some(now)))
    };
    if !unit.to.stores_key() && checked.lost.iter().any(is_old) {
        let anew = numbered_anew(unit, row, merged, dest).await?;
        checked.lost.retain(|lost| !anew.contains(&lost.row));
    }
    Ok(())
}

/// The source has something new when one of these folders holds mail that this run did not list.
async fn note_new_folders(
    unit: &Unit<'_>,
    folders: impl Iterator<Item = Folder>,
    moved: &mut HashSet<SourceRef>,
) -> R<()> {
    let hold = unit.hold;
    for folder in folders.filter(|f| f.count != Some(0)) {
        let has_mail = match hold.call(|| live_refs(unit, &folder)).await {
            // Nobody knows, and the next run will say why.
            Err(error) if error.class == ErrorClass::Rejected => true,
            // Its mail may be under another name now.
            live => match live? {
                None => true,
                Some(live) => has_new(unit, &live.iter().collect::<Vec<_>>(), moved).await?,
            },
        };
        if has_mail {
            let mut tx = hold.fenced().await?;
            note_source_changed(unit, &mut tx).await?;
            hold.db(tx.commit()).await?;
        }
    }
    Ok(())
}

/// A message that is gone from its folder is still missing when the source has it in another one. `moved`: what the folders
/// of this claim showed. `counted`: the folders of an earlier claim, which are read again only when they can say more.
/// A draft that is in another folder was sent (`ledger::moved_here`).
async fn find_live(
    unit: &Unit<'_>,
    incomplete: &mut [Checked],
    counted: Vec<(i64, Folder)>,
    mut moved: HashSet<SourceRef>,
) -> R<()> {
    let lost = incomplete.iter_mut().flat_map(|it| &mut it.lost);
    let mut lost: Vec<_> = lost.filter(|row| !row.is_draft).collect();
    let is_unknown = |row: &&mut Lost| !row.is_live && !moved.contains(&row.at);
    if unit.from.caps().ids_survive_moves && lost.iter().any(is_unknown) {
        for (id, folder) in counted {
            match unit.hold.call(|| live_refs(unit, &folder)).await {
                Err(error) if error.class == ErrorClass::Rejected => {
                    unit.leave_out(id, &error.code).await?;
                }
                live => moved.extend(live?.unwrap_or_default()),
            }
        }
    }
    for row in &mut lost {
        row.is_live |= moved.contains(&row.at);
    }
    Ok(())
}

/// The destination does not let us read this one folder. Any other error is about the whole mailbox.
fn refuses(error: &MailError) -> bool {
    use ErrorClass::{Fatal, Gone, Rejected};
    matches!(error.class, Rejected | Gone | Fatal)
}

fn pass_over(code: &ErrorCode) {
    tracing::warn!(%code, "a destination folder is passed over");
}

/// Whether this destination folder is the one that `ensure_folder` gives for the path. A mailbox shows its standard
/// folders under names of its own.
fn is_at(folder: &Folder, path: &FolderPath) -> bool {
    match standard_folder(path) {
        (role, length) if length > 0 && length == path.depth() => folder.role == role,
        _ => folder.path == *path,
    }
}

/// Every message of this source folder that the job may copy, as the source lists it now. `None`: the folder vanished
/// since the list of folders was read.
async fn live_refs(unit: &Unit<'_>, folder: &Folder) -> R<Option<HashSet<SourceRef>>> {
    let window = unit.settings.window;
    let query = ListQuery {
        window,
        attachments: false,
    };
    let mut refs = if window == Window::default() {
        unit.from.list_refs(folder)
    } else {
        // A reference says nothing about its date.
        let items = unit.from.list_messages(folder, query);
        Box::pin(items.filter_map(|item| async move {
            match item {
                Ok(ListItem::Message(meta)) => wanted(&meta, window).then_some(Ok(meta.at)),
                Ok(ListItem::Unreadable { at, .. }) => Some(Ok(at)),
                Err(error) => Some(Err(error)),
            }
        }))
    };
    let mut live = HashSet::new();
    while let Some(at) = refs.next().await {
        match at {
            Ok(at) => _ = live.insert(at),
            Err(error) if error.class == ErrorClass::Gone => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(Some(live))
}

/// The copy took this message for deleted, and the folder still shows it. So it is opened once more. `false`: the source gives
/// it now, and it is left for the next run. `true`: it has failed. Else nobody would hear of it.
async fn fails_again(
    unit: &Unit<'_>,
    folder: &Folder,
    row: i64,
    size: Option<u64>,
    at: &SourceRef,
) -> R<bool> {
    let hold = unit.hold;
    hold.check().await?;
    let _memory = hold.memory(size).await?;
    let mut failures = Failures::default();
    let error = loop {
        let Err(error) = caught(row, unit.from.open(folder, at)).await else {
            return Ok(false);
        };
        if let Err(error) = hold.again(error, &mut failures).await {
            break error;
        }
    };
    let is_its_own = matches!(
        error.class,
        ErrorClass::Gone | ErrorClass::Rejected | ErrorClass::Transient { .. }
    );
    if !is_its_own {
        return Err(error);
    }
    let mut tx = hold.fenced().await?;
    let code = error.code.as_str();
    let failed = sqlx::query_file!("src/sql/not_gone.sql", row, hold.run_no(), code);
    hold.db(failed.execute(&mut *tx)).await?;
    hold.db(tx.commit()).await?;
    crate::metrics::parked();
    Ok(true)
}

/// Whether one of these references is new. `moved` gets the others: this run listed them in another folder.
async fn has_new(unit: &Unit<'_>, refs: &[&SourceRef], moved: &mut HashSet<SourceRef>) -> R<bool> {
    let hold = unit.hold;
    if !unit.from.caps().ids_survive_moves {
        return Ok(!refs.is_empty());
    }
    let mut known = HashSet::new();
    for refs in refs.chunks(CHUNK) {
        let refs: Vec<_> = refs.iter().map(|at| &*at.0).collect();
        let rows =
            sqlx::query_file_scalar!("src/sql/moved_refs.sql", hold.mailbox, &refs as &[&str]);
        known.extend(hold.db(rows.fetch_all(hold.pool())).await?);
    }
    let has_new = known.len() < refs.len();
    moved.extend(known.into_iter().map(SourceRef));
    Ok(has_new)
}

/// The rows of the folder against what the source holds. `now`: the
/// folder, when it is still there. Every copy counts as lost until it is found.
async fn compare(
    unit: &Unit<'_>,
    folder: &FolderRow,
    now: Option<&Folder>,
    since: OffsetDateTime,
    live: &HashSet<SourceRef>,
    moved: &mut HashSet<SourceRef>,
) -> R<Checked> {
    let hold = unit.hold;
    let is_drafts = folder.role == FolderRole::Drafts;
    let here = JsonValue::from(folder.source.segments());
    let (mut known, mut lost, mut gone) = (HashSet::new(), Vec::new(), Vec::new());
    let read = async {
        let mut conn = hold.pool().acquire().await?;
        let mut rows = sqlx::query_file!("src/sql/folder_rows.sql", folder.id).fetch(&mut *conn);
        while let Some(row) = rows.try_next().await? {
            let (is_migrated, is_gone) = (row.status == "Migrated", row.status == "Skipped");
            if !is_migrated && !is_gone && row.status != "Failed" {
                continue;
            }
            let dest_id = row.dest_id.map(DestId);
            let is_draft = is_drafts && row.first_path == here;
            let OpenRow {
                id, key, at, size, ..
            } = open_row!(row);
            if is_gone {
                gone.extend(live.get(&at).map(|at| (id, size, at)));
                continue;
            }
            let is_live = live.get(&at).map(|at| known.insert(at)).is_some();
            if is_migrated {
                lost.push(Lost {
                    row: id,
                    key,
                    id: dest_id,
                    at,
                    is_live,
                    is_draft,
                });
            }
        }
        Ok::<_, sqlx::Error>(())
    };
    hold.db(read).await?;
    for (row, size, at) in gone {
        // A folder that is not there shows no message.
        let Some(folder) = now else { break };
        if !known.contains(at) && fails_again(unit, folder, row, size, at).await? {
            known.insert(at);
        }
    }
    // By reference: equal totals would hide one that came and one that went.
    let new: Vec<_> = live.iter().filter(|at| !known.contains(at)).collect();
    Ok(Checked {
        folder: folder.id,
        since,
        source_count: live.len(),
        has_new: has_new(unit, &new, moved).await?,
        migrated: lost.len(),
        lost,
        refused: None,
    })
}

async fn note_source_changed(unit: &Unit<'_>, tx: &mut sqlx::PgTransaction<'_>) -> R<()> {
    let note = sqlx::query_file!("src/sql/note_source_changed.sql", unit.hold.mailbox);
    unit.hold.db(note.execute(&mut **tx)).await?;
    Ok(())
}

async fn save(unit: &Unit<'_>, checked: &Checked) -> R<()> {
    let hold = unit.hold;
    let number = |count| i32::try_from(count).unwrap_or(i32::MAX);
    // A message that is gone at both ends is not missing.
    let missing = checked.lost.iter().filter(|row| row.is_live).count();
    let mut tx = hold.fenced().await?;
    if checked.has_new {
        note_source_changed(unit, &mut tx).await?;
    }
    let save = sqlx::query_file!(
        "src/sql/save_verify.sql",
        checked.folder,
        number(checked.source_count),
        number(checked.migrated - checked.lost.len()),
        number(missing),
        hold.run_no(),
        checked.since
    );
    hold.db(save.execute(&mut *tx)).await?;
    hold.db(tx.commit()).await
}
