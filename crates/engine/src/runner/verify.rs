//! Step 5: counts what the source and the destination hold now. It reads both live mailboxes and
//! changes neither. A customer deletes the old mailbox because these numbers match.

use std::collections::{HashMap, HashSet};

use emaigrator_core::{
    DestId, ErrorClass, ErrorCode, Folder, FolderPath, IdentityKey, ListItem, ListQuery, MailError,
    MigrationKey, SourceRef, Window, in_scope, standard_folder,
};
use futures_util::{StreamExt, TryStreamExt};
use time::OffsetDateTime;

use super::mailbox::{Entries, Unit, entries, lock, may_hold_moved, wanted};
use crate::ledger::{self, FolderRow};

type R<T> = Result<T, MailError>;

/// A Migrated row whose copy is not found yet. `is_live`: its message is still at the source.
struct Lost {
    key: MigrationKey,
    id: Option<DestId>,
    is_live: bool,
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
    let mut source = hold.call(|| unit.from.list_folders()).await?;
    source.retain(|folder| in_scope(&folder.path, &settings.include, &settings.exclude));
    let source = source.into_iter().filter(|folder| folder.selectable);
    let mut source: HashMap<_, _> = source.map(|f| (f.path.clone(), f)).collect();

    let mut tree = None;
    let mut incomplete = Vec::new();
    for row in unit.folders().await? {
        let now = source.remove(&row.source);
        // The source refused a folder with an error, so nobody can count it.
        if row.verified_run == Some(hold.run_no()) || row.error.is_some() {
            continue;
        }
        lock(&hold.progress).folder = Some(row.source.clone());
        let since = sqlx::query_file_scalar!("src/sql/server_time.sql").fetch_one(hold.pool());
        let since = hold.db(since).await?;
        let live = match now {
            Some(folder) => hold.call(|| live_refs(unit, &folder)).await,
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
        let mut checked = compare(unit, &row, since, &live.unwrap_or_default()).await?;
        checked.has_new |= vanished;
        if !checked.lost.is_empty() {
            let mut dest = dests.get(&row.id);
            if dest.is_none() {
                // `ensure_folder` would make a folder again that the user has renamed.
                if tree.is_none() {
                    tree = Some(hold.call(|| unit.to.list_folders()).await?);
                }
                let mut all = tree.iter().flatten();
                dest = all.find(|folder| folder.selectable && is_at(folder, &row.dest));
            }
            if let Some(dest) = dest {
                match hold.call(|| entries(&*unit.to, dest, true)).await {
                    // The look for moved mail reads it again.
                    Err(error) if refuses(&error) => {
                        checked.refused = Some((dest.native.clone(), error.code));
                    }
                    there => checked.find_in(&there?),
                }
            }
        }
        if checked.lost.is_empty() {
            save(unit, &checked).await?;
        } else {
            incomplete.push(checked);
        }
    }

    // What is left has no row: a folder that came after the listing.
    for folder in source.into_values().filter(|f| f.count != Some(0)) {
        let has_mail = match hold.call(|| live_refs(unit, &folder)).await {
            // Nobody knows, and the next run will say why.
            Err(error) if error.class == ErrorClass::Rejected => true,
            // Its mail may be under another name now.
            live => live?.is_none_or(|live| !live.is_empty()),
        };
        if has_mail {
            let mut tx = hold.fenced().await?;
            note_source_changed(unit, &mut tx).await?;
            hold.db(tx.commit()).await?;
        }
    }

    if incomplete.is_empty() {
        return Ok(());
    }
    // The user may have moved the rest. After every other read, so that a message moved during the
    // check is found too. Opened again, because a connector keeps the folders that it has read.
    let connectors = &hold.engine.connectors;
    let to = hold.call(|| connectors.destination(&unit.dest)).await?;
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

/// The rows of the folder against what the source holds. Every copy counts as lost until it is found.
async fn compare(
    unit: &Unit<'_>,
    folder: &FolderRow,
    since: OffsetDateTime,
    live: &HashSet<SourceRef>,
) -> R<Checked> {
    let hold = unit.hold;
    let (mut known, mut lost) = (HashSet::new(), Vec::new());
    let read = async {
        let mut conn = hold.pool().acquire().await?;
        let mut rows = sqlx::query_file!("src/sql/folder_rows.sql", folder.id).fetch(&mut *conn);
        while let Some(row) = rows.try_next().await? {
            let is_migrated = row.status == "Migrated";
            if !is_migrated && row.status != "Failed" {
                continue;
            }
            let at = live.get(&SourceRef(row.source_ref));
            known.extend(at);
            if is_migrated {
                let identity = IdentityKey::stored(row.identity_key);
                let occurrence = ledger::occurrence(row.occurrence)?;
                lost.push(Lost {
                    key: MigrationKey::new(&identity, &folder.source, occurrence),
                    id: row.dest_id.map(DestId),
                    is_live: at.is_some(),
                });
            }
        }
        Ok::<_, sqlx::Error>(())
    };
    hold.db(read).await?;
    Ok(Checked {
        folder: folder.id,
        since,
        source_count: live.len(),
        // By reference: equal totals would hide one that came and one that went.
        has_new: known.len() < live.len(),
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
