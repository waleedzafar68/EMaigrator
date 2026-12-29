//! What a job has done, as a file.

use emaigrator_core::{FolderPath, JobStatus, Mode, ProviderId};
use emaigrator_engine::{FolderResult, Job, Mailbox};
use time::OffsetDateTime;

use crate::{
    routes::results::RunResult,
    wire::{Explained, explained},
};
use verdict::{has_new_mail, some};

pub mod csv;
pub(crate) mod pdf;
mod verdict;

/// The words of the web app. A run can end without an error and still leave something open.
fn status(run: &RunResult) -> &'static str {
    match run.job.status {
        JobStatus::Completed if run.is_empty() => "Nothing was copied",
        JobStatus::Completed if run.is_safe() => "Complete",
        JobStatus::Completed | JobStatus::Partial => "Needs your attention",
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
    format!("{} of this migration ({kind})", job.run_no)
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

fn has_dates(job: &Job) -> bool {
    job.since.is_some() || job.before.is_some()
}

/// `name` writes a folder. After `most` folders of a list comes only how many more there are. An entry of a list takes
/// its folder and all below it.
fn covered(
    job: &Job,
    most: usize,
    name: impl Fn(&FolderPath) -> String,
) -> Vec<(&'static str, String)> {
    let list = |folders: &[FolderPath]| {
        let named: Vec<_> = folders.iter().take(most).map(&name).collect();
        let all = named.join("; ");
        let with = if folders.len() > 1 {
            "each with"
        } else {
            "with"
        };
        match folders.len() - named.len() {
            0 => format!("{all} ({with} all subfolders)"),
            more => format!(
                "{all} and {} more ({with} all subfolders), see the CSV report",
                grouped(size(more))
            ),
        }
    };
    let mut covered = Vec::new();
    if !job.include.is_empty() {
        covered.push(("Folders covered", format!("only {}", list(&job.include))));
    }
    if !job.exclude.is_empty() {
        covered.push(("Folders left out", list(&job.exclude)));
    }
    if covered.is_empty() {
        covered.push(("Folders left out", "none".to_owned()));
    }
    covered
}

/// The first names, and how many more there are. `rest` says where.
fn few(names: &[String], most: usize, rest: &str) -> Vec<String> {
    let mut few: Vec<_> = names.iter().take(most).cloned().collect();
    if let more @ 1.. = names.len() - few.len() {
        few.push(format!("and {} more{rest}", grouped(size(more))));
    }
    few
}

/// Each column with its meaning, as the engine counts it.
fn columns(job: &Job) -> [(&'static str, String); 6] {
    let dates = if has_dates(job) {
        " Only mail inside the dates that this migration covers."
    } else {
        ""
    };
    [
        ("Copied", "messages that this run copied to the destination.".to_owned()),
        (
            "Already there",
            "messages that were copied before this run, or that were found at the destination, so this run did not copy them again."
                .to_owned(),
        ),
        ("Failed", "messages that could not be copied.".to_owned()),
        (
            "In source",
            format!("the messages in the source folder when it was checked.{dates}"),
        ),
        (
            "Found at destination",
            "messages of this migration that were at the destination when it was checked. It can be more than In source: \
             mail that was deleted from the source after it was copied counts too."
                .to_owned(),
        ),
        (
            "Missing at destination",
            "messages that were copied and are still in the source folder, but were not at the destination any more when \
             it was checked."
                .to_owned(),
        ),
    ]
}

const COMMAND: &str =
    "Get-EXOMailboxFolderStatistics -Identity <address> | Format-Table FolderPath,ItemsInFolder";

/// How a person counts again without this program.
fn steps(job: &Job) -> Vec<&'static str> {
    let mut steps = vec![
        if has_dates(job) {
            "1. Old mailbox: count the messages in the folder in your mail program, with the same dates. Count single \
             messages, not conversations and not only unread ones. Compare with In source."
        } else {
            "1. Old mailbox: count the messages in the folder in your mail program. Count single messages, not \
             conversations and not only unread ones. Compare with In source."
        },
        "2. New mailbox: count the folder in the same way. Compare with Found at destination.",
    ];
    if job.to == Some(ProviderId::Graph) {
        steps.extend([
            "Administrators of Microsoft 365 can also sign in with Connect-ExchangeOnline and run this command with the \
             address of the new mailbox:",
            COMMAND,
        ]);
        if has_dates(job) {
            steps.push("The command counts mail of all dates.");
        }
    }
    steps.push(
        "Your count can be higher: it also has mail that was there before, mail that came later, and hidden items. \
         It can be lower if somebody moved or deleted mail.",
    );
    steps
}

/// What the reader needs who compares two columns of this table, and then what is worth knowing about messages that arrived.
fn table_notes(run: &RunResult) -> Vec<String> {
    let mut notes = column_notes(run);
    notes.extend(run.results.notes.iter().map(|(code, count)| {
        let Explained {
            diagnosis,
            suggestion,
            ..
        } = explained(code);
        let of = some(*count, "message");
        format!("Copied, with a change, {of}: {diagnosis} {suggestion}")
    }));
    notes
}

fn column_notes(run: &RunResult) -> Vec<String> {
    let mut notes = Vec::new();
    if run.not_copied() > 0 {
        let text = "Failed messages are not counted under Missing at destination.";
        notes.push(text.to_owned());
    }
    match run.to_compare() {
        0 => {}
        1 => notes.push("1 message to compare by hand is not counted under Failed.".to_owned()),
        more => notes.push(format!(
            "{} messages to compare by hand are not counted under Failed.",
            grouped(more)
        )),
    }
    if run.mailboxes.iter().any(has_new_mail) {
        let text = "Mail that arrived after this run had read the list of messages is not counted under Missing at destination.";
        notes.push(text.to_owned());
    }
    let which = match run.missing() {
        0 => return notes,
        1 => "message that was missing at the destination is".to_owned(),
        more => format!(
            "{} messages that were missing at the destination are",
            grouped(more)
        ),
    };
    notes.push(format!(
        "The {which} still counted under Copied or Already there."
    ));
    notes
}

/// In place of the sums of the check.
const NO_TOTAL: &str = "no total: not all compared";

/// Why a folder has no numbers of the check. `None`: it has them.
fn check(row: &FolderResult) -> Option<&'static str> {
    if row.error.is_some() {
        return Some("could not be read");
    }
    let live = [row.source_count, row.dest_found, row.dest_missing];
    live.contains(&None).then_some("not checked")
}

fn size(number: usize) -> i64 {
    i64::try_from(number).unwrap_or(i64::MAX)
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
    use emaigrator_core::{Account, ErrorCode, MailboxStatus, TenantId};
    use emaigrator_engine::{Counts, Results};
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
            to_compare: 0,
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
                notes: vec![],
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
    use time::macros::datetime;

    use super::{
        sample::{partial, run},
        *,
    };

    #[test]
    fn each_end_has_the_words_of_the_page() {
        for (end, matched, word) in [
            (JobStatus::Completed, Some(true), "Complete"),
            (JobStatus::Completed, Some(false), "Needs your attention"),
            (JobStatus::Completed, None, "Needs your attention"),
            (JobStatus::Partial, Some(false), "Needs your attention"),
            (JobStatus::Partial, None, "Needs your attention"),
            (JobStatus::Failed, None, "Failed"),
            (JobStatus::Cancelled, None, "Cancelled"),
        ] {
            let mut run = partial();
            run.job.status = end;
            run.results.matched = matched;
            assert_eq!(status(&run), word);
        }
        assert_eq!(
            status(&run(JobStatus::Completed, None, vec![])),
            "Nothing was copied"
        );
        assert_eq!(status(&run(JobStatus::Failed, None, vec![])), "Failed");
    }

    #[test]
    fn a_step_holds_only_for_the_job_that_it_is_about() {
        let mut job = partial().job;
        let dates = "with the same dates";
        assert_eq!(steps(&job).len(), 5);
        assert!(!steps(&job)[0].contains(dates));
        let other = "The command counts mail of all dates.";
        assert!(!steps(&job).contains(&other));
        assert_eq!(
            columns(&job)[3].1,
            "the messages in the source folder when it was checked."
        );
        job.before = Some(datetime!(2026-01-01 00:00 UTC));
        assert!(steps(&job)[0].contains(dates));
        assert_eq!(steps(&job)[3..5], [COMMAND, other]);
        assert!(
            columns(&job)[3]
                .1
                .ends_with(" Only mail inside the dates that this migration covers.")
        );
        // Only one destination has administrators with that command.
        job.to = Some(ProviderId::Imap);
        let steps = steps(&job);
        assert_eq!(steps.len(), 3);
        assert!(!steps.concat().contains("Microsoft"));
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
