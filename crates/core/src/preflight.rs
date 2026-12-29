//! What the user must know and decide before the first write.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    Account, Folder, FolderPath, Limits, ProviderId, RemediationAction, Severity,
    destination_limits,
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
    SharedDestination,
    /// Folders that the source lists and nobody copies: hidden ones at Microsoft 365, those of other people at an IMAP server.
    HiddenFolders,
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
    pub source: Account,
    pub dest: Account,
    pub caps_missing: BTreeSet<&'static str>,
    /// Entries of the include and exclude lists that are the path of no folder here.
    pub scope_missing: BTreeSet<FolderPath>,
    pub folders: Vec<ScannedFolder>,
    /// Those of the source that people cannot see, or that belong to others, as it lists them. Nothing is copied from there.
    pub hidden: Vec<Folder>,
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

/// `from` and `to` decide the speed, and `from` why a folder is hidden.
pub(crate) fn analyze_with(
    limits: &Limits,
    from: ProviderId,
    to: ProviderId,
    mailboxes: &[ScannedMailbox],
) -> Plan {
    let mut plan = Plan::default();
    let of_several = [scope_issues(mailboxes), shared_issues(mailboxes)].concat();
    for mailbox in mailboxes {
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

        let mut issues = mailbox_issues(from, mailbox, seconds);
        let own = |issue: &&Issue| issue.mailbox_id == mailbox.mailbox_id;
        issues.extend(of_several.iter().filter(own).cloned());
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

fn mailbox_issues(from: ProviderId, mailbox: &ScannedMailbox, seconds: u64) -> Vec<Issue> {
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
    // An IMAP server can fail to count one.
    let may_have_mail = |folder: &&Folder| folder.selectable && folder.count != Some(0);
    let with_mail = mailbox.hidden.iter().filter(may_have_mail);
    let names: Vec<_> = with_mail
        .clone()
        .map(|folder| format!("\"{}\"", folder.path))
        .collect();
    if !names.is_empty() {
        let count: Option<u64> = with_mail.map(|folder| folder.count).sum();
        let messages = count.map_or_default(|count| format!(" Messages: {count}."));
        let (which, advice) = if from == ProviderId::Graph {
            (
                "hidden",
                "Outlook does not show such folders. Mostly programs keep their own data there. Before you delete the \
                 old mailbox, check that you miss no mail. If you do, your administrator can search the old mailbox \
                 for it.",
            )
        } else {
            (
                "shared",
                "The old mail server says that they belong to other people or to a group. If they are yours, stop \
                 here and report it. If they are not yours and you need this mail, copy it in the old mailbox into \
                 a folder of this mailbox. Then scan again.",
            )
        };
        let text = format!(
            "Mail in {which} folders is not copied.{messages} Folders: {}. {advice}",
            first_three(names)
        );
        issues.push(Issue {
            count,
            ..Issue::new(IssueType::HiddenFolders, &whole, &[], text)
        });
    }
    issues
}

/// "a, b and c", or "a, b, c and 4 more".
fn first_three(mut names: Vec<String>) -> String {
    if names.len() > 3 {
        let more = names.split_off(3).len();
        names.push(format!("{more} more"));
    }
    match names.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, names)) => format!("{} and {last}", names.join(", ")),
        None => String::new(),
    }
}

/// One for each filter entry that a mailbox lacks, at the first mailbox without it. An entry that all lack is most
/// likely a typing error. In a large batch the text names three mailboxes, so that it stays one line.
fn scope_issues(mailboxes: &[ScannedMailbox]) -> Vec<Issue> {
    let mut lacking = BTreeMap::<_, Vec<_>>::new();
    for mailbox in mailboxes {
        for entry in &mailbox.scope_missing {
            lacking.entry(entry).or_default().push(mailbox);
        }
    }
    let issues = lacking.into_iter().map(|(entry, without)| {
        let place = if without.len() < mailboxes.len() {
            let named = without.iter().take(3).map(|mailbox| mailbox.source.as_str());
            let named = named.collect::<Vec<_>>().join(", ");
            let more = match without.len().saturating_sub(3) {
                0 => String::new(),
                more => format!(" and {more} more"),
            };
            format!(" in {} of {} mailboxes: {named}{more}", without.len(), mailboxes.len())
        } else {
            String::new()
        };
        let text = format!(
            "No folder has the name \"{entry}\"{place}. Check the folder list: mail may be left out or copied by mistake."
        );
        Issue {
            mailbox_id: without[0].mailbox_id,
            ..Issue::new(IssueType::ScopeNotFound, entry, &[], text)
        }
    });
    issues.collect()
}

/// One for each address that several mailboxes go into, on the first of them. That is allowed, but it can be a typing error.
fn shared_issues(mailboxes: &[ScannedMailbox]) -> Vec<Issue> {
    let mut into = BTreeMap::<_, Vec<_>>::new();
    for mailbox in mailboxes {
        // CONTRACTS section 3, "Same address".
        let dest = mailbox.dest.as_str().to_ascii_lowercase();
        into.entry(dest).or_default().push(mailbox);
    }
    let shared = into.into_values().filter(|sources| sources.len() > 1);
    let issues = shared.map(|sources| {
        let named = sources
            .iter()
            .map(|mailbox| mailbox.source.as_str().to_owned())
            .collect();
        let text = format!(
            "{} mailboxes go into {}: {}. If this is not what you want, correct the list.",
            sources.len(),
            sources[0].dest.as_str(),
            first_three(named)
        );
        Issue {
            mailbox_id: sources[0].mailbox_id,
            count: Some(sources.len() as u64),
            ..Issue::new(
                IssueType::SharedDestination,
                &FolderPath::default(),
                &[],
                text,
            )
        }
    });
    issues.collect()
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
                "Messages over 35 MB: {}. Microsoft 365 can refuse them. 35 MB is the usual limit of an organization, and its administrator can raise it to 150 MB at most. Raise it before you start, or save these messages as files.",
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
