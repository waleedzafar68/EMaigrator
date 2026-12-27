//! What the user must know and decide before the first write.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    Folder, FolderPath, Limits, ProviderId, RemediationAction, Severity, destination_limits,
    fixes::{collision, folder_issues, planned_owners},
};

/// 150 MB in 5 minutes, and base64 adds a third on the wire (O-04).
const GRAPH_BYTES_PER_SECOND: u64 = 500_000 * 3 / 4;
const SLOW_RUN_SECONDS: u64 = 86_400;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum IssueType {
    FolderTooDeep,
    IllegalFolderName,
    FolderPathTooLong,
    ReservedFolderName,
    FolderCollision,
    MessageTooLarge,
    MessageLarge,
    MissingCapability,
    SlowRun,
    ScopeNotFound,
    FolderNotRead,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema), schema(as = PreflightIssue))]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    /// `i1`, `i2`, ... within one plan.
    pub id: String,
    pub issue_type: IssueType,
    pub severity: Severity,
    /// Nil in issues from `resolve_destinations`, which does not know the mailbox. The caller sets it.
    pub mailbox_id: Uuid,
    /// Empty when the issue is about the whole mailbox.
    pub path: FolderPath,
    #[cfg_attr(feature = "openapi", schema(required))]
    pub count: Option<u64>,
    pub recommended_action: RemediationAction,
    /// Not empty: the user must choose one before the run may start.
    pub options: Vec<RemediationAction>,
    pub description: String,
}
impl Issue {
    /// Without id, mailbox and count.
    pub(crate) fn new(
        issue_type: IssueType,
        path: &FolderPath,
        options: &[RemediationAction],
        description: String,
    ) -> Self {
        Self {
            id: String::new(),
            issue_type,
            severity: match issue_type {
                IssueType::MissingCapability => Severity::Info,
                IssueType::MessageTooLarge => Severity::Blocker,
                _ => Severity::Warning,
            },
            mailbox_id: Uuid::nil(),
            path: path.clone(),
            count: None,
            recommended_action: options.first().copied().unwrap_or(RemediationAction::None),
            options: options.to_vec(),
            description,
        }
    }
}

pub(crate) fn number(issues: &mut [Issue]) {
    for (index, issue) in issues.iter_mut().enumerate() {
        issue.id = format!("i{}", index + 1);
    }
}

/// `refused`: the source did not list its messages. The plan names it, because its mail may stay behind.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ScannedFolder {
    pub folder: Folder,
    pub messages: u64,
    pub bytes: u64,
    pub too_large: u64,
    pub large: u64,
    pub refused: bool,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ScannedMailbox {
    pub mailbox_id: Uuid,
    pub caps_missing: BTreeSet<&'static str>,
    /// Entries of the include and exclude lists that are the path of no folder here.
    pub scope_missing: BTreeSet<FolderPath>,
    pub folders: Vec<ScannedFolder>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Estimate {
    pub mailbox_count: u64,
    /// Folders with `selectable` true.
    pub folder_count: u64,
    pub message_count: u64,
    pub total_bytes: u64,
    pub estimated_duration_seconds: u64,
}

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Plan {
    pub issues: Vec<Issue>,
    pub estimate: Estimate,
    /// All folders of each mailbox that has an issue with the option `RenameFolder`, so that `check_answers`
    /// sees every name that is taken.
    #[serde(default)]
    pub folders: BTreeMap<Uuid, Vec<FolderPath>>,
}

/// The slower side decides. Gmail as a source: 75, as a destination: 240.
pub fn messages_per_minute(from: ProviderId, to: ProviderId) -> u32 {
    // 08.5 replaces 600 with a measured rate. A message costs Gmail 80 units, and a mailbox has 6,000 a minute.
    let source = if from == ProviderId::Gmail { 75 } else { 600 };
    let destination = if to == ProviderId::Gmail { 240 } else { 600 };
    source.min(destination)
}

pub fn analyze(from: ProviderId, to: ProviderId, mailboxes: &[ScannedMailbox]) -> Plan {
    analyze_with(&destination_limits(to), from, to, mailboxes)
}

/// `from` and `to` decide the speed only.
pub(crate) fn analyze_with(
    limits: &Limits,
    from: ProviderId,
    to: ProviderId,
    mailboxes: &[ScannedMailbox],
) -> Plan {
    let mut plan = Plan::default();
    for (index, mailbox) in mailboxes.iter().enumerate() {
        let messages = mailbox.folders.iter().map(|folder| folder.messages).sum();
        let bytes = mailbox.folders.iter().map(|folder| folder.bytes).sum();
        let seconds = duration(from, to, messages, bytes);
        let estimate = &mut plan.estimate;
        estimate.mailbox_count += 1;
        let with_mail = mailbox
            .folders
            .iter()
            .filter(|scanned| scanned.folder.selectable);
        estimate.folder_count += with_mail.count() as u64;
        estimate.message_count += messages;
        estimate.total_bytes += bytes;
        estimate.estimated_duration_seconds += seconds;

        let mut issues = mailbox_issues(mailbox, seconds);
        if index == 0 {
            issues.extend(scope_issues(mailboxes));
        }
        issues.extend(all_folder_issues(limits, &mailbox.folders));
        for issue in &mut issues {
            issue.mailbox_id = mailbox.mailbox_id;
        }
        let may_rename = |issue: &Issue| issue.options.contains(&RemediationAction::RenameFolder);
        if issues.iter().any(may_rename) {
            let paths = mailbox
                .folders
                .iter()
                .map(|scanned| scanned.folder.path.clone());
            plan.folders.insert(mailbox.mailbox_id, paths.collect());
        }
        plan.issues.append(&mut issues);
    }
    number(&mut plan.issues);
    plan
}

fn duration(from: ProviderId, to: ProviderId, messages: u64, bytes: u64) -> u64 {
    let by_count = (messages * 60).div_ceil(messages_per_minute(from, to).into());
    if to == ProviderId::Graph {
        by_count.max(bytes / GRAPH_BYTES_PER_SECOND)
    } else {
        by_count
    }
}

fn mailbox_issues(mailbox: &ScannedMailbox, seconds: u64) -> Vec<Issue> {
    let whole = FolderPath::default();
    let mut issues: Vec<_> = mailbox
        .caps_missing
        .iter()
        .map(|missing| {
            let text = format!("The source cannot supply: {}.", missing.replace('_', " "));
            Issue::new(IssueType::MissingCapability, &whole, &[], text)
        })
        .collect();
    if seconds > SLOW_RUN_SECONDS {
        let hours = (seconds + 1_800) / 3_600;
        let text = format!("This mailbox needs about {hours} hours.");
        issues.push(Issue::new(IssueType::SlowRun, &whole, &[], text));
    }
    issues
}

/// A filter entry that one mailbox lacks is normal in a batch. One that all lack is a typing error.
fn scope_issues(mailboxes: &[ScannedMailbox]) -> impl Iterator<Item = Issue> {
    let first = mailboxes.first().into_iter();
    first
        .flat_map(|mailbox| &mailbox.scope_missing)
        .filter(|entry| {
            mailboxes
                .iter()
                .all(|mailbox| mailbox.scope_missing.contains(entry))
        })
        .map(|entry| {
            let text = format!(
                "No folder has the name \"{entry}\". Check the folder list: mail may be left out or copied by mistake."
            );
            Issue::new(IssueType::ScopeNotFound, entry, &[], text)
        })
}

fn all_folder_issues(limits: &Limits, folders: &[ScannedFolder]) -> Vec<Issue> {
    let paths: Vec<_> = folders.iter().map(|scanned| &scanned.folder.path).collect();
    let owners = planned_owners(limits, &paths);
    let found = folder_issues(paths.iter().map(|&path| (path, path, false)), limits);
    let mut issues = Vec::new();
    for (index, (scanned, found)) in folders.iter().zip(found).enumerate() {
        let path = paths[index];
        issues.extend(found);
        if owners[index] != index {
            issues.push(collision(path, paths[owners[index]]));
        }
        if scanned.refused {
            let text = "The mail server did not open this folder. Its mail is not copied unless \
                        that changes.";
            issues.push(Issue::new(
                IssueType::FolderNotRead,
                path,
                &[],
                text.to_owned(),
            ));
        }
        if scanned.too_large > 0 {
            let text = format!(
                "Messages larger than the destination accepts: {}. They are not copied.",
                scanned.too_large
            );
            let options = &[RemediationAction::SkipMessage];
            issues.push(Issue {
                count: Some(scanned.too_large),
                ..Issue::new(IssueType::MessageTooLarge, path, options, text)
            });
        }
        if scanned.large > 0 {
            let text = format!(
                "Large messages: {}. They are copied in parts.",
                scanned.large
            );
            issues.push(Issue {
                count: Some(scanned.large),
                ..Issue::new(IssueType::MessageLarge, path, &[], text)
            });
        }
    }
    issues
}
