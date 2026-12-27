//! What a job has done, as a file.

use std::collections::HashSet;

use emaigrator_core::{FolderPath, JobStatus, MailboxStatus, Mode};
use emaigrator_engine::{Job, Mailbox};
use time::OffsetDateTime;

use crate::routes::results::RunResult;

pub mod csv;
pub(crate) mod pdf;

/// The words of the web app.
fn status(job: &Job) -> &'static str {
    match job.status {
        JobStatus::Completed => "Complete",
        JobStatus::Partial => "Needs your decision",
        JobStatus::Cancelled => "Cancelled",
        // No other status has a report.
        _ => "Failed",
    }
}

fn run_name(job: &Job) -> String {
    let kind = match job.mode {
        Mode::Migrate => "Copy",
        Mode::Reconcile => "Check and repair",
    };
    format!("{kind} (run {})", job.run_no)
}

/// The dates that the job is limited to. `at` writes one.
fn dates(job: &Job, at: impl Fn(OffsetDateTime) -> String) -> String {
    match (job.since.map(&at), job.before.map(&at)) {
        (None, None) => "all".to_owned(),
        (Some(since), None) => format!("since {since}"),
        (None, Some(before)) => format!("before {before}"),
        (Some(since), Some(before)) => format!("since {since}, before {before}"),
    }
}

/// `name` writes a folder. After `most` folders of a list comes only how many more there are. An entry of a list takes
/// its folder and all below it.
fn left_out(job: &Job, most: usize, name: impl Fn(&FolderPath) -> String) -> String {
    let list = |folders: &[FolderPath]| {
        let named: Vec<_> = folders.iter().take(most).map(&name).collect();
        let named_all = named.join("; ");
        match folders.len() - named.len() {
            0 => format!("{named_all} (and all folders below)"),
            more => {
                format!("{named_all} and {more} more (and all folders below), see the CSV report")
            }
        }
    };
    match (job.include.as_slice(), job.exclude.as_slice()) {
        ([], []) => "none".to_owned(),
        ([], exclude) => list(exclude),
        (include, []) => format!("all but {}", list(include)),
        (include, exclude) => format!("all but {}; and also {}", list(include), list(exclude)),
    }
}

/// The mailboxes that no row of the table names, and why. `None` when each has a row.
fn without_a_row(run: &RunResult, most: usize, name: impl Fn(&str) -> String) -> Option<String> {
    let seen: HashSet<_> = run.results.folders.iter().map(|row| row.mailbox).collect();
    let rest = run.mailboxes.iter().filter(|row| !seen.contains(&row.id));
    let mut rest: Vec<_> = rest.collect();
    let more = match rest.len().saturating_sub(most) {
        0 => String::new(),
        more => format!(" and {more} more, see the CSV report"),
    };
    rest.truncate(most);
    let named = rest.iter().map(|row| {
        let why = match (row.started_at, row.status) {
            (None, _) => "not started in this run",
            (_, MailboxStatus::Completed) => "no folder that this migration covers",
            _ => "did not finish",
        };
        format!("{} ({why})", name(row.source.as_str()))
    });
    let named = named.collect::<Vec<_>>().join("; ");
    (!named.is_empty()).then(|| named + &more)
}

/// For the reader who compares the table with the live numbers.
fn missing_note(run: &RunResult) -> Option<String> {
    let which = match run.missing() {
        0 => return None,
        1 => "message that was".to_owned(),
        more => format!("{} messages that were", grouped(more)),
    };
    Some(format!(
        "Copied and Already there also count the {which} missing at the destination when it was checked."
    ))
}

/// `1,234,567`
pub(crate) fn grouped(number: i64) -> String {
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

/// The new address of a mailbox, when it is another one.
fn new_address(mailbox: &Mailbox) -> Option<&str> {
    let (source, dest) = (mailbox.source.as_str(), mailbox.dest.as_str());
    (!source.eq_ignore_ascii_case(dest)).then_some(dest)
}

#[cfg(test)]
pub(crate) mod sample {
    use emaigrator_core::{Account, ErrorCode, ProviderId, TenantId};
    use emaigrator_engine::{Counts, FolderResult, Results};
    use time::macros::datetime;
    use uuid::Uuid;

    use super::*;

    /// What people call the two providers.
    pub const WAY: [&str; 2] = ["IMAP", "Microsoft 365"];

    pub fn path(text: &str) -> FolderPath {
        FolderPath(text.split('/').map(str::to_owned).collect())
    }

    /// `counts`: copied, already there, failed. `live`: at the source, found, missing.
    pub fn folder(name: &str, counts: [i32; 3], live: Option<[i32; 3]>) -> FolderResult {
        let [migrated, skipped, failed] = counts;
        FolderResult {
            mailbox: Uuid::from_u128(1),
            source: path(name),
            dest: path(name),
            counts: Counts {
                total: migrated + skipped + failed,
                migrated,
                skipped,
                failed,
            },
            source_count: live.map(|live| live[0]),
            dest_found: live.map(|live| live[1]),
            dest_missing: live.map(|live| live[2]),
            error: None,
        }
    }

    pub fn refused(name: &str) -> FolderResult {
        let error = Some(ErrorCode::new("imap:command-no"));
        FolderResult {
            error,
            ..folder(name, [0; 3], None)
        }
    }

    pub fn mailbox(id: u128, source: &str, dest: &str) -> Mailbox {
        Mailbox {
            id: Uuid::from_u128(id),
            source: Account::parse(source).unwrap(),
            dest: Account::parse(dest).unwrap(),
            status: MailboxStatus::Completed,
            counts: Counts::default(),
            msgs_per_min: 0,
            current_folder: None,
            throttled_until: None,
            error_code: None,
            started_at: Some(datetime!(2026-12-27 04:53 UTC)),
            finished_at: Some(datetime!(2026-12-27 05:05 UTC)),
        }
    }

    /// One mailbox, IMAP to Microsoft 365, a run of 12 minutes.
    pub fn run(status: JobStatus, matched: Option<bool>, folders: Vec<FolderResult>) -> RunResult {
        let sum = |of: fn(&Counts) -> i32| folders.iter().map(|row| of(&row.counts)).sum();
        let counts = Counts {
            total: sum(|counts| counts.total),
            migrated: sum(|counts| counts.migrated),
            skipped: sum(|counts| counts.skipped),
            failed: sum(|counts| counts.failed),
        };
        let compared = folders.iter().any(|row| row.source_count.is_some());
        RunResult {
            job: Job {
                id: Uuid::from_u128(0x0193_e7a0_0000_7000_8000_0000_0000_0001),
                tenant: TenantId::new(Uuid::from_u128(1)).unwrap(),
                status,
                mode: Mode::Migrate,
                run_no: 1,
                preflight_no: 1,
                version: 1,
                from: Some(ProviderId::Imap),
                to: Some(ProviderId::Graph),
                is_batch: false,
                wizard_step: 7,
                include: vec![],
                exclude: vec![],
                since: None,
                before: None,
                store_subjects: false,
                keep_secrets_until: None,
                plan: None,
                error_code: None,
                created_at: datetime!(2026-12-27 04:00 UTC),
                started_at: Some(datetime!(2026-12-27 04:53 UTC)),
                finished_at: Some(datetime!(2026-12-27 05:06 UTC)),
                data_deleted_at: None,
                cancelling: false,
            },
            mailboxes: vec![mailbox(1, "a@example.com", "a@example.com")],
            results: Results {
                counts,
                folders,
                matched,
                checked_at: compared.then_some(datetime!(2026-12-27 05:05 UTC)),
                failures: vec![],
            },
            duration: Some(time::Duration::minutes(12)),
            records_go_at: None,
        }
    }

    /// The two folders of the plan: three messages failed.
    pub fn partial() -> RunResult {
        let inbox = folder("Inbox", [2180, 12, 3], Some([2195, 2192, 0]));
        let projects = folder("Projects/2026", [1000, 6, 0], Some([1006, 1006, 0]));
        run(JobStatus::Partial, Some(false), vec![inbox, projects])
    }
}

#[cfg(test)]
mod tests {
    use super::{sample::partial, *};

    #[test]
    fn each_end_has_the_words_of_the_page() {
        for (end, word) in [
            (JobStatus::Completed, "Complete"),
            (JobStatus::Partial, "Needs your decision"),
            (JobStatus::Failed, "Failed"),
            (JobStatus::Cancelled, "Cancelled"),
        ] {
            let mut job = partial().job;
            job.status = end;
            assert_eq!(status(&job), word);
        }
    }

    #[test]
    fn large_numbers_are_in_groups_of_three() {
        for (number, text) in [
            (0, "0"),
            (999, "999"),
            (1000, "1,000"),
            (123_456, "123,456"),
            (2_147_483_647, "2,147,483,647"),
        ] {
            assert_eq!(grouped(number), text);
        }
    }
}
