//! What a command writes. Standard output holds only the result, everything else goes to standard error.

use std::io::{self, ErrorKind, Write};

use emaigrator_core::{
    ErrorCode, FolderPath, Issue, IssueType, JobStatus, Plan, Probe, RemediationAction, Severity,
    explain, whose,
};
use serde::Serialize;
use uuid::Uuid;

use crate::cli::Failure;

pub struct Console<'a> {
    pub out: &'a mut (dyn Write + Send),
    pub err: &'a mut (dyn Write + Send),
    pub json: bool,
    /// A result went to standard output, or a part of it: nothing else may follow there.
    pub written: bool,
}

impl Console<'_> {
    pub fn result(&mut self, result: &(impl Outcome + Serialize)) -> Result<(), Failure> {
        self.written = true;
        let text = if self.json {
            serde_json::to_string_pretty(result).map_err(io::Error::from)
        } else {
            Ok(result.text())
        };
        let written = text.and_then(|text| {
            writeln!(self.out, "{text}")?;
            self.out.flush()
        });
        match written {
            // As with `| head`. The command has done its work.
            Err(error) if error.kind() == ErrorKind::BrokenPipe => {
                self.note("Nobody read the result: standard output is closed.");
                Ok(())
            }
            Err(error) => Err(Failure::config(format!(
                "The result cannot be written: {error}."
            ))),
            Ok(()) => Ok(()),
        }
    }

    /// One line for people, on standard error. Nobody is left to tell when it cannot be written.
    pub fn note(&mut self, text: &str) {
        let _ = writeln!(self.err, "{}", plain(text));
    }

    pub fn error(&mut self, text: &str) {
        if self.json && !self.written {
            self.written = true;
            let error = serde_json::json!({ "error": text });
            let _ = writeln!(self.out, "{error:#}");
        } else {
            self.note(&format!("ERROR: {text}"));
        }
    }
}

/// Names come from a server or a profile. They must not steer the terminal, fake a line or turn the writing around.
fn plain(text: &str) -> String {
    let steers = |c: char| {
        c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    text.replace(steers, "\u{fffd}")
}

/// A result has two forms: its fields as JSON, and this text.
pub trait Outcome {
    /// Names in it are cleaned with `plain`: only the text itself may begin a new line.
    fn text(&self) -> String;
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Connected {
    pub ok: bool,
    pub folder_count: u64,
    /// `None`: not all was counted in time, or no connection.
    pub message_count: Option<u64>,
    /// The public code.
    pub error_code: Option<&'static str>,
}

impl From<&Result<Probe, ErrorCode>> for Connected {
    fn from(tested: &Result<Probe, ErrorCode>) -> Self {
        let probe = tested.as_ref().ok();
        Self {
            ok: probe.is_some(),
            folder_count: probe.map_or(0, |probe| probe.folders),
            message_count: probe.and_then(|probe| probe.messages),
            error_code: tested.as_ref().err().map(public_code),
        }
    }
}

impl Outcome for Connected {
    fn text(&self) -> String {
        let folders = self.folder_count;
        match (self.error_code, self.message_count) {
            (Some(code), _) => format!("Connection FAILED — error: {code}."),
            (None, Some(messages)) => {
                format!("Connection OK — {folders} folders, {messages} messages.")
            }
            (None, None) => format!(
                "Connection OK — at least {} folders. Not all was counted in time.",
                thousands(folders)
            ),
        }
    }
}

fn thousands(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Checked<'a> {
    pub issues: Vec<Finding<'a>>,
    pub estimate: Totals,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Finding<'a> {
    pub issue_type: IssueType,
    pub severity: Severity,
    pub recommended_action: RemediationAction,
    /// Each path is a list of names: a name may hold a `/`. No path: the issue is about the whole mailbox.
    pub affected_paths: Vec<&'a FolderPath>,
    pub description: &'a str,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Totals {
    pub mailbox_count: u64,
    pub folder_count: u64,
    pub message_count: u64,
    pub total_bytes: u64,
}

impl<'a> From<&'a Issue> for Finding<'a> {
    fn from(issue: &'a Issue) -> Self {
        Self {
            issue_type: issue.issue_type,
            severity: issue.severity,
            recommended_action: issue.recommended_action,
            affected_paths: Some(&issue.path)
                .filter(|path| path.depth() > 0)
                .into_iter()
                .collect(),
            description: &issue.description,
        }
    }
}

impl<'a> From<&'a Plan> for Checked<'a> {
    fn from(plan: &'a Plan) -> Self {
        Self {
            issues: plan.issues.iter().map(Finding::from).collect(),
            estimate: Totals {
                mailbox_count: plan.estimate.mailbox_count,
                folder_count: plan.estimate.folder_count,
                message_count: plan.estimate.message_count,
                total_bytes: plan.estimate.total_bytes,
            },
        }
    }
}

impl Outcome for Checked<'_> {
    fn text(&self) -> String {
        let Totals {
            mailbox_count,
            folder_count,
            message_count,
            total_bytes,
        } = self.estimate;
        let mut lines = vec![format!(
            "Pre-flight: {mailbox_count} mailbox(es), {folder_count} folders, {message_count} messages, {total_bytes} bytes."
        )];
        if self.issues.is_empty() {
            lines.push("No issues found.".to_owned());
        } else {
            lines.push(format!("{} issue(s):", self.issues.len()));
        }
        lines.extend(self.issues.iter().map(|issue| {
            let Finding {
                issue_type,
                severity,
                recommended_action,
                affected_paths,
                description,
            } = issue;
            let paths: Vec<_> = affected_paths.iter().map(ToString::to_string).collect();
            let (paths, description) = (plain(&paths.join(", ")), plain(description));
            format!(
                "  [{severity:?}] {issue_type:?}: {description} → recommended: {recommended_action:?} (paths: {paths})"
            )
        }));
        lines.join("\n")
    }
}

/// Of all mailboxes of a job.
#[derive(Clone, Copy, Debug)]
pub struct Numbers {
    pub id: Uuid,
    pub status: JobStatus,
    pub migrated: i64,
    pub skipped: i64,
    pub failed: i64,
    pub pending: i64,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Ended {
    mailbox_migration_id: Uuid,
    migrated: i64,
    skipped: i64,
    failed: i64,
    pending: i64,
    status: JobStatus,
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct State {
    mailbox_migration_id: Uuid,
    status: JobStatus,
    migrated: i64,
    skipped: i64,
    failed: i64,
    pending: i64,
}

impl From<Numbers> for Ended {
    fn from(of: Numbers) -> Self {
        Self {
            mailbox_migration_id: of.id,
            migrated: of.migrated,
            skipped: of.skipped,
            failed: of.failed,
            pending: of.pending,
            status: of.status,
        }
    }
}

impl From<Numbers> for State {
    fn from(of: Numbers) -> Self {
        Self {
            mailbox_migration_id: of.id,
            status: of.status,
            migrated: of.migrated,
            skipped: of.skipped,
            failed: of.failed,
            pending: of.pending,
        }
    }
}

impl Outcome for Ended {
    fn text(&self) -> String {
        format!(
            "Run {}: status={:?} migrated={} skipped={} failed={} pending={}.",
            self.mailbox_migration_id,
            self.status,
            self.migrated,
            self.skipped,
            self.failed,
            self.pending
        )
    }
}

impl Outcome for State {
    fn text(&self) -> String {
        format!(
            "Migration {}: status={:?} migrated={} skipped={} failed={} pending={}.",
            self.mailbox_migration_id,
            self.status,
            self.migrated,
            self.skipped,
            self.failed,
            self.pending
        )
    }
}

fn public_code(code: &ErrorCode) -> &'static str {
    explain(code).map_or("UNKNOWN_ERROR", |rule| rule.public_code)
}

/// What went wrong and what to do, never the text of a server.
pub fn explained(code: &ErrorCode) -> String {
    match explain(code) {
        Some(rule) => format!(
            "{}{} {} ({code})",
            whose(code),
            rule.diagnosis,
            rule.suggestion
        ),
        None => format!(
            "{}An error that this program does not know. ({code})",
            whose(code)
        ),
    }
}
