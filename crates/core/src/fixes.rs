//! The name of every folder at the destination.

use std::{cmp::Reverse, collections::HashMap};

use crate::{
    Folder, FolderPath, Issue, IssueType, Limits, ProviderId,
    RemediationAction::{self, FlattenFolder, MergeFolder, RenameFolder, SanitizeFolderName},
    destination_limits, lower,
    preflight::number,
    standard_folder,
};

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FolderFix {
    pub source: FolderPath,
    pub action: RemediationAction,
    pub new_name: Option<String>,
}

/// Rename, then flatten, then sanitize, then check every limit and every collision again.
/// A folder that was not in the plan gets the recommended action (ruling R-9).
/// `Err`: nothing may be written.
pub fn resolve_destinations(
    to: ProviderId,
    folders: &[Folder],
    fixes: &[FolderFix],
) -> Result<Vec<(FolderPath, FolderPath)>, Vec<Issue>> {
    resolve_with(&destination_limits(to), folders, fixes)
}

/// One folder on its way to its new path.
struct Move<'a> {
    source: &'a FolderPath,
    path: FolderPath,
    /// Has a fix of its own.
    fixed: bool,
    /// The deepest level that a rename changed: its own name or that of a parent.
    renamed: Option<usize>,
    /// May share its name. A folder that moves with a renamed parent takes over the parent's answer.
    merge: bool,
    /// Goes into the standard folder when its first name is reserved.
    keeps_reserved: bool,
}
impl Move<'_> {
    /// Moved by a rename, and nobody said that it may share its name.
    fn needs_own_name(&self) -> bool {
        self.renamed.is_some() && !self.merge
    }
    fn has_new_name(&self) -> bool {
        self.renamed
            .is_some_and(|level| level + 1 == self.source.depth())
    }
}

fn resolve_with(
    limits: &Limits,
    folders: &[Folder],
    fixes: &[FolderFix],
) -> Result<Vec<(FolderPath, FolderPath)>, Vec<Issue>> {
    let mut by_source: HashMap<&[String], Vec<&FolderFix>> = HashMap::new();
    for fix in fixes {
        // Any other action is about messages and says nothing about the name.
        if let RenameFolder | FlattenFolder | SanitizeFolderName | MergeFolder = fix.action {
            let own = by_source.entry(fix.source.segments()).or_default();
            own.push(fix);
        }
    }
    let sources: Vec<_> = folders.iter().map(|folder| &folder.path).collect();
    let planned = planned_owners(limits, &sources);

    let (moves, sound): (Vec<_>, Vec<_>) = sources
        .iter()
        .enumerate()
        .map(|(index, source)| move_folder(source, &by_source, planned[index] != index, limits))
        .unzip();
    let results = moves
        .iter()
        .zip(sound)
        .map(|(to, sound)| (to.source, &to.path, to.keeps_reserved && sound));
    let mut issues = folder_issues(results, limits);
    for (index, owner) in collisions(&moves, &planned) {
        issues[index].push(collision(moves[index].source, moves[owner].source));
    }

    let mut issues: Vec<_> = issues.into_iter().flatten().collect();
    if issues.is_empty() {
        Ok(moves
            .into_iter()
            .map(|to| (to.source.clone(), to.path))
            .collect())
    } else {
        number(&mut issues);
        Err(issues)
    }
}

/// `false`: the path cannot be sanitized, so it still has a fault.
fn move_folder<'a>(
    source: &'a FolderPath,
    fixes: &HashMap<&[String], Vec<&FolderFix>>,
    collides: bool,
    limits: &Limits,
) -> (Move<'a>, bool) {
    let own = fixes.get(source.segments());
    let merges = |here: &Vec<&FolderFix>| here.iter().any(|fix| fix.action == MergeFolder);
    let own_merge = own.is_some_and(merges);
    let mut to = Move {
        source,
        path: source.clone(),
        fixed: own.is_some(),
        renamed: None,
        merge: false,
        keeps_reserved: own_merge,
    };
    // Merge beside a new name. On the first level the folder joins the one with that name. Further down
    // the merge can only be about the reserved name above.
    let (mut joins, mut stays) = (false, false);
    for (level, name) in to.path.0.iter_mut().enumerate() {
        let Some(here) = fixes.get(&source.segments()[..=level]) else {
            continue;
        };
        if let Some(new_name) = here
            .iter()
            .find(|fix| fix.action == RenameFolder)
            .and_then(|fix| fix.new_name.as_ref())
        {
            new_name.trim().clone_into(name);
            to.renamed = Some(level);
            if merges(here) {
                joins |= level == 0;
                stays |= level > 0;
            }
        }
    }
    // Without a collision in the plan, the folder's own merge is about the reserved name too.
    to.merge = own_merge && collides && !to.has_new_name() || joins;
    to.keeps_reserved |= joins || stays;
    let actions = own.map_or_else(
        || recommended(&to.path, limits, to.keeps_reserved),
        |own| own.iter().map(|fix| fix.action).collect(),
    );
    // shortcut: a folder with a bad character, a reserved name and a collision goes to the `_` name,
    // until FolderFix says which issue was answered.
    let keep_reserved = stays || to.keeps_reserved && !collides;
    let sound = apply(&mut to.path, &actions, limits, keep_reserved);
    (to, sound)
}

/// Each folder that may not share its name, with the owner of the name. `planned`: the owners in the plan.
fn collisions(moves: &[Move<'_>], planned: &[usize]) -> Vec<(usize, usize)> {
    let owners = owners(moves.iter().map(|to| (to.source, &to.path)));
    let strict = |to: &Move<'_>| to.fixed && !to.merge;
    let mut strict_here = vec![0_usize; moves.len()];
    for (to, &owner) in moves.iter().zip(&owners) {
        strict_here[owner] += usize::from(strict(to));
    }
    let mut found = Vec::new();
    for (index, (to, owner)) in moves.iter().zip(owners).enumerate() {
        let other = &moves[owner];
        let exists = other.path == *other.source;
        // A new name of its own is another pair than the one in the plan.
        let reported =
            planned[index] == planned[owner] && !to.has_new_name() && !other.has_new_name();
        let refused = (strict(to) && strict_here[owner] > 1)
            || (to.needs_own_name() && (exists || !reported))
            || (other.needs_own_name() && !to.merge && !reported);
        if index != owner && refused {
            found.push((index, owner));
        }
    }
    found
}

/// For each folder the one that owns its new name: the first whose path did not change, else the first.
fn owners<'a>(moves: impl Iterator<Item = (&'a FolderPath, &'a FolderPath)>) -> Vec<usize> {
    let moves: Vec<_> = moves
        .map(|(source, to)| {
            let (role, named) = standard_folder(to);
            let rest = to.segments()[named..].iter();
            let rest: Vec<_> = rest.map(|name| lower(name)).collect();
            ((role, rest), source == to)
        })
        .collect();
    let mut owner = HashMap::new();
    for wanted in [true, false] {
        for (index, (key, unchanged)) in moves.iter().enumerate() {
            if *unchanged == wanted {
                owner.entry(key).or_insert(index);
            }
        }
    }
    moves.iter().map(|(key, _)| owner[key]).collect()
}

/// The owners after all recommended actions. A folder that another one owns is a collision in the plan.
pub(crate) fn planned_owners(limits: &Limits, sources: &[&FolderPath]) -> Vec<usize> {
    let planned: Vec<_> = sources
        .iter()
        .map(|&source| {
            let mut path = source.clone();
            let actions = recommended(source, limits, false);
            if !apply(&mut path, &actions, limits, false) {
                // No room below a parent. The parent gets a shorter name, so these names stay whole.
                path = clean(&path, limits, false);
            }
            path
        })
        .collect();
    owners(sources.iter().copied().zip(&planned))
}

pub(crate) fn collision(path: &FolderPath, owner: &FolderPath) -> Issue {
    let text = format!("This folder and \"{owner}\" would become one folder.");
    let options = &[MergeFolder, RenameFolder];
    Issue::new(IssueType::FolderCollision, path, options, text)
}

/// Everything the destination refuses, for each folder: its source, its present or new path, and whether
/// a reserved name is wanted. When the parents leave no room, the issue stands at the parents to rename.
pub(crate) fn folder_issues<'a>(
    folders: impl Iterator<Item = (&'a FolderPath, &'a FolderPath, bool)>,
    limits: &Limits,
) -> Vec<Vec<Issue>> {
    let folders: Vec<_> = folders.collect();
    let mut issues: Vec<_> = folders
        .iter()
        .map(|&(source, path, merge)| own_issues(source, path, limits, merge))
        .collect();
    let mut crowded = Vec::new();
    for (index, &(source, path, _)) in folders.iter().enumerate() {
        let hopeless = |issue: &Issue| {
            issue.issue_type == IssueType::FolderPathTooLong && issue.options == [RenameFolder]
        };
        let Some(at) = issues[index].iter().position(hopeless) else {
            continue;
        };
        let levels = crowded_parents(path, limits);
        if !levels.is_empty() {
            issues[index].remove(at);
        }
        for level in levels {
            crowded.push((index, &source.segments()[..=level]));
        }
    }
    if crowded.is_empty() {
        return issues;
    }
    let mut places: HashMap<_, _> = folders
        .iter()
        .enumerate()
        .map(|(index, (source, ..))| (source.segments(), index))
        .collect();
    for (child, parent) in crowded {
        // A parent that is not in the list has its issue at the place of its first child.
        let issues = &mut issues[*places.entry(parent).or_insert(child)];
        let text = format!(
            "The folders below have no room: the destination allows {} characters for a path. \
             Give this folder a shorter name.",
            limits.max_path.unwrap_or_default()
        );
        let parent = FolderPath(parent.to_vec());
        let issue = Issue::new(IssueType::FolderPathTooLong, &parent, &[RenameFolder], text);
        issues.retain(|own| own.issue_type != issue.issue_type || own.path != parent);
        let before = |own: &Issue| {
            matches!(
                own.issue_type,
                IssueType::FolderTooDeep
                    | IssueType::IllegalFolderName
                    | IssueType::FolderPathTooLong
            )
        };
        issues.insert(issues.partition_point(before), issue);
    }
    issues
}

/// `path` with the shortest last name. A reserved name counts without `_`, because merge is an answer too.
fn shortest(path: &FolderPath, limits: &Limits) -> FolderPath {
    let mut path = path.clone();
    if let Some(name) = path.0.last_mut() {
        "q".clone_into(name);
    }
    clean(
        &flatten(path, limits.max_depth.unwrap_or(usize::MAX)),
        limits,
        true,
    )
}

/// The levels of the parents to rename when no last name makes `path` fit: the longest name, the nearest on
/// a tie, then the next longest, until the path fits with these names as one character.
/// Empty: there is room, or every parent has one character already and no answer can help.
fn crowded_parents(path: &FolderPath, limits: &Limits) -> Vec<usize> {
    let path = shortest(path, limits);
    let max = limits.max_path.unwrap_or(usize::MAX);
    let mut over = limits.path_length(&path).saturating_sub(max);
    let parents = path.segments().split_last().map_or(&[][..], |(_, up)| up);
    let mut parents: Vec<_> = parents
        .iter()
        .map(|name| name.encode_utf16().count())
        .enumerate()
        .filter(|&(_, length)| length > 1)
        .collect();
    parents.sort_by_key(|&(level, length)| Reverse((length, level)));
    let mut levels = Vec::new();
    for (level, length) in parents {
        if over == 0 {
            break;
        }
        over = over.saturating_sub(length - 1);
        levels.push(level);
    }
    levels
}

/// The issues of one folder, without a look at its parents.
fn own_issues(source: &FolderPath, path: &FolderPath, limits: &Limits, merge: bool) -> Vec<Issue> {
    let mut issues = Vec::new();
    let mut add = |issue_type, options: &[RemediationAction], text| {
        issues.push(Issue::new(issue_type, source, options, text));
    };

    let depth = path.depth();
    if let Some(max) = limits.max_depth
        && depth > max
    {
        let text = format!("Folder depth {depth} exceeds destination maximum of {max}.");
        add(IssueType::FolderTooDeep, &[FlattenFolder], text);
    }

    let faulty = |name: &String| is_faulty(name, limits);
    let illegal = path.segments().iter().any(faulty);
    if illegal {
        let mut names = path.segments().iter();
        let text = if names.any(|name| name.contains(limits.illegal)) {
            "Folder name contains characters the destination does not allow."
        } else {
            "Folder name is empty."
        };
        // A rename changes the last name only.
        let parents = &path.segments()[..depth - 1];
        let options: &[_] = if parents.iter().any(faulty) {
            &[SanitizeFolderName]
        } else {
            &[SanitizeFolderName, RenameFolder]
        };
        add(IssueType::IllegalFolderName, options, text.to_owned());
    }

    let reserved = !merge && limits.is_reserved(path);
    if let Some(max) = limits.max_path {
        let mut length = limits.path_length(path);
        let flat = flatten(path.clone(), limits.max_depth.unwrap_or(usize::MAX));
        let cut_helps = sanitize(&flat, limits, merge).is_some();
        // A path that fits is a fault too when its other faults can only be repaired with more room.
        if length > max || ((illegal || reserved) && !cut_helps) {
            if length <= max {
                length = limits.path_length(&clean(&flat, limits, merge));
            }
            let text = format!("Folder path length {length} exceeds destination maximum of {max}.");
            let rename_helps = limits.path_length(&shortest(path, limits)) <= max;
            let options: &[_] = match (cut_helps, rename_helps) {
                (true, true) => &[SanitizeFolderName, RenameFolder],
                (true, false) => &[SanitizeFolderName],
                (false, _) => &[RenameFolder],
            };
            add(IssueType::FolderPathTooLong, options, text);
        }
    }

    if reserved {
        let name = path.segments().first().map_or("", |first| first.trim());
        let text = format!("The destination uses the name \"{name}\" for itself.");
        let options: &[_] = if source.depth() == 1 {
            &[SanitizeFolderName, MergeFolder, RenameFolder]
        } else {
            &[SanitizeFolderName, MergeFolder]
        };
        add(IssueType::ReservedFolderName, options, text);
    }
    issues
}

fn recommended(path: &FolderPath, limits: &Limits, merge: bool) -> Vec<RemediationAction> {
    let issues = own_issues(path, path, limits, merge);
    issues
        .iter()
        .map(|issue| issue.recommended_action)
        .collect()
}

/// Flatten, then sanitize. `false`: sanitize has no result, and the path keeps its faults.
fn apply(
    path: &mut FolderPath,
    actions: &[RemediationAction],
    limits: &Limits,
    keep_reserved: bool,
) -> bool {
    if let Some(max) = limits.max_depth
        && actions.contains(&FlattenFolder)
    {
        *path = flatten(std::mem::take(path), max);
    }
    if !actions.contains(&SanitizeFolderName) {
        return true;
    }
    let sanitized = sanitize(path, limits, keep_reserved);
    let sound = sanitized.is_some();
    if let Some(sanitized) = sanitized {
        *path = sanitized;
    }
    sound
}

/// Joins everything below level `max - 1` into one name.
fn flatten(mut path: FolderPath, max: usize) -> FolderPath {
    if path.depth() > max {
        let rest = path.0.split_off(max.saturating_sub(1));
        path.0.push(rest.join("-"));
    }
    path
}

/// `clean`, then a cut of the last name. `None`: it does not fit, or the cut made a reserved name.
/// Known limit: two long names below a shortened parent can be cut to one name, which ends in `Err`.
fn sanitize(path: &FolderPath, limits: &Limits, keep_reserved: bool) -> Option<FolderPath> {
    let mut path = clean(path, limits, keep_reserved);
    let wanted = limits.is_reserved(&path);
    if let Some(max) = limits.max_path {
        let mut over = limits.path_length(&path).saturating_sub(max);
        if over > 0 {
            let name = path.0.last_mut()?;
            while over > 0 {
                over = over.saturating_sub(name.pop()?.len_utf16());
            }
            name.truncate(name.trim_end().len());
            if name.is_empty() {
                return None;
            }
        }
    }
    (wanted || !limits.is_reserved(&path)).then_some(path)
}

fn is_faulty(name: &str, limits: &Limits) -> bool {
    name.trim().is_empty() || name.contains(limits.illegal)
}

/// Repairs every name with a fault and cuts nothing. Another name keeps its blanks, or a folder would
/// leave its parent.
fn clean(path: &FolderPath, limits: &Limits, keep_reserved: bool) -> FolderPath {
    let mut path = FolderPath(
        path.segments()
            .iter()
            .map(|name| match name.replace(limits.illegal, "_").trim() {
                _ if !is_faulty(name, limits) => name.clone(),
                "" => "_".to_owned(),
                repaired => repaired.to_owned(),
            })
            .collect(),
    );
    if !keep_reserved
        && limits.is_reserved(&path)
        && let Some(first) = path.0.first_mut()
    {
        *first = format!("{}_", first.trim());
    }
    path
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use uuid::Uuid;

    use super::{FolderFix, flatten, resolve_destinations, resolve_with, sanitize};
    use crate::{
        Folder, FolderPath, FolderRole, Issue, IssueType, Limits, Plan, ProviderId,
        RemediationAction::{
            self, FlattenFolder, MergeFolder, RenameFolder, SanitizeFolderName, SkipMessage,
        },
        ScannedFolder, ScannedMailbox, Severity, analyze, destination_limits,
        preflight::analyze_with,
    };

    /// Test paths are written with `/` between segments.
    fn path(text: &str) -> FolderPath {
        FolderPath(text.split('/').map(str::to_owned).collect())
    }

    fn folder(path: FolderPath) -> Folder {
        Folder {
            native: path.to_string(),
            path,
            role: FolderRole::None,
            selectable: true,
            hidden: false,
            count: None,
        }
    }

    fn folders(names: &[&str]) -> Vec<Folder> {
        names.iter().map(|name| folder(path(name))).collect()
    }

    fn scanned(name: &str, messages: u64, bytes: u64) -> ScannedFolder {
        ScannedFolder {
            folder: folder(path(name)),
            messages,
            bytes,
            too_large: 0,
            large: 0,
        }
    }

    fn mailbox(id: u128, folders: Vec<ScannedFolder>) -> ScannedMailbox {
        ScannedMailbox {
            mailbox_id: Uuid::from_u128(id),
            caps_missing: BTreeSet::new(),
            scope_missing: BTreeSet::new(),
            folders,
        }
    }

    fn named(names: &[&str]) -> ScannedMailbox {
        mailbox(1, names.iter().map(|name| scanned(name, 0, 0)).collect())
    }

    fn fix(source: &str, action: RemediationAction) -> FolderFix {
        FolderFix {
            source: path(source),
            action,
            new_name: None,
        }
    }

    fn rename(source: &str, new_name: &str) -> FolderFix {
        FolderFix {
            new_name: Some(new_name.to_owned()),
            ..fix(source, RenameFolder)
        }
    }

    fn graph() -> Limits {
        destination_limits(ProviderId::Graph)
    }

    /// Microsoft 365 with a depth of 3 and a path length of 10.
    fn small() -> Limits {
        Limits {
            max_depth: Some(3),
            max_path: Some(10),
            ..graph()
        }
    }

    fn types(issues: &[Issue]) -> Vec<IssueType> {
        issues.iter().map(|issue| issue.issue_type).collect()
    }

    /// The new paths in the order of the folders, or the types of the issues.
    fn resolved(
        limits: &Limits,
        names: &[&str],
        fixes: &[FolderFix],
    ) -> Result<Vec<String>, Vec<IssueType>> {
        let folders = folders(names);
        match resolve_with(limits, &folders, fixes) {
            Ok(moves) => {
                assert!(
                    moves
                        .iter()
                        .map(|(from, _)| from)
                        .eq(folders.iter().map(|folder| &folder.path))
                );
                Ok(moves.iter().map(|(_, to)| to.to_string()).collect())
            }
            Err(issues) => {
                assert!(issues.iter().all(|issue| issue.mailbox_id.is_nil()));
                Err(types(&issues))
            }
        }
    }

    fn paths(names: &[&str]) -> Vec<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    #[test]
    fn g19_a_rename_changes_the_folder_and_all_below_it() {
        assert_eq!(
            resolved(&graph(), &["A", "A/Sub"], &[rename("A", "B")]),
            Ok(paths(&["B", "B/Sub"]))
        );
    }

    #[test]
    fn g39_sizes_and_reserved_names_are_issues() {
        let archive = ScannedFolder {
            too_large: 1,
            large: 1,
            ..scanned("Archive", 2, 0)
        };
        let plan = analyze(ProviderId::Graph, &[mailbox(1, vec![archive])]);
        assert_eq!(
            types(&plan.issues),
            [
                IssueType::ReservedFolderName,
                IssueType::MessageTooLarge,
                IssueType::MessageLarge
            ]
        );
    }

    #[test]
    fn f5_large_and_oversize_mail_is_counted_before_the_run() {
        let limits = graph();
        assert_eq!(limits.size_issue(35_000_000), None);
        assert_eq!(limits.size_issue(36_000_000), Some(IssueType::MessageLarge));
        assert_eq!(
            limits.size_issue(157_286_400),
            Some(IssueType::MessageLarge)
        );
        assert_eq!(
            limits.size_issue(157_286_401),
            Some(IssueType::MessageTooLarge)
        );
        let imap = destination_limits(ProviderId::Imap);
        for bytes in [0, 35_000_001, 157_286_401, u64::MAX] {
            assert_eq!(imap.size_issue(bytes), None);
        }
    }

    #[test]
    fn core_new_6_only_the_first_segment_is_reserved() {
        assert_eq!(
            resolved(
                &graph(),
                &["Projects/Archive", "Archive", "Archive/2020"],
                &[]
            ),
            Ok(paths(&["Projects/Archive", "Archive_", "Archive_/2020"]))
        );
    }

    #[test]
    fn core_new_7_two_folders_that_become_one_are_an_issue() {
        let plan = analyze(ProviderId::Graph, &[named(&["a:b", "a?b"])]);
        assert_eq!(plan.issues.len(), 3);
        assert_eq!(
            plan.issues[2],
            Issue {
                id: "i3".to_owned(),
                issue_type: IssueType::FolderCollision,
                severity: Severity::Warning,
                mailbox_id: Uuid::from_u128(1),
                path: path("a?b"),
                count: None,
                recommended_action: MergeFolder,
                options: vec![MergeFolder, RenameFolder],
                description: "This folder and \"a:b\" would become one folder.".to_owned(),
            }
        );
        let both = [
            fix("a:b", SanitizeFolderName),
            fix("a?b", SanitizeFolderName),
        ];
        assert_eq!(
            resolved(&graph(), &["a:b", "a?b"], &both),
            Err(vec![IssueType::FolderCollision])
        );
    }

    #[test]
    fn the_plan_holds_every_name_where_a_folder_may_get_a_new_one() {
        let mut asked = named(&["Projects", "a:b", "Shared"]);
        asked.folders[2].folder.selectable = false;
        // Its only question is about the size of messages.
        let mut large = mailbox(2, vec![scanned("Inbox", 1, 0)]);
        large.folders[0].too_large = 1;
        let plan = analyze(ProviderId::Graph, &[asked, large]);
        let all = ["Projects", "a:b", "Shared"].map(path).to_vec();
        assert_eq!(plan.folders, [(Uuid::from_u128(1), all)].into());

        let mut json = serde_json::to_value(&plan).unwrap();
        assert_eq!(serde_json::from_value::<Plan>(json.clone()).unwrap(), plan);
        // A plan that was stored before the field existed.
        json.as_object_mut().unwrap().remove("folders");
        assert!(
            serde_json::from_value::<Plan>(json)
                .unwrap()
                .folders
                .is_empty()
        );
    }

    #[test]
    fn core_new_9_a_cut_never_breaks_a_name() {
        let none: &[&str] = &[];
        for (from, max_path, reserved, to) in [
            ("AAAA/BBBBBBBBBB", 8, none, Some("AAAA/BBB")),
            ("AAAAAAAAAA/BB", 5, none, None),
            ("AA/B CCC", 5, none, Some("AA/B")),
            ("InboxXYZ", 5, &["Inbox"], None),
            ("ab😀", 3, none, Some("ab")),
            ("AAAAAA/ ", 3, none, None),
            ("inbox/Sub", 99, &["Inbox"], Some("inbox_/Sub")),
            (" Archive ", 99, &["Archive"], Some("Archive_")),
            ("a:b?c", 99, none, Some("a_b_c")),
            (" A* ", 99, none, Some("A_")),
            ("A:B/C*D", 99, none, Some("A_B/C_D")),
        ] {
            let limits = Limits {
                max_path: Some(max_path),
                reserved,
                ..graph()
            };
            assert_eq!(
                sanitize(&path(from), &limits, false),
                to.map(path),
                "{from:?}"
            );
        }
        for (from, max, to) in [
            ("A/B/C/D/E", 3, "A/B/C-D-E"),
            ("A/B/C/D/E", 1, "A-B-C-D-E"),
            ("A/B", 3, "A/B"),
        ] {
            assert_eq!(flatten(path(from), max), path(to));
        }
    }

    #[test]
    fn core_new_10_the_estimate_adds_up_the_mailboxes() {
        let mut one = mailbox(1, vec![scanned("Inbox", 100, 0), scanned("Sent", 50, 0)]);
        // Holds folders and no mail. The run makes it too, but it is no folder of mail.
        one.folders.push(scanned("Shared", 0, 0));
        one.folders[2].folder.selectable = false;
        let two = mailbox(2, vec![scanned("Inbox", 650, 48_750_000)]);
        let estimate = analyze(ProviderId::Graph, &[one, two]).estimate;
        assert_eq!(estimate.mailbox_count, 2);
        assert_eq!(estimate.folder_count, 3);
        assert_eq!(estimate.message_count, 800);
        assert_eq!(estimate.total_bytes, 48_750_000);
        assert_eq!(estimate.estimated_duration_seconds, 145);
    }

    #[test]
    fn wrk_new_15_a_fix_below_the_inbox_keeps_the_inbox() {
        assert_eq!(
            resolved(
                &graph(),
                &["INBOX", "INBOX/a:b"],
                &[fix("INBOX/a:b", SanitizeFolderName)]
            ),
            Ok(paths(&["INBOX", "INBOX/a_b"]))
        );
    }

    #[test]
    fn graph_new_11_a_standard_folder_is_a_target_not_a_clash() {
        let names = [
            "Inbox",
            "Sent Items",
            "Drafts",
            "Deleted Items",
            "Junk Email",
        ];
        assert_eq!(analyze(ProviderId::Graph, &[named(&names)]).issues, []);
        assert_eq!(resolved(&graph(), &names, &[]), Ok(paths(&names)));
    }

    #[test]
    fn mail_new_15_the_inbox_keeps_its_name_at_every_destination() {
        for (to, bad) in [
            (ProviderId::Imap, "a\tb"),
            (ProviderId::Gmail, "a/b"),
            (ProviderId::Graph, "a:b"),
        ] {
            let source = FolderPath(vec!["INBOX".to_owned(), bad.to_owned()]);
            let sanitized = FolderFix {
                source: source.clone(),
                action: SanitizeFolderName,
                new_name: None,
            };
            for fixes in [vec![], vec![sanitized]] {
                assert_eq!(
                    resolve_destinations(to, &[folder(source.clone())], &fixes),
                    Ok(vec![(source.clone(), path("INBOX/a_b"))])
                );
            }
        }
    }

    #[test]
    fn ops_new_6_a_message_over_the_limit_is_a_blocker() {
        let inbox = ScannedFolder {
            too_large: 1,
            ..scanned("Inbox", 1, 0)
        };
        let issues = analyze(ProviderId::Graph, &[mailbox(1, vec![inbox])]).issues;
        assert_eq!(types(&issues), [IssueType::MessageTooLarge]);
        assert_eq!(issues[0].severity, Severity::Blocker);
        assert_eq!(issues[0].count, Some(1));
        assert_eq!(issues[0].options, [SkipMessage]);
    }

    #[test]
    fn fix_vectors() {
        let depth_2 = Limits {
            max_depth: Some(2),
            ..graph()
        };
        let deep = "A/B:C/D";
        let clean = fix(deep, SanitizeFolderName);
        assert_eq!(
            resolved(
                &depth_2,
                &[deep],
                &[clean.clone(), fix(deep, FlattenFolder)]
            ),
            Ok(paths(&["A/B_C-D"]))
        );
        assert_eq!(
            resolved(&depth_2, &[deep], &[clean]),
            Err(vec![IssueType::FolderTooDeep])
        );

        let first = fix("a:b", SanitizeFolderName);
        let second = fix("a?b", SanitizeFolderName);
        let subfolders = ["X", "X/Sub", "Y/Sub"];
        for (names, fixes, expected) in [
            (
                &["Archive"][..],
                vec![fix("Archive", MergeFolder)],
                Ok(paths(&["Archive"])),
            ),
            (
                &["a:b", "a?b"],
                vec![first.clone(), second, fix("a?b", MergeFolder)],
                Ok(paths(&["a_b", "a_b"])),
            ),
            (&["a:b", "a?b"], vec![first], Ok(paths(&["a_b", "a_b"]))),
            (&["Foo", "foo"], vec![], Ok(paths(&["Foo", "foo"]))),
            (
                &["X", "Inbox"],
                vec![rename("X", "Inbox")],
                Err(vec![IssueType::FolderCollision]),
            ),
            (
                &["X"],
                vec![rename("X", "a:b")],
                Err(vec![IssueType::IllegalFolderName]),
            ),
            (
                &["a:b", "q"],
                vec![rename("a:b", "q ")],
                Err(vec![IssueType::FolderCollision]),
            ),
            (&[" "], vec![], Ok(paths(&["_"]))),
            (
                &["Clients ", "Clients /a:b"],
                vec![],
                Ok(paths(&["Clients ", "Clients /a_b"])),
            ),
            // Merge answers the reserved name, sanitize the character.
            (
                &["Archive/a:b"],
                vec![
                    fix("Archive/a:b", SanitizeFolderName),
                    fix("Archive/a:b", MergeFolder),
                ],
                Ok(paths(&["Archive/a_b"])),
            ),
            // Merge answers the collision, sanitize the reserved name.
            (
                &["Archive", "Archive_"],
                vec![
                    fix("Archive", SanitizeFolderName),
                    fix("Archive", MergeFolder),
                ],
                Ok(paths(&["Archive_", "Archive_"])),
            ),
            (
                &subfolders,
                vec![rename("X", "Y")],
                Err(vec![IssueType::FolderCollision]),
            ),
            (
                &subfolders,
                vec![rename("X", "Y"), fix("X", MergeFolder)],
                Ok(paths(&["Y", "Y/Sub", "Y/Sub"])),
            ),
            (
                &["X", "X/Sub"],
                vec![rename("X", "Archive"), fix("X", MergeFolder)],
                Ok(paths(&["Archive", "Archive/Sub"])),
            ),
            // An answer about messages says nothing about the name.
            (
                &["Archive"],
                vec![fix("Archive", SkipMessage)],
                Ok(paths(&["Archive_"])),
            ),
        ] {
            assert_eq!(resolved(&graph(), names, &fixes), expected, "{names:?}");
        }

        let issues = resolve_with(&graph(), &folders(&subfolders), &[rename("X", "Y")]);
        assert_eq!(issues.unwrap_err()[0].path, path("X/Sub"));
    }

    /// Type, folder and options of every issue in the plan.
    fn planned(to: ProviderId, names: &[&str]) -> Vec<(IssueType, String, Vec<RemediationAction>)> {
        let issues = analyze(to, &[named(names)]).issues;
        issues
            .into_iter()
            .map(|issue| (issue.issue_type, issue.path.to_string(), issue.options))
            .collect()
    }

    #[test]
    fn two_names_of_one_standard_folder_are_a_collision() {
        let collision = |name: &str| {
            let options = vec![MergeFolder, RenameFolder];
            (IssueType::FolderCollision, name.to_owned(), options)
        };
        let names = ["Sent", "Sent Items", "Trash", "Deleted Items"];
        assert_eq!(
            planned(ProviderId::Graph, &names),
            [collision("Sent Items"), collision("Deleted Items")]
        );
        assert_eq!(resolved(&graph(), &names, &[]), Ok(paths(&names)));
        assert_eq!(
            resolved(
                &graph(),
                &["Projects", "Sent Items"],
                &[rename("Projects", "Sent")]
            ),
            Err(vec![IssueType::FolderCollision])
        );
        assert_eq!(
            planned(ProviderId::Graph, &["[Gmail]/Sent Mail", "Sent"]),
            [collision("Sent")]
        );
        assert_eq!(
            planned(ProviderId::Graph, &["Projects/Sent", "Projects/Sent Items"]),
            []
        );
        // Gmail has no such folders of its own, so these are ordinary ones.
        let names = ["[Gmail]/Archive", "[Gmail]/Archivio", "[Gmail]/Outbox"];
        assert_eq!(planned(ProviderId::Graph, &names), []);
        assert_eq!(resolved(&graph(), &names, &[]), Ok(paths(&names)));
        assert_eq!(
            planned(ProviderId::Graph, &["Archivio"]),
            [(
                IssueType::ReservedFolderName,
                "Archivio".to_owned(),
                vec![SanitizeFolderName, MergeFolder, RenameFolder]
            )]
        );
    }

    /// One shorter name is not enough here, two are.
    fn two_long_parents_get_an_issue_each() {
        let mut names = vec!["a".repeat(100)];
        for (letter, length) in [("b", 90), ("d", 80), ("e", 70), ("c", 1)] {
            names.push(format!(
                "{}/{}",
                names[names.len() - 1],
                letter.repeat(length)
            ));
        }
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        let issue = |name: &str, options: &[RemediationAction]| {
            let options = options.to_vec();
            (IssueType::FolderPathTooLong, name.to_owned(), options)
        };
        let both = [
            issue(names[0], &[RenameFolder]),
            issue(names[1], &[RenameFolder]),
        ];
        assert_eq!(planned(ProviderId::Gmail, &names[4..]), both);
        // The third one is too long itself, and a cut repairs that.
        let cut = issue(names[2], &[SanitizeFolderName, RenameFolder]);
        let [first, second] = both;
        assert_eq!(planned(ProviderId::Gmail, &names), [first, second, cut]);

        let fixes = [
            rename(names[0], "A"),
            rename(names[1], "B"),
            fix(names[2], SanitizeFolderName),
        ];
        let (d, e) = ("d".repeat(80), "e".repeat(70));
        assert_eq!(
            resolved(&destination_limits(ProviderId::Gmail), &names, &fixes),
            Ok(paths(&[
                "A",
                "A/B",
                &format!("A/B/{d}"),
                &format!("A/B/{d}/{e}"),
                &format!("A/B/{d}/{e}/c")
            ]))
        );
    }

    #[test]
    fn a_long_parent_gets_the_issue_of_its_children() {
        let gmail = destination_limits(ProviderId::Gmail);
        for length in [224, 230] {
            let parent = "p".repeat(length);
            let child = format!("{parent}/c");
            let names = [&parent[..], &child];
            assert_eq!(
                planned(ProviderId::Gmail, &names),
                [(
                    IssueType::FolderPathTooLong,
                    parent.clone(),
                    vec![RenameFolder]
                )]
            );
            assert_eq!(
                analyze(ProviderId::Gmail, &[named(&names)]).issues[0].description,
                "The folders below have no room: the destination allows 225 characters for a path. \
                 Give this folder a shorter name."
            );
            assert_eq!(
                resolved(&gmail, &names, &[rename(&parent, "P")]),
                Ok(paths(&["P", "P/c"]))
            );
            assert_eq!(
                resolved(&gmail, &names, &[]),
                Err(vec![IssueType::FolderPathTooLong])
            );
        }

        // A parent that is not in the list, at the place of its first child.
        let parent = "p".repeat(224);
        let names = ["a:b/", &format!("{parent}/c"), &format!("{parent}/d")];
        let issues = planned(ProviderId::Gmail, &names);
        assert_eq!(issues.len(), 2);
        assert_eq!(issues[0].0, IssueType::IllegalFolderName);
        assert_eq!(
            issues[1],
            (
                IssueType::FolderPathTooLong,
                parent.clone(),
                vec![RenameFolder]
            )
        );
        assert_eq!(
            resolved(&gmail, &names[1..], &[rename(&parent, "P")]),
            Ok(paths(&["P/c", "P/d"]))
        );

        two_long_parents_get_an_issue_each();

        // Two children that will share a name are a collision, also while the parent leaves no room.
        let parent = "p".repeat(230);
        let blank = format!("{parent}/ ");
        let names = [&parent[..], &blank, &format!("{parent}/_")];
        let issues = planned(ProviderId::Gmail, &names);
        let collision = vec![MergeFolder, RenameFolder];
        assert_eq!(issues[2], (IssueType::FolderCollision, blank, collision));
        assert_eq!(issues.len(), 3);

        for (upper, lower, on_lower) in [(100, 123, true), (123, 100, false), (112, 111, false)] {
            let upper = "u".repeat(upper);
            let lower = format!("{upper}/{}", "l".repeat(lower));
            let names = [
                &upper[..],
                &lower,
                &format!("{lower}/c"),
                &format!("{lower}/d"),
            ];
            let path = if on_lower { &lower } else { &upper };
            assert_eq!(
                planned(ProviderId::Gmail, &names),
                [(
                    IssueType::FolderPathTooLong,
                    path.clone(),
                    vec![RenameFolder]
                )]
            );
        }
        let upper = "u".repeat(112);
        let lower = format!("{upper}/{}", "l".repeat(112));
        let tie = planned(ProviderId::Gmail, &[&upper, &lower, &format!("{lower}/c")]);
        assert_eq!(tie[0].1, lower);
        assert_eq!(tie.len(), 1);
    }

    #[test]
    fn a_rename_never_merges_two_folders_below_it() {
        let gmail = destination_limits(ProviderId::Gmail);
        let one = format!("foo/{}1", "n".repeat(220));
        let two = format!("foo/{}2", "n".repeat(220));
        let names = ["Foo", "foo", &one, &two];
        assert_eq!(planned(ProviderId::Gmail, &names).len(), 1);
        assert_eq!(
            resolved(&gmail, &names, &[rename("foo", "foo 2")]),
            Err(vec![IssueType::FolderCollision])
        );
        // The plan reported these two, and the answer on the first one is merge.
        assert_eq!(
            resolved(
                &graph(),
                &["P", "P/a:b", "P/a_b"],
                &[
                    rename("P", "Q"),
                    fix("P/a:b", SanitizeFolderName),
                    fix("P/a:b", MergeFolder)
                ]
            ),
            Ok(paths(&["Q", "Q/a_b", "Q/a_b"]))
        );
        // The answer rename is no merge, also when both folders move with their parent.
        assert_eq!(
            resolved(
                &graph(),
                &["P", "P/a:b", "P/a_b"],
                &[rename("P", "Q"), rename("P/a:b", "a_b")]
            ),
            Err(vec![IssueType::FolderCollision])
        );
        // A folder that came later does not join a renamed one, in either order.
        for names in [["X", "a:b"], ["a:b", "X"]] {
            assert_eq!(
                resolved(&graph(), &names, &[rename("X", "a_b")]),
                Err(vec![IssueType::FolderCollision])
            );
        }
    }

    #[test]
    fn limits_table() {
        let values = |to| {
            let limits = destination_limits(to);
            (
                (limits.max_depth, limits.max_path),
                limits.illegal.iter().collect::<String>(),
                limits.separator,
                (limits.max_message, limits.warn_message),
                limits.reserved.join(" "),
            )
        };
        assert_eq!(
            values(ProviderId::Graph),
            (
                (Some(300), Some(16_000)),
                "/\\:*?\"<>|".to_owned(),
                '/',
                (Some(157_286_400), Some(35_000_000)),
                "Archive Outbox".to_owned()
            )
        );
        assert_eq!(
            values(ProviderId::Imap),
            (
                (None, None),
                "/\0\r\n\t".to_owned(),
                '/',
                (None, None),
                String::new()
            )
        );
        assert_eq!(
            values(ProviderId::Gmail),
            (
                (None, Some(225)),
                "/".to_owned(),
                '/',
                (Some(36_700_160), None),
                "STARRED IMPORTANT UNREAD CHAT CATEGORY_PERSONAL CATEGORY_SOCIAL \
                 CATEGORY_PROMOTIONS CATEGORY_UPDATES CATEGORY_FORUMS"
                    .to_owned()
            )
        );
    }

    fn rename_is_offered_only_where_it_helps() {
        let both = vec![SanitizeFolderName, RenameFolder];
        let sanitize_only = vec![SanitizeFolderName];
        let kept = vec![SanitizeFolderName, MergeFolder];
        for (name, issue_type, options) in [
            ("a/b:c", IssueType::IllegalFolderName, both.clone()),
            ("a:b/c", IssueType::IllegalFolderName, sanitize_only.clone()),
            (
                "a:b/c:d",
                IssueType::IllegalFolderName,
                sanitize_only.clone(),
            ),
            (" /c", IssueType::IllegalFolderName, sanitize_only),
            ("Archive/x", IssueType::ReservedFolderName, kept),
        ] {
            assert_eq!(
                planned(ProviderId::Graph, &[name]),
                [(issue_type, name.to_owned(), options)]
            );
        }
        for (name, text) in [
            (" ", "Folder name is empty."),
            ("a/", "Folder name is empty."),
            (
                " /b:c",
                "Folder name contains characters the destination does not allow.",
            ),
        ] {
            let issues = analyze(ProviderId::Graph, &[named(&[name])]).issues;
            assert_eq!(issues[0].description, text, "{name:?}");
        }
    }

    #[test]
    fn plan_vectors() {
        let tight = Limits {
            max_path: Some(9),
            ..small()
        };
        for (limits, name, issue_type, options, length) in [
            (
                small(),
                "AAAA/BBBBBBBB",
                IssueType::FolderPathTooLong,
                &[SanitizeFolderName, RenameFolder][..],
                "Folder path length 13 exceeds destination maximum of 10.",
            ),
            (
                small(),
                "A/B/C/D/E",
                IssueType::FolderTooDeep,
                &[FlattenFolder],
                "Folder depth 5 exceeds destination maximum of 3.",
            ),
            // The path fits, but not with the `_` that its reserved name needs.
            (
                tight,
                "Archive/x",
                IssueType::FolderPathTooLong,
                &[RenameFolder],
                "Folder path length 10 exceeds destination maximum of 9.",
            ),
        ] {
            let issues = analyze_with(&limits, ProviderId::Graph, &[named(&[name])]).issues;
            let issue = &issues[0];
            assert_eq!(issue.issue_type, issue_type, "{name}");
            assert_eq!(issue.recommended_action, options[0], "{name}");
            assert_eq!(issue.options, options, "{name}");
            assert_eq!(issue.description, length, "{name}");
            assert_eq!(issue.path, path(name));
            assert_eq!(issues.len(), if name == "Archive/x" { 2 } else { 1 });
        }

        let alone = named(&["AAAAAAAAAA/BBBBBBBBBB"]);
        let issues = analyze_with(&small(), ProviderId::Graph, &[alone]).issues;
        assert_eq!(types(&issues), [IssueType::FolderPathTooLong]);
        assert_eq!(issues[0].path, path("AAAAAAAAAA"));
        assert_eq!(issues[0].options, [RenameFolder]);
        assert_eq!(
            issues[0].description,
            "The folders below have no room: the destination allows 10 characters for a path. \
             Give this folder a shorter name."
        );

        rename_is_offered_only_where_it_helps();

        let run = |to, messages, bytes| {
            analyze(to, &[mailbox(1, vec![scanned("Inbox", messages, bytes)])])
        };
        let small_run = run(ProviderId::Imap, 650, 48_750_000);
        assert_eq!(small_run.estimate.estimated_duration_seconds, 65);
        assert_eq!(small_run.issues, []);
        let slow = run(ProviderId::Graph, 1_000, 50_000_000_000);
        assert_eq!(slow.estimate.estimated_duration_seconds, 133_333);
        let only = |plan: &Plan, issue_type, severity, at: FolderPath, text: &str| {
            assert_eq!(types(&plan.issues), [issue_type]);
            let issue = &plan.issues[0];
            assert_eq!(issue.severity, severity);
            assert_eq!(issue.mailbox_id, Uuid::from_u128(1));
            assert_eq!(issue.path, at);
            assert_eq!(issue.recommended_action, RemediationAction::None);
            assert_eq!(issue.options, []);
            assert_eq!(issue.description, text);
        };
        only(
            &slow,
            IssueType::SlowRun,
            Severity::Warning,
            FolderPath::default(),
            "This mailbox needs about 37 hours.",
        );

        let mut no_date = named(&["Inbox"]);
        no_date.caps_missing.insert("received_date");
        only(
            &analyze(ProviderId::Graph, &[no_date]),
            IssueType::MissingCapability,
            Severity::Info,
            FolderPath::default(),
            "The source cannot supply: received date.",
        );

        let mut one = named(&["Inbox"]);
        one.scope_missing = [path("Old"), path("Tmp")].into();
        let mut two = mailbox(2, vec![scanned("Tmp", 0, 0)]);
        two.scope_missing = [path("Old")].into();
        only(
            &analyze(ProviderId::Graph, &[one, two]),
            IssueType::ScopeNotFound,
            Severity::Warning,
            path("Old"),
            "No folder has the name \"Old\", so this filter does nothing.",
        );
    }

    #[test]
    fn a_merge_for_a_reserved_name_joins_no_other_folder() {
        let collision = Err(vec![IssueType::FolderCollision]);
        // Every folder keeps the reserved name, and the second one gets a new name.
        let all_merged = |names: &[&str], new_name: &str| {
            let mut fixes: Vec<_> = names.iter().map(|name| fix(name, MergeFolder)).collect();
            fixes.push(rename("Archive/2019: Q1", new_name));
            resolved(&graph(), names, &fixes)
        };
        let names = ["Archive", "Archive/2019: Q1", "Archive/Old"];
        assert_eq!(all_merged(&names, "Old"), collision);
        assert_eq!(
            all_merged(&names, "2019 Q1"),
            Ok(paths(&["Archive", "Archive/2019 Q1", "Archive/Old"]))
        );
        // Also when the plan had a collision for it with a third folder.
        let names = [
            "Archive",
            "Archive/2019_ Q1",
            "Archive/2019: Q1",
            "Archive/Old",
        ];
        assert_eq!(all_merged(&names, "Old"), collision);

        // The other folder gets the taken name only by its own clean-up, in either order.
        let mut names = ["Archive/2019: Q1", "Archive/Old?"];
        for _ in 0..2 {
            let mut fixes: Vec<_> = names.iter().map(|name| fix(name, MergeFolder)).collect();
            fixes.push(rename("Archive/2019: Q1", "Old_"));
            fixes.push(fix("Archive/Old?", SanitizeFolderName));
            assert_eq!(resolved(&graph(), &names, &fixes), collision, "{names:?}");
            names.reverse();
        }

        // A folder below it, with an answer of its own about the reserved name and without one.
        let names = [
            "Archive",
            "Archive/2019: Q1",
            "Archive/2019: Q1/Sub",
            "Archive/Old/Sub",
        ];
        assert_eq!(all_merged(&names, "Old"), collision);
        let fixes = [
            fix("Archive", MergeFolder),
            rename("Archive/2019: Q1", "Old"),
            fix("Archive/2019: Q1", MergeFolder),
            fix("Archive/Old/Sub", MergeFolder),
        ];
        assert_eq!(resolved(&graph(), &names, &fixes), collision);

        // Two folders and the ones below them collide in the plan. The new name ends that.
        let names = [
            "Archive",
            "Archive/2019_ Q1",
            "Archive/2019_ Q1/a_b",
            "Archive/2019: Q1",
            "Archive/2019: Q1/a:b",
        ];
        let mut fixes: Vec<_> = names[..4]
            .iter()
            .map(|name| fix(name, MergeFolder))
            .collect();
        fixes.push(fix("Archive/2019: Q1", SanitizeFolderName));
        fixes.push(rename("Archive/2019: Q1", "Old 2"));
        assert_eq!(
            resolved(&graph(), &names, &fixes),
            Ok(paths(&[
                "Archive",
                "Archive/2019_ Q1",
                "Archive/2019_ Q1/a_b",
                "Archive/Old 2",
                "Archive/Old 2/a_b"
            ]))
        );
    }

    #[test]
    fn the_recommended_actions_always_work() {
        const NAMES: [&str; 15] = [
            "a:b",
            "a?b",
            "a_b",
            "Archive",
            "Archive_",
            "Archive/x",
            "archive",
            "INBOX/a:b",
            " ",
            "_",
            "A/B/C/D",
            "A/B/C-D",
            "AAAAAAAAAAAA",
            "a/ ",
            "A/B:/C/D:",
        ];
        let limits = small();
        let mut cases = 0;
        for a in NAMES {
            for b in NAMES {
                for c in NAMES {
                    if a == b || b == c || a == c {
                        continue;
                    }
                    cases += 1;
                    let names = [a, b, c];
                    let plan = analyze_with(&limits, ProviderId::Graph, &[named(&names)]);
                    for (index, issue) in plan.issues.iter().enumerate() {
                        assert_eq!(issue.id, format!("i{}", index + 1));
                    }
                    let fixes: Vec<_> = plan
                        .issues
                        .iter()
                        .map(|issue| FolderFix {
                            source: issue.path.clone(),
                            action: issue.recommended_action,
                            new_name: None,
                        })
                        .collect();
                    let source = folders(&names);
                    let moves = resolve_with(&limits, &source, &fixes);
                    assert_eq!(moves, resolve_with(&limits, &source, &[]), "{names:?}");
                    for (_, to) in moves.unwrap() {
                        assert!(to.depth() <= 3, "{to}");
                        assert!(to.to_string().encode_utf16().count() <= 10, "{to}");
                        for name in to.segments() {
                            assert!(!name.trim().is_empty(), "{to}");
                            assert!(!name.contains(limits.illegal), "{to}");
                        }
                        let first = to.segments()[0].to_lowercase();
                        assert!(first != "archive" && first != "outbox", "{to}");
                    }
                }
            }
        }
        assert_eq!(cases, 2_730);
    }
}
