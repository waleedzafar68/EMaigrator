//! The sentences of the report. Somebody reads them years later, so each one is true in every state in which it stands.

use std::{collections::HashMap, fmt::Write};

use emaigrator_core::{FolderPath, JobStatus, MailboxStatus};
use emaigrator_engine::{FolderResult, Mailbox};
use time::UtcOffset;

use super::{grouped, has_dates, new_address, size};
use crate::{
    routes::results::{RunResult, moment},
    wire::explained,
};

pub(super) const LOOK: &str = "Mailboxes that need a look:";
pub(super) const MAIL_ONLY: &str =
    "Mail only. Contacts, calendars and mail rules are not part of it.";

/// What a run means, in the order of the sheet.
pub(crate) struct Verdict {
    /// Whether both sides match. It holds no name.
    pub answer: String,
    /// The folders that nobody could read at the source, with their rows.
    pub refused: Vec<String>,
    /// Only when the old mailbox has to stay.
    pub keep: Option<String>,
    pub reasons: Vec<String>,
    /// In a batch: every mailbox that is not proven, and why. The worst first.
    pub look: Vec<String>,
    pub advice: Vec<String>,
    /// When the job covers only a part of the mail.
    pub part: Option<String>,
}

impl Verdict {
    /// The answer again, for the sheet with the signature.
    pub fn again(&self) -> String {
        match self.answer.split_once(": ") {
            Some((short, why)) => {
                let (short, mut why) = (short.to_lowercase(), why.to_owned());
                if let Some(first) = why.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                format!("Result: {short}. {why}")
            }
            None => format!("Result: {}", self.answer),
        }
    }
}

/// "1 message", "1,200 messages"
fn some(count: i64, what: &str) -> String {
    let end = if count == 1 { "" } else { "s" };
    format!("{} {what}{end}", grouped(count))
}

fn has_ended(mailbox: &Mailbox) -> bool {
    matches!(
        mailbox.status,
        MailboxStatus::Completed | MailboxStatus::Partial
    )
}

/// Which mailboxes the report is about.
pub(super) fn whose(run: &RunResult, name: impl Fn(&str) -> String) -> String {
    let [one] = run.mailboxes.as_slice() else {
        return "Source means the old mailboxes, destination the new ones.".to_owned();
    };
    let source = name(one.source.as_str());
    match new_address(one) {
        Some(dest) => format!(
            "Source (the old mailbox): {source}. Destination (the new mailbox): {}.",
            name(dest)
        ),
        None => format!(
            "Mailbox: {source}, the same address at the source (the old mailbox) and the destination (the new mailbox)."
        ),
    }
}

impl RunResult {
    pub fn is_batch(&self) -> bool {
        self.mailboxes.len() > 1
    }

    fn sum(&self, of: impl Fn(&FolderResult) -> i32) -> i64 {
        self.results
            .folders
            .iter()
            .map(|row| i64::from(of(row)))
            .sum()
    }

    /// Copied messages that the check did not find at the destination.
    pub fn missing(&self) -> i64 {
        self.sum(|row| row.dest_missing.unwrap_or_default())
    }

    /// The sum of one of the live counts. `None` when a folder has no such number, or when folders are not in the list.
    pub fn total(&self, of: impl Fn(&FolderResult) -> Option<i32>) -> Option<i64> {
        self.results.matched?;
        let numbers = self.results.folders.iter();
        numbers.map(|row| of(row).map(i64::from)).sum()
    }

    /// ` (rows 1, 2, 3, 4, 5 and 7 more)`
    fn rows(&self, has: impl Fn(&FolderResult) -> bool) -> String {
        let rows = (1..).zip(&self.results.folders);
        let rows: Vec<_> = rows.filter(|(_, row)| has(row)).map(|(at, _)| at).collect();
        let named: Vec<_> = rows.iter().take(5).map(i32::to_string).collect();
        let more = match rows.len() - named.len() {
            0 => String::new(),
            more => format!(" and {} more", grouped(size(more))),
        };
        match rows.len() {
            0 => String::new(),
            1 => format!(" (row {})", named[0]),
            _ => format!(" (rows {}{more})", named.join(", ")),
        }
    }

    /// The folders that nobody could read at the source. In a batch with the address of the mailbox.
    fn refused(
        &self,
        name: impl Fn(&str) -> String,
        folder: impl Fn(&FolderPath) -> String,
    ) -> Vec<String> {
        let of = self.mailboxes.iter().map(|row| (row.id, &row.source));
        let of: HashMap<_, _> = of.collect();
        let rows = (1..).zip(&self.results.folders);
        let refused = rows.filter(|(_, row)| row.error.is_some());
        let named = refused.map(|(at, row)| {
            let owner = of.get(&row.mailbox).filter(|_| self.is_batch());
            let owner = owner.map_or_else(String::new, |owner| name(owner.as_str()) + ", ");
            format!("{} ({owner}row {at})", folder(&row.source))
        });
        named.collect()
    }

    fn answer(&self, refused: usize) -> String {
        let results = &self.results;
        let failed = i64::from(results.counts.failed);
        match results.matched {
            Some(true) => {
                "Every message that this migration covers is at the destination.".to_owned()
            }
            Some(false) if self.is_batch() => "Not every mailbox matches yet.".to_owned(),
            Some(false) => "The two mailboxes do not match yet.".to_owned(),
            None if refused > 0 => format!(
                "Not complete: {} could not be read at the source.",
                some(size(refused), "folder")
            ),
            None if self.is_empty() => "No folder was in the scope of this migration.".to_owned(),
            None if failed > 0 => format!(
                "Not complete: {} could not be copied, and not every folder was compared.",
                some(failed, "message")
            ),
            None => "Not checked: not every folder was compared.".to_owned(),
        }
    }

    /// The filters of the job fit no folder.
    pub fn is_empty(&self) -> bool {
        self.job.status == JobStatus::Completed && self.results.folders.is_empty()
    }

    /// `name` writes an address, `folder` a folder.
    pub fn verdict(
        &self,
        name: impl Fn(&str) -> String,
        folder: impl Fn(&FolderPath) -> String,
    ) -> Verdict {
        let refused = self.refused(&name, folder);
        let is_safe = self.results.matched == Some(true);
        let old = if self.is_batch() {
            "old mailboxes"
        } else {
            "old mailbox"
        };
        let mut advice = Vec::new();
        // The mailboxes of the list below a good result: only they had no folder.
        let untouched = self.mailboxes.iter().filter(|_| is_safe && self.is_batch());
        let untouched: Vec<_> = untouched.filter(|row| !self.has_rows(row)).collect();
        match untouched.as_slice() {
            [] => {}
            [one] => advice.push(format!(
                "Do not delete {} before you have checked it.",
                name(one.source.as_str())
            )),
            _ => {
                let text =
                    "Do not delete the old mailboxes in this list before you have checked them.";
                advice.push(text.to_owned());
            }
        }
        if let Some(at) = self.results.checked_at.map(moment) {
            let mut text = if self.results.matched.is_some() {
                format!("Checked on {at}. Mail that reached the {old} later is not in this result.")
            } else {
                format!("The folders with numbers were compared on {at} or later.")
            };
            if is_safe {
                let them = if self.is_batch() { "them" } else { "it" };
                _ = write!(text, " Look for new mail there before you delete {them}.");
            }
            advice.push(text);
        }
        if !is_safe {
            let next =
                "The results page in the program names the next step. Make a new report after it.";
            advice.push(next.to_owned());
        }
        let job = &self.job;
        let is_part = has_dates(job) || !job.include.is_empty() || !job.exclude.is_empty();
        Verdict {
            answer: self.answer(refused.len()),
            keep: (!is_safe).then(|| format!("Keep the {old} for now.")),
            reasons: self.reasons(refused.len()),
            look: if self.is_batch() { self.look(name) } else { vec![] },
            advice,
            part: is_part.then(|| {
                format!(
                    "This migration covers only this part of the mail. Check the rest yourself before you delete the {old}."
                )
            }),
            refused,
        }
    }

    fn has_rows(&self, mailbox: &Mailbox) -> bool {
        let mut folders = self.results.folders.iter();
        folders.any(|row| row.mailbox == mailbox.id)
    }

    fn reasons(&self, refused: usize) -> Vec<String> {
        let mut said = Vec::new();
        let failed = i64::from(self.results.counts.failed);
        if self.results.matched == Some(true) {
            let live = [
                self.total(|row| row.source_count),
                self.total(|row| row.dest_found),
            ];
            if let [Some(at_source), Some(found)] = live.map(|count| count.map(grouped)) {
                said.push(format!(
                    "In source: {at_source}. Found at destination: {found}. Failed: {}. Missing at destination: {}.",
                    grouped(failed),
                    grouped(self.missing())
                ));
            }
            return said;
        }
        if failed > 0 {
            let mut text = format!(
                "{} could not be copied{}.",
                some(failed, "message"),
                self.rows(|row| row.counts.failed > 0)
            );
            if let Some(at) = self.records_go_at {
                let day = at.to_offset(UtcOffset::UTC).date();
                let it = if failed == 1 { "it" } else { "them" };
                _ = write!(
                    text,
                    " The message log in the program lists {it} until the next run, at most until {} {} {}.",
                    day.day(),
                    day.month(),
                    day.year()
                );
            }
            said.push(text);
        }
        let missing = self.missing();
        if missing > 0 {
            let were = if missing == 1 {
                "was copied and is"
            } else {
                "were copied and are"
            };
            said.push(format!(
                "{} {were} not at the destination any more{}.",
                some(missing, "message"),
                self.rows(|row| row.dest_missing > Some(0))
            ));
        }
        // In a batch the list of the mailboxes says it.
        if let [one] = self.mailboxes.as_slice()
            && let Some(error) = one.error_code.as_ref().map(explained)
            && matches!(error.code.as_str(), "SOURCE_CHANGED" | "NOT_CHECKED")
        {
            said.push(error.diagnosis);
        }
        let earlier = "also include messages of an earlier run that this run did not look at.";
        let is_later = self.job.run_no > 1 && !self.results.folders.is_empty();
        if !self.mailboxes.iter().all(has_ended) {
            let open = "This run did not finish, so these numbers may not include every message.";
            said.push(open.to_owned());
            if is_later {
                said.push(format!("They can {earlier}"));
            }
        } else if refused > 0 && is_later {
            said.push(format!("These numbers can {earlier}"));
        }
        said
    }

    /// `b@old.com: did not finish, 3 messages could not be copied`
    fn look(&self, name: impl Fn(&str) -> String) -> Vec<String> {
        #[derive(Default)]
        struct Open {
            rows: usize,
            refused: usize,
            failed: i64,
            missing: i64,
        }
        let mut open: HashMap<_, Open> = HashMap::new();
        for row in &self.results.folders {
            let open = open.entry(row.mailbox).or_default();
            open.rows += 1;
            open.refused += usize::from(row.error.is_some());
            open.failed += i64::from(row.counts.failed);
            open.missing += i64::from(row.dest_missing.unwrap_or_default());
        }
        let mut found = Vec::new();
        for mailbox in &self.mailboxes {
            let of = open.remove(&mailbox.id).unwrap_or_default();
            let code = mailbox.error_code.as_ref().map(|code| explained(code).code);
            let has = |known: &str| code.as_deref() == Some(known);
            let started = mailbox.started_at.is_some();
            let ended = has_ended(mailbox);
            let at_destination = if of.missing == 1 { "is" } else { "are" };
            // The worst first.
            let why = [
                (started && !ended).then(|| {
                    if of.rows > 0 && self.job.run_no > 1 {
                        "did not finish, its numbers can include an earlier run".to_owned()
                    } else {
                        "did not finish".to_owned()
                    }
                }),
                (!started).then(|| "not started in this run".to_owned()),
                (of.refused > 0).then(|| {
                    let folders = some(size(of.refused), "folder");
                    format!("{folders} could not be read at the source")
                }),
                has("NOT_CHECKED")
                    .then(|| "a folder of the new mailbox could not be read".to_owned()),
                (of.failed > 0)
                    .then(|| format!("{} could not be copied", some(of.failed, "message"))),
                (of.missing > 0).then(|| {
                    let messages = some(of.missing, "message");
                    format!("{messages} {at_destination} missing at the destination")
                }),
                has("SOURCE_CHANGED").then(|| {
                    "mail arrived or was moved there after this run had listed it".to_owned()
                }),
                (started && ended && of.rows == 0).then(|| {
                    "no folder that this migration covers, so nothing was copied".to_owned()
                }),
            ];
            if let Some(worst) = why.iter().position(Option::is_some) {
                let why: Vec<_> = why.into_iter().flatten().collect();
                let name = name(mailbox.source.as_str());
                found.push((worst, format!("{name}: {}", why.join(", "))));
            }
        }
        found.sort_by_key(|(worst, _)| *worst);
        found.into_iter().map(|(_, text)| text).collect()
    }
}

#[cfg(test)]
mod tests {
    use emaigrator_core::ErrorCode;
    use time::macros::datetime;
    use uuid::Uuid;

    use super::{
        super::csv::verification_csv,
        super::sample::{WAY, folder, mailbox, partial, path, refused, run},
        *,
    };

    const CHECKED: &str = "Checked on 27 December 2026 at 05:05 UTC. Mail that reached the old mailbox later is not in this result.";
    const CHECKED_ALL: &str = "Checked on 27 December 2026 at 05:05 UTC. Mail that reached the old mailboxes later is not in this result.";
    const NUMBERS: &str =
        "The folders with numbers were compared on 27 December 2026 at 05:05 UTC or later.";
    const OPEN: &str = "This run did not finish, so these numbers may not include every message.";
    const KEEP: &str = "Keep the old mailbox for now.";
    const KEEP_ALL: &str = "Keep the old mailboxes for now.";
    const NEXT: &str =
        "The results page in the program names the next step. Make a new report after it.";

    /// All sentences in their order on the sheet.
    fn said(run: &RunResult) -> Vec<String> {
        let verdict = run.verdict(str::to_owned, ToString::to_string);
        let mut said = vec![verdict.answer];
        said.extend(verdict.refused);
        said.extend(verdict.keep);
        said.extend(verdict.reasons);
        said.extend(verdict.look);
        said.extend(verdict.advice);
        said.extend(verdict.part);
        said
    }

    fn again(run: &RunResult) -> String {
        run.verdict(str::to_owned, ToString::to_string).again()
    }

    fn full() -> FolderResult {
        folder("Inbox", [1, 0, 0], Some([1, 1, 0]))
    }

    fn with_code(id: u128, code: &str) -> Mailbox {
        let address = format!("m{id}@old.com");
        Mailbox {
            error_code: Some(ErrorCode::new(code)),
            ..mailbox(id, &address, &address)
        }
    }

    #[test]
    fn a_good_result_has_its_numbers() {
        let answer = "Every message that this migration covers is at the destination.";
        let numbers =
            "In source: 1. Found at destination: 1. Failed: 0. Missing at destination: 0.";
        let checked = format!("{CHECKED} Look for new mail there before you delete it.");
        let yes = || run(JobStatus::Completed, Some(true), vec![full()]);
        assert_eq!(said(&yes()), [answer, numbers, &checked]);
        assert_eq!(again(&yes()), format!("Result: {answer}"));
        let part = "This migration covers only this part of the mail. Check the rest yourself before you delete the old mailbox.";
        for limit in [
            |run: &mut RunResult| run.job.since = Some(datetime!(2026-01-01 00:00 UTC)),
            |run: &mut RunResult| run.job.before = Some(datetime!(2026-01-01 00:00 UTC)),
            |run: &mut RunResult| run.job.include = vec![path("Inbox")],
            |run: &mut RunResult| run.job.exclude = vec![path("Junk")],
        ] {
            let mut limited = yes();
            limit(&mut limited);
            assert_eq!(said(&limited), [answer, numbers, &checked, part]);
        }

        // Nothing was copied from the second one, whatever the answer is.
        let mut batch = yes();
        batch.mailboxes.push(mailbox(2, "b@old.com", "b@old.com"));
        batch.results.folders.push(FolderResult {
            mailbox: Uuid::from_u128(2),
            ..full()
        });
        let shown = verification_csv(&batch, WAY);
        assert!(
            !shown.contains(LOOK) && !shown.contains("Do not delete"),
            "{shown}"
        );
        batch.results.folders.pop();
        batch.mailboxes.pop();
        batch.results.folders[0].source_count = Some(1200);
        batch.mailboxes.push(mailbox(2, "b@old.com", "b@old.com"));
        batch.job.since = Some(datetime!(2026-01-01 00:00 UTC));
        let numbers =
            "In source: 1,200. Found at destination: 1. Failed: 0. Missing at destination: 0.";
        let empty = "no folder that this migration covers, so nothing was copied";
        let checked = format!("{CHECKED_ALL} Look for new mail there before you delete them.");
        let part = part.replace("old mailbox", "old mailboxes");
        let one = "Do not delete b@old.com before you have checked it.";
        let second = format!("b@old.com: {empty}");
        assert_eq!(
            said(&batch),
            [answer, numbers, &second, one, &checked, &part]
        );
        batch.mailboxes.push(mailbox(3, "c@old.com", "c@old.com"));
        let more = "Do not delete the old mailboxes in this list before you have checked them.";
        let third = format!("c@old.com: {empty}");
        assert_eq!(
            said(&batch),
            [answer, numbers, &second, &third, more, &checked, &part]
        );
    }

    #[test]
    fn a_bad_result_says_why_and_where() {
        let mut no = run(JobStatus::Partial, Some(false), vec![full()]);
        let answer = "The two mailboxes do not match yet.";
        assert_eq!(said(&no), [answer, KEEP, CHECKED, NEXT]);
        no.results.counts.failed = 1;
        no.results.folders[0].counts.failed = 1;
        no.results.folders[0].dest_missing = Some(1);
        let failed = "1 message could not be copied (row 1).";
        let missing = "1 message was copied and is not at the destination any more (row 1).";
        assert_eq!(said(&no), [answer, KEEP, failed, missing, CHECKED, NEXT]);
        no.records_go_at = Some(datetime!(2027-03-27 01:00 +3));
        let log = "The message log in the program lists";
        let until = "until the next run, at most until 26 March 2027.";
        assert_eq!(said(&no)[2], format!("{failed} {log} it {until}"));

        // Five rows at most.
        no.results.counts.failed = 1200;
        no.results.folders = vec![no.results.folders[0].clone(); 6];
        no.results.folders[1].counts.failed = 0;
        let failed =
            format!("1,200 messages could not be copied (rows 1, 3, 4, 5, 6). {log} them {until}");
        let missing = "6 messages were copied and are not at the destination any more (rows 1, 2, 3, 4, 5 and 1 more).";
        assert_eq!(said(&no), [answer, KEEP, &failed, missing, CHECKED, NEXT]);
        no.results.folders = vec![no.results.folders[0].clone(); 1205];
        let missing = "1,205 messages were copied and are not at the destination any more (rows 1, 2, 3, 4, 5 and 1,200 more).";
        assert_eq!(said(&no)[3], missing);

        // Without the advice to run it again: some jobs cannot.
        let mut no = run(JobStatus::Completed, Some(false), vec![full()]);
        no.mailboxes[0].error_code = Some(ErrorCode::new("engine:source-changed"));
        let changed = "New mail arrived in the source mailbox, or mail was moved there, after this run had listed it.";
        assert_eq!(said(&no), [answer, KEEP, changed, CHECKED, NEXT]);
        no.results.matched = None;
        no.mailboxes[0].error_code = Some(ErrorCode::new("engine:not-checked"));
        let answer = "Not checked: not every folder was compared.";
        let unread = "A folder of the new mailbox could not be read, so nobody knows whether every copy is there.";
        assert_eq!(said(&no), [answer, KEEP, unread, NUMBERS, NEXT]);
        assert_eq!(
            again(&no),
            "Result: not checked. Not every folder was compared."
        );
    }

    #[test]
    fn numbers_that_nobody_finished_say_so() {
        let mut stopped = partial();
        stopped.results.matched = None;
        let answer =
            "Not complete: 3 messages could not be copied, and not every folder was compared.";
        let failed = "3 messages could not be copied (row 1).";
        assert_eq!(said(&stopped), [answer, KEEP, failed, NUMBERS, NEXT]);
        let last = "Result: not complete. 3 messages could not be copied, and not every folder was compared.";
        assert_eq!(again(&stopped), last);
        for status in [MailboxStatus::Failed, MailboxStatus::Cancelled] {
            stopped.mailboxes[0].status = status;
            assert_eq!(said(&stopped), [answer, KEEP, failed, OPEN, NUMBERS, NEXT]);
        }
        stopped.job.run_no = 2;
        let earlier = "also include messages of an earlier run that this run did not look at.";
        let they = format!("They can {earlier}");
        assert_eq!(
            said(&stopped),
            [answer, KEEP, failed, OPEN, &they, NUMBERS, NEXT]
        );

        // A folder that this run could not read keeps the numbers of the run before.
        let mut second = run(JobStatus::Partial, None, vec![refused("A")]);
        let answer = "Not complete: 1 folder could not be read at the source.";
        assert_eq!(said(&second), [answer, "A (row 1)", KEEP, NEXT]);
        second.job.run_no = 2;
        let these = format!("These numbers can {earlier}");
        assert_eq!(said(&second), [answer, "A (row 1)", KEEP, &these, NEXT]);
        second.mailboxes[0].status = MailboxStatus::Failed;
        second.results.folders.clear();
        let answer = "Not checked: not every folder was compared.";
        assert_eq!(said(&second), [answer, KEEP, OPEN, NEXT]);

        let empty = run(JobStatus::Completed, None, vec![]);
        let answer = "No folder was in the scope of this migration.";
        assert_eq!(said(&empty), [answer, KEEP, NEXT]);
        let empty = run(JobStatus::Failed, None, vec![]);
        assert_eq!(
            said(&empty)[0],
            "Not checked: not every folder was compared."
        );
    }

    #[test]
    fn a_batch_names_each_mailbox_and_why() {
        let of = |id: u128, folder: FolderResult| FolderResult {
            mailbox: Uuid::from_u128(id),
            ..folder
        };
        let live = Some([4, 3, 2]);
        let mut job = run(
            JobStatus::Failed,
            None,
            vec![
                of(1, full()),
                of(2, folder("Inbox", [3, 0, 3], live)),
                of(3, full()),
                of(4, refused("A")),
                of(4, refused("B")),
                of(4, folder("C", [0, 0, 1], Some([1, 0, 1]))),
                of(6, folder("Inbox", [0, 5, 0], None)),
                of(8, full()),
            ],
        );
        job.mailboxes = vec![
            mailbox(1, "a@old.com", "a@new.com"),
            mailbox(2, "b@old.com", "b@new.com"),
            with_code(3, "engine:source-changed"),
            mailbox(4, "d@old.com", "d@new.com"),
            mailbox(5, "e@old.com", "e@new.com"),
            mailbox(6, "f@old.com", "f@new.com"),
            mailbox(7, "g@old.com", "g@new.com"),
            with_code(8, "engine:not-checked"),
        ];
        job.mailboxes[5].status = MailboxStatus::Failed;
        job.mailboxes[6].status = MailboxStatus::Failed;
        job.mailboxes[6].started_at = None;
        let look = |job: &RunResult| job.verdict(str::to_owned, ToString::to_string).look;
        let named = [
            "f@old.com: did not finish",
            "g@old.com: not started in this run",
            "d@old.com: 2 folders could not be read at the source, 1 message could not be copied, 1 message is missing at the destination",
            "m8@old.com: a folder of the new mailbox could not be read",
            "b@old.com: 3 messages could not be copied, 2 messages are missing at the destination",
            "m3@old.com: mail arrived or was moved there after this run had listed it",
            "e@old.com: no folder that this migration covers, so nothing was copied",
        ];
        assert_eq!(look(&job), named);
        job.job.run_no = 2;
        assert_eq!(
            look(&job)[0],
            "f@old.com: did not finish, its numbers can include an earlier run"
        );
        assert_eq!(look(&job)[1..], named[1..]);

        let said = said(&job);
        let answer = "Not complete: 2 folders could not be read at the source.";
        assert_eq!(
            said[..4],
            [
                answer,
                "A (d@old.com, row 4)",
                "B (d@old.com, row 5)",
                KEEP_ALL
            ]
        );
        // The list says it, with the address.
        assert!(
            !said
                .iter()
                .any(|text| text.starts_with("New mail") || text.starts_with("A folder of"))
        );
        assert_eq!(said.last().unwrap(), NEXT);
        job.results.matched = Some(false);
        job.results.folders.retain(|row| row.error.is_none());
        let answer = "Not every mailbox matches yet.";
        assert_eq!(
            job.verdict(str::to_owned, ToString::to_string).answer,
            answer
        );
    }

    #[test]
    fn whose_mail_it_was_stands_below_the_title() {
        let mut job = partial();
        job.mailboxes = vec![mailbox(1, "a@old.com", "a@new.com")];
        let both = "Source (the old mailbox): a@old.com. Destination (the new mailbox): a@new.com.";
        assert_eq!(whose(&job, str::to_owned), both);
        job.mailboxes = vec![mailbox(1, "A@old.com", "a@OLD.com")];
        let one = "Mailbox: A@old.com, the same address at the source (the old mailbox) and the destination (the new mailbox).";
        assert_eq!(whose(&job, str::to_owned), one);
        job.mailboxes.push(mailbox(2, "b@old.com", "b@old.com"));
        let many = "Source means the old mailboxes, destination the new ones.";
        assert_eq!(whose(&job, str::to_owned), many);
    }
}
