//! The sentences of the report. Somebody reads them years later, so each one is true in every state in which it stands.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write,
};

use emaigrator_core::{ErrorCode, FolderPath, JobStatus, MailboxStatus};
use emaigrator_engine::{FolderResult, Job, Mailbox};
use time::UtcOffset;

use super::{few, grouped, has_dates, new_address, size};
use crate::{
    routes::results::{RunResult, moment},
    wire::explained,
};

pub(super) const MAIL_ONLY: &str =
    "Mail only. Contacts, calendars and mail rules are not part of it.";
const SOURCE_CHANGED: &str = "engine:source-changed";
const NOT_CHECKED: &str = "engine:not-checked";

/// What a run means, in the order of the sheet.
pub(crate) struct Verdict {
    /// Whether both sides match. It holds no name.
    pub answer: String,
    /// The folders that nobody could read at the source, with their rows.
    pub refused: Vec<String>,
    /// When the old mailbox may go: the job covers only a part of the mail.
    pub only_part: Option<String>,
    /// Only when the old mailbox has to stay.
    pub keep: Option<String>,
    pub next: Option<&'static str>,
    pub reasons: Vec<String>,
    /// "12 of 15 mailboxes need a look"
    pub count: String,
    /// In a batch: every mailbox that is not proven, and why. The worst first.
    pub look: Vec<String>,
    /// When the others may go: the mailboxes from which nothing was copied.
    pub untouched: Option<Untouched>,
    pub checked: Option<String>,
    /// `only_part` when it has to stay.
    pub part: Option<String>,
}

pub(crate) struct Untouched {
    /// Directly below the list, when all of the list is meant.
    pub these: Option<&'static str>,
    /// For any other place. `None` when there are too many to name them.
    named: Option<String>,
    counted: String,
}

impl Untouched {
    /// `can_name`: whether the place has room and signs for this text with names in it.
    pub fn elsewhere(&self, can_name: impl FnOnce(&str) -> bool) -> &str {
        let named = self.named.as_deref().filter(|text| can_name(text));
        named.unwrap_or(&self.counted)
    }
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
pub(super) fn some(count: i64, what: &str) -> String {
    let end = if count == 1 { "" } else { "s" };
    format!("{} {what}{end}", grouped(count))
}

/// "a, b and c"
fn joined(parts: &[String]) -> String {
    match parts {
        [first @ .., last] if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        _ => parts.concat(),
    }
}

fn has_ended(mailbox: &Mailbox) -> bool {
    matches!(
        mailbox.status,
        MailboxStatus::Completed | MailboxStatus::Partial
    )
}

/// The check has no numbers of this folder, although the source gave it. In a mailbox that has ended there is one
/// reason for it: a folder of the new mailbox could not be read.
fn is_unread(row: &FolderResult) -> bool {
    row.error.is_none() && row.source_count.is_none()
}

/// The failed messages of a folder but those that a person has to compare.
pub(super) fn not_copied(row: &FolderResult) -> i32 {
    (row.counts.failed - row.to_compare).max(0)
}

pub(super) fn has_new_mail(mailbox: &Mailbox) -> bool {
    let code = mailbox.error_code.as_ref();
    code.is_some_and(|code| code.as_str() == SOURCE_CHANGED)
}

/// The folder that the new mailbox refused. The run ended there.
fn refused_at(mailbox: &Mailbox) -> Option<&FolderPath> {
    let folder = mailbox.current_folder.as_ref();
    folder.filter(|_| mailbox.status == MailboxStatus::Failed)
}

fn is_too_large(code: &str) -> bool {
    code.ends_with("MESSAGE_TOO_LARGE")
}

/// Only a person can bring such a message over or decide to leave it. The page has the same codes.
fn is_for_hand(code: &str) -> bool {
    const OTHERS: [&str; 7] = [
        "GRAPH_MESSAGE_UNREADABLE",
        "GRAPH_VIRUS_FOUND",
        "GRAPH_RECIPIENT_INVALID",
        "GRAPH_DETAIL_REFUSED",
        "GRAPH_REQUEST_NOT_UNDERSTOOD",
        "IMAP_CANNOT_ADD_ATTACHMENT",
        "GMAIL_CANNOT_ADD_ATTACHMENT",
    ];
    is_too_large(code) || OTHERS.contains(&code)
}

/// Which mailboxes the report is about.
pub(super) fn whose(run: &RunResult, name: impl Fn(&str) -> String) -> String {
    let [one] = run.mailboxes.as_slice() else {
        // Else the list says how many there are.
        let count = if run.look(name, ToString::to_string).is_empty() {
            grouped(size(run.mailboxes.len())) + " "
        } else {
            String::new()
        };
        return format!("Source means the {count}old mailboxes, destination the new ones.");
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

/// What somebody signs.
pub(super) fn signed(run: &RunResult, name: impl Fn(&str) -> String) -> String {
    let about = match run.mailboxes.as_slice() {
        [one] => match new_address(one) {
            Some(dest) => format!(
                "the move from {} to {}",
                name(one.source.as_str()),
                name(dest)
            ),
            None => format!("the mailbox {}", name(one.source.as_str())),
        },
        all => format!("{} mailboxes", grouped(size(all.len()))),
    };
    format!("I have read this report on {about} and its result.")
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

    /// Failed messages whose copy is there or may be there: a person has to compare.
    pub fn to_compare(&self) -> i64 {
        self.sum(|row| row.to_compare)
    }

    /// The other failed ones.
    pub fn not_copied(&self) -> i64 {
        (i64::from(self.results.counts.failed) - self.to_compare()).max(0)
    }

    /// The sum of one of the live counts. `None` when a folder has no such number, or when folders are not in the list.
    pub fn total(&self, of: impl Fn(&FolderResult) -> Option<i32>) -> Option<i64> {
        self.results.matched?;
        let numbers = self.results.folders.iter();
        numbers.map(|row| of(row).map(i64::from)).sum()
    }

    /// "The failed messages are in rows 1, 2, 3, 4, 5 and 7 more." The two stand around "message".
    fn where_are(
        &self,
        [before, after]: [&str; 2],
        count: i64,
        has: impl Fn(&FolderResult) -> bool,
    ) -> Option<String> {
        let rows = (1..).zip(&self.results.folders);
        let rows: Vec<_> = rows.filter(|(_, row)| has(row)).map(|(at, _)| at).collect();
        let named: Vec<_> = rows.iter().take(5).map(i32::to_string).collect();
        let more = match rows.len() - named.len() {
            0 => String::new(),
            more => format!(" and {} more", grouped(size(more))),
        };
        let (end, are) = if count == 1 { ("", "is") } else { ("s", "are") };
        let of = if rows.len() == 1 { "row" } else { "rows" };
        let text = format!(
            "The {before}message{end}{after} {are} in {of} {}{more}.",
            named.join(", ")
        );
        (!rows.is_empty()).then_some(text)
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

    /// New mailboxes that got the mail of more than one old mailbox, with these. The check cannot always tell apart mail
    /// that two of them had.
    fn shared(&self) -> Vec<Vec<&Mailbox>> {
        let mut into: BTreeMap<String, Vec<_>> = BTreeMap::new();
        for mailbox in self.mailboxes.iter().filter(|row| row.counts.total > 0) {
            let dest = mailbox.dest.as_str().to_ascii_lowercase();
            into.entry(dest).or_default().push(mailbox);
        }
        into.into_values().filter(|all| all.len() > 1).collect()
    }

    /// Every copy is there, and nothing makes the check doubtful.
    pub fn is_safe(&self) -> bool {
        self.results.matched == Some(true) && self.shared().is_empty()
    }

    /// Whether each message that could not be copied has a code of this kind.
    fn failed_are_all(&self, are: fn(&str) -> bool) -> bool {
        let failures = self.results.failures.iter();
        let of = failures.filter(|(code, _)| are(&explained(code).code));
        of.map(|(_, count)| count).sum::<i64>() == self.not_copied()
    }

    /// Nothing is open but what a person has to do: a new run ends the same way. The rule of the page.
    fn is_by_hand(&self) -> bool {
        let results = &self.results;
        if results.matched == Some(true) {
            return !self.is_safe();
        }
        results.matched == Some(false)
            && results.counts.failed > 0
            && self.failed_are_all(is_for_hand)
            && self.missing() == 0
            && self.mailboxes.iter().all(|row| row.error_code.is_none())
    }

    fn answer(&self, refused: usize) -> String {
        let facts = self.facts(refused);
        match (self.to_compare(), &*facts) {
            (0, _) => facts,
            (count, "Not complete.") => {
                format!(
                    "Not complete: {} to compare by hand.",
                    some(count, "message")
                )
            }
            (count, _) => format!("{facts} {} to compare by hand.", some(count, "message")),
        }
    }

    /// Without the messages to compare: their copies are there or may be there.
    fn facts(&self, refused: usize) -> String {
        const PART: &str = "not every folder was compared";
        let (matched, missing) = (self.results.matched, self.missing());
        let failed = self.not_copied();
        if matched == Some(true) && !self.is_safe() {
            return "The check found a copy of every message, but it cannot always tell apart mail that more than one of the old mailboxes had.".to_owned();
        }
        if matched == Some(true) {
            return "Every message that this migration covers is at the destination.".to_owned();
        }
        if matched.is_none() && self.is_empty() {
            let Job {
                include, exclude, ..
            } = &self.job;
            // Else a folder that fits came during the run.
            let fits_none = !self.mailboxes.iter().any(has_new_mail);
            return if fits_none && !(include.is_empty() && exclude.is_empty()) {
                let old = if self.is_batch() {
                    "mailboxes"
                } else {
                    "mailbox"
                };
                format!("No folder in the old {old} fits the folders that you chose.")
            } else {
                "This migration covered no folder.".to_owned()
            };
        }
        if self.is_by_hand() && failed > 0 && self.failed_are_all(is_too_large) {
            let were = if failed == 1 { "was" } else { "were" };
            let messages = some(failed, "message");
            return format!("Not complete: {messages} {were} too large to copy.");
        }
        let mut facts = Vec::new();
        if refused > 0 {
            let folders = some(size(refused), "folder");
            facts.push(format!("{folders} could not be read at the source"));
        }
        if failed > 0 {
            facts.push(format!("{} could not be copied", some(failed, "message")));
        }
        if missing > 0 {
            let messages = if failed > 0 {
                grouped(missing)
            } else {
                some(missing, "message")
            };
            let are = if missing == 1 { "is" } else { "are" };
            facts.push(format!("{messages} {are} missing at the destination"));
        }
        if matched.is_none() && refused == 0 {
            if facts.is_empty()
                && let Some(stopped) = self.stopped()
            {
                return stopped;
            }
            if facts.is_empty() {
                return format!("Not checked: {PART}.");
            }
            facts.push(PART.to_owned());
        }
        // Beside another fact it stands among the reasons.
        if facts.is_empty() {
            let changed = self.mailboxes.iter().filter(|row| has_new_mail(row));
            facts.extend(match (changed.count(), self.is_batch()) {
                // The engine always has a reason.
                (0, _) => None,
                (_, false) => Some("the old mailbox changed during the run".to_owned()),
                (1, true) => Some("1 old mailbox changed during the run".to_owned()),
                (more, true) => Some(format!(
                    "{} old mailboxes changed during the run",
                    grouped(size(more))
                )),
            });
        }
        if facts.is_empty() {
            return "Not complete.".to_owned();
        }
        format!("Not complete: {}.", joined(&facts))
    }

    /// The headline when a mailbox failed. One that never began stands in the list.
    fn stopped(&self) -> Option<String> {
        let has_failed = |row: &Mailbox| row.status == MailboxStatus::Failed;
        if self.job.status != JobStatus::Failed && !self.mailboxes.iter().any(has_failed) {
            return None;
        }
        let stopped = self.mailboxes.iter();
        let stopped = stopped.filter(|row| row.started_at.is_some() && !has_ended(row));
        let of = match stopped.count() {
            0 => String::new(),
            _ if !self.is_batch() => String::new(),
            1 => " for 1 mailbox".to_owned(),
            more => format!(" for {} mailboxes", grouped(size(more))),
        };
        Some(format!("Not complete: the run stopped before its end{of}."))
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
        let refused = self.refused(&name, &folder);
        let is_safe = self.is_safe();
        let is_by_hand = self.is_by_hand();
        let may_go = is_safe || is_by_hand;
        let (old, them) = if self.is_batch() {
            ("old mailboxes", "them")
        } else {
            ("old mailbox", "it")
        };
        let look = self.look(&name, &folder);
        let count = format!(
            "{} of {} mailboxes need{} a look",
            grouped(size(look.len())),
            grouped(size(self.mailboxes.len())),
            if look.len() == 1 { "s" } else { "" }
        );
        let checked = self.results.checked_at.map(moment).map(|at| {
            if self.results.matched.is_none() {
                return format!(
                    "The folders with a number under \"In source\" were compared on {at} or later."
                );
            }
            let look = if may_go {
                format!(
                    " Before you delete {them}, make sure that new mail for your domain no longer goes there, and look for new mail in {them}."
                )
            } else {
                String::new()
            };
            format!(
                "Checked on {at}. Mail that reached the {old} later is not in this result.{look}"
            )
        });
        let job = &self.job;
        let is_part = has_dates(job) || !job.include.is_empty() || !job.exclude.is_empty();
        let rest = format!("Check the rest yourself before you delete the {old}.");
        Verdict {
            answer: self.answer(refused.len()),
            only_part: (is_part && may_go)
                .then(|| format!("Only a part of the mail is covered. {rest}")),
            keep: if is_by_hand {
                Some(self.keep_until(old))
            } else {
                (!is_safe).then(|| format!("Keep the {old} for now."))
            },
            next: if !may_go {
                Some(
                    "The results page in the program names the next step. After the next run, make a new report.",
                )
            } else if self.to_compare() > 0 {
                Some("The results page in the program says how to compare.")
            } else {
                None
            },
            reasons: self.reasons(refused.len(), &name, &folder),
            untouched: self
                .untouched(&name, &count)
                .filter(|_| may_go)
                .map(|open| Untouched {
                    these: open.these.filter(|_| is_safe),
                    ..open
                }),
            count,
            look,
            checked,
            part: (is_part && !may_go)
                .then(|| format!("This migration covers only this part of the mail. {rest}")),
            refused,
        }
    }

    /// What a person has to do before the old mailbox may go, when no other run helps.
    fn keep_until(&self, old: &str) -> String {
        let save = match (self.not_copied(), self.failed_are_all(is_too_large)) {
            (0, _) => None,
            (1, true) => {
                Some("saved the message that was too large to copy or left it out".to_owned())
            }
            (_, true) => {
                Some("saved the messages that were too large to copy or left them out".to_owned())
            }
            (more, false) => Some(format!(
                "done what the results page says about the {} that could not be copied",
                if more == 1 {
                    "message".to_owned()
                } else {
                    some(more, "message")
                }
            )),
        };
        let compare = match self.to_compare() {
            0 => None,
            1 => Some("compared the message by hand and nothing is missing".to_owned()),
            more => Some(format!(
                "compared the {} messages by hand and nothing is missing",
                grouped(more)
            )),
        };
        let shared = (!self.shared().is_empty()).then(|| {
            "compared by hand the mail that more than one of them had and nothing is missing"
                .to_owned()
        });
        let work: Vec<_> = save.into_iter().chain(compare).chain(shared).collect();
        format!(
            "Keep the {old} until you have {}.",
            work.join(", and until you have ")
        )
    }

    /// The mailboxes of a batch that ended well without any folder.
    fn untouched(&self, name: impl Fn(&str) -> String, count: &str) -> Option<Untouched> {
        let mailboxes = self.mailboxes.iter().filter(|_| self.is_batch());
        let rows: HashSet<_> = self.results.folders.iter().map(|row| row.mailbox).collect();
        let open = mailboxes.filter(|row| has_ended(row) && !rows.contains(&row.id));
        let names: Vec<_> = open.map(|row| name(row.source.as_str())).collect();
        let (these, it, end) = match names.len() {
            0 => return None,
            1 => ("Keep this mailbox for now.", "it", ""),
            _ => ("Keep these mailboxes for now.", "them", "es"),
        };
        let keep = format!(
            "Keep {} old mailbox{end} for now",
            grouped(size(names.len()))
        );
        Some(Untouched {
            these: Some(these),
            named: (names.len() < 4).then(|| format!("{keep}: {}.", names.join(", "))),
            counted: format!("{keep}. The report names {it} under \"{count}\"."),
        })
    }

    /// What the check cannot tell of two old mailboxes in one new one, and what a person does about it.
    fn shared_text(&self, name: impl Fn(&str) -> String) -> Option<String> {
        let into = self.shared().into_iter().map(|all| {
            let from: Vec<_> = all.iter().map(|row| name(row.source.as_str())).collect();
            let from = few(&from, 3, "").join(", ");
            format!("{} (from {from})", name(all[0].dest.as_str()))
        });
        let into: Vec<_> = into.collect();
        (!into.is_empty()).then(|| {
            let into = few(&into, 3, "").join(", ");
            format!("More than one old mailbox went into {into}. A message that was in more than one of them can be missing there, or be without its attachments, and this report cannot always see it. In the old mailboxes, look for mail that was sent to more than one of these addresses, or from one of them to another. Find each message in the new mailbox and compare the attachments. Copy by hand what is missing.")
        })
    }

    fn reasons(
        &self,
        refused: usize,
        name: impl Fn(&str) -> String,
        folder: impl Fn(&FolderPath) -> String,
    ) -> Vec<String> {
        let mut said = Vec::new();
        let shared = self.shared_text(name);
        let failed = self.not_copied();
        if self.results.matched == Some(true) {
            let live = [
                self.total(|row| row.source_count),
                self.total(|row| row.dest_found),
            ];
            if let [Some(at_source), Some(found)] = live {
                let more = if found > at_source {
                    " Found is higher because mail that is no longer in the source folder, or that the old server has numbered anew, is still counted."
                } else {
                    ""
                };
                said.push(format!(
                    "In source: {}. Found at destination: {}. Failed: {}. Missing at destination: {}.{more}",
                    grouped(at_source),
                    grouped(found),
                    grouped(failed),
                    grouped(self.missing())
                ));
            }
            said.extend(shared);
            return said;
        }
        let compare = self.to_compare();
        let failing = self.where_are(["failed ", ""], failed, |row| not_copied(row) > 0);
        let comparing = ["", " to compare by hand"];
        let comparing = self.where_are(comparing, compare, |row| row.to_compare > 0);
        // Else the advice to keep the mailbox says it.
        let needs_end = !self.is_by_hand();
        let copied: fn(&str) -> String = |it| {
            format!(
                "When you have done what the results page says about {it}, this point is done. The results page cannot see this, so its warning stays."
            )
        };
        let compared: fn(&str) -> String = |it| {
            format!(
                "When you have compared {it} and nothing is missing, this point is done. The results page cannot see this, so its warning stays."
            )
        };
        let has_end = needs_end && self.failed_are_all(is_for_hand);
        for (count, text, end) in [
            (failed, failing, has_end.then_some(copied)),
            (compare, comparing, needs_end.then_some(compared)),
        ] {
            if count == 0 {
                continue;
            }
            let it = if count == 1 { "it" } else { "them" };
            let mut text = text.unwrap_or_default();
            if let Some(at) = self.records_go_at {
                let day = at.to_offset(UtcOffset::UTC).date();
                _ = write!(
                    text,
                    " The message log in the program lists {it} until the next run, at most until {} {} {}.",
                    day.day(),
                    day.month(),
                    day.year()
                );
            }
            said.push(text.trim_start().to_owned());
            said.extend(end.map(|say| say(it)));
        }
        let missing = self.missing();
        said.extend(self.where_are(["missing ", ""], missing, |row| row.dest_missing > Some(0)));
        said.extend(shared);
        // In a batch the list of the mailboxes says it.
        if let [one] = self.mailboxes.as_slice() {
            if let Some(path) = refused_at(one) {
                let folder = folder(path);
                said.push(format!("The new mailbox did not take a folder, and the run ended there. Folder in the new mailbox: {folder}."));
            }
            if has_new_mail(one) {
                said.push(explained(&ErrorCode::new(SOURCE_CHANGED)).diagnosis);
            }
            if has_ended(one) && self.results.folders.iter().any(is_unread) {
                said.push(explained(&ErrorCode::new(NOT_CHECKED)).diagnosis);
            }
        }
        let is_later = self.job.run_no > 1 && !self.results.folders.is_empty();
        let is_open = !self.mailboxes.iter().all(has_ended);
        if is_open {
            let open = "This run did not finish, so the numbers in the table may not include every message.";
            said.push(open.to_owned());
        }
        if is_later && (is_open || refused > 0) {
            let earlier = "The numbers in the table can also include messages of an earlier run that this run did not look at.";
            said.push(earlier.to_owned());
        }
        said.retain(|text| !text.is_empty());
        said
    }

    /// `b@old.com: did not finish, 3 messages could not be copied`
    fn look(
        &self,
        name: impl Fn(&str) -> String,
        folder: impl Fn(&FolderPath) -> String,
    ) -> Vec<String> {
        #[derive(Default)]
        struct Open {
            rows: usize,
            refused: usize,
            unread: usize,
            failed: i64,
            compare: i64,
            missing: i64,
        }
        if !self.is_batch() {
            return Vec::new();
        }
        let mut open: HashMap<_, Open> = HashMap::new();
        for row in &self.results.folders {
            let open = open.entry(row.mailbox).or_default();
            open.rows += 1;
            open.refused += usize::from(row.error.is_some());
            open.unread += usize::from(is_unread(row));
            open.failed += i64::from(not_copied(row));
            open.compare += i64::from(row.to_compare);
            open.missing += i64::from(row.dest_missing.unwrap_or_default());
        }
        let is_large = self.is_by_hand() && self.failed_are_all(is_too_large);
        let shared: HashSet<_> = self
            .shared()
            .into_iter()
            .flatten()
            .map(|row| row.id)
            .collect();
        let mut found = Vec::new();
        for mailbox in &self.mailboxes {
            let of = open.remove(&mailbox.id).unwrap_or_default();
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
                refused_at(mailbox).map(|path| {
                    format!("the new mailbox did not take the folder {}", folder(path))
                }),
                (!started).then(|| "not started in this run".to_owned()),
                (of.refused > 0).then(|| {
                    let folders = some(size(of.refused), "folder");
                    format!("{folders} could not be read at the source")
                }),
                (ended && of.unread > 0)
                    .then(|| "a folder of the new mailbox could not be read".to_owned()),
                (of.failed > 0).then(|| {
                    let why = match (is_large, of.failed) {
                        (true, 1) => "was too large to copy",
                        (true, _) => "were too large to copy",
                        _ => "could not be copied",
                    };
                    format!("{} {why}", some(of.failed, "message"))
                }),
                (of.missing > 0).then(|| {
                    let messages = some(of.missing, "message");
                    format!("{messages} {at_destination} missing at the destination")
                }),
                (of.compare > 0)
                    .then(|| format!("{} to compare by hand", some(of.compare, "message"))),
                has_new_mail(mailbox).then(|| {
                    "changed after this run had read its list of messages, for example by new mail"
                        .to_owned()
                }),
                // Else a folder in scope came during the run, and another run copies it.
                (started && ended && of.rows == 0 && !has_new_mail(mailbox)).then(|| {
                    "no folder that this migration covers, so nothing was copied".to_owned()
                }),
                shared
                    .contains(&mailbox.id)
                    .then(|| "went into the same new mailbox as another one".to_owned()),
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
    use emaigrator_core::{ERROR_RULES, ErrorCode, RemediationAction};
    use time::macros::datetime;
    use uuid::Uuid;

    use super::{
        super::csv::verification_csv,
        super::sample::{WAY, folder, mailbox, partial, path, refused, run},
        *,
    };

    const GOOD: &str = "Every message that this migration covers is at the destination.";
    const OPEN: &str =
        "This run did not finish, so the numbers in the table may not include every message.";
    const EARLIER: &str = "The numbers in the table can also include messages of an earlier run that this run did not look at.";
    const KEEP: &str = "Keep the old mailbox for now.";
    const KEEP_ALL: &str = "Keep the old mailboxes for now.";
    const NEXT: &str = "The results page in the program names the next step. After the next run, make a new report.";
    const CHANGED: &str = "The old mailbox changed after this run had read its list of messages: for example, new mail arrived, or mail or a folder was moved. Some of its mail may not be in the new mailbox yet.";
    const UNREAD: &str = "A folder of the new mailbox could not be read, so nobody knows whether every copy is there.";
    const NUMBERS: &str = r#"The folders with a number under "In source" were compared on 27 December 2026 at 05:05 UTC or later."#;

    fn checked(old: &str) -> String {
        format!(
            "Checked on 27 December 2026 at 05:05 UTC. Mail that reached the {old} later is not in this result."
        )
    }

    /// All sentences about the result, in their order in the file.
    fn said(run: &RunResult) -> Vec<String> {
        let text = verification_csv(run, WAY);
        let mut read = ::csv::ReaderBuilder::new();
        let mut read = read
            .has_headers(false)
            .flexible(true)
            .from_reader(text.as_bytes());
        let lines = read.records().map(Result::unwrap);
        let lines = lines.skip_while(|line| &line[0] != "Result");
        let lines = lines.take_while(|line| &line[0] != "Status in the program");
        let lines =
            lines.filter(|line| ["Result", ""].contains(&&line[0]) && &line[1] != MAIL_ONLY);
        lines.map(|line| line[1].to_owned()).collect()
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
        let numbers =
            "In source: 1. Found at destination: 1. Failed: 0. Missing at destination: 0.";
        let look = format!(
            "{} Before you delete it, make sure that new mail for your domain no longer goes there, and look for new mail in it.",
            checked("old mailbox")
        );
        let yes = || run(JobStatus::Completed, Some(true), vec![full()]);
        assert_eq!(said(&yes()), [GOOD, numbers, &look]);
        assert_eq!(again(&yes()), format!("Result: {GOOD}"));
        let mut deleted = yes();
        deleted.results.folders[0].dest_found = Some(2);
        let more = "In source: 1. Found at destination: 2. Failed: 0. Missing at destination: 0. Found is higher because mail that is no longer in the source folder, or that the old server has numbered anew, is still counted.";
        assert_eq!(said(&deleted), [GOOD, more, &look]);
        // Nobody deletes the old mailbox because a part of it was copied.
        let part = "Only a part of the mail is covered. Check the rest yourself before you delete the old mailbox.";
        for limit in [
            |run: &mut RunResult| run.job.since = Some(datetime!(2026-01-01 00:00 UTC)),
            |run: &mut RunResult| run.job.before = Some(datetime!(2026-01-01 00:00 UTC)),
            |run: &mut RunResult| run.job.include = vec![path("Inbox")],
            |run: &mut RunResult| run.job.exclude = vec![path("Junk")],
        ] {
            let mut limited = yes();
            limit(&mut limited);
            assert_eq!(said(&limited), [GOOD, part, numbers, &look]);
        }
    }

    #[test]
    fn a_good_batch_says_which_mailboxes_have_to_stay() {
        let look = format!(
            "{} Before you delete them, make sure that new mail for your domain no longer goes there, and look for new mail in them.",
            checked("old mailboxes")
        );
        let mut batch = run(JobStatus::Completed, Some(true), vec![full()]);
        batch.mailboxes.push(mailbox(2, "b@old.com", "b@old.com"));
        batch.results.folders.push(FolderResult {
            mailbox: Uuid::from_u128(2),
            ..full()
        });
        let numbers =
            "In source: 2. Found at destination: 2. Failed: 0. Missing at destination: 0.";
        assert_eq!(said(&batch), [GOOD, numbers, &look]);
        // Nothing was copied from the second one, whatever the answer is.
        batch.results.folders.pop();
        batch.results.folders[0].source_count = Some(1200);
        batch.results.folders[0].dest_found = Some(1200);
        batch.job.since = Some(datetime!(2026-01-01 00:00 UTC));
        let part = "Only a part of the mail is covered. Check the rest yourself before you delete the old mailboxes.";
        let numbers =
            "In source: 1,200. Found at destination: 1,200. Failed: 0. Missing at destination: 0.";
        let empty = "no folder that this migration covers, so nothing was copied";
        let one = "Keep this mailbox for now.";
        let second = format!("b@old.com: {empty}");
        let head = "1 of 2 mailboxes needs a look:";
        assert_eq!(
            said(&batch),
            [GOOD, part, numbers, head, &second, one, &look]
        );
        batch.mailboxes.push(mailbox(3, "c@old.com", "c@old.com"));
        let more = "Keep these mailboxes for now.";
        let third = format!("c@old.com: {empty}");
        let head = "2 of 3 mailboxes need a look:";
        assert_eq!(
            said(&batch),
            [GOOD, part, numbers, head, &second, &third, more, &look]
        );
        // Below a bad result every old mailbox has to stay, not only these.
        batch.results.matched = Some(false);
        for listed in [2, 1] {
            batch.mailboxes.truncate(1 + listed);
            let said = said(&batch);
            assert!(said.contains(&KEEP_ALL.to_owned()));
            assert!(!said.iter().any(|text| text == one || text == more));
        }
    }

    #[test]
    fn a_bad_result_says_why_and_where() {
        let checked = checked("old mailbox");
        let mut no = run(JobStatus::Partial, Some(false), vec![full()]);
        no.results.counts.failed = 1;
        no.results.folders[0].counts.failed = 1;
        no.results.folders[0].dest_missing = Some(1);
        let answer =
            "Not complete: 1 message could not be copied and 1 is missing at the destination.";
        let failed = "The failed message is in row 1.";
        let missing = "The missing message is in row 1.";
        assert_eq!(said(&no), [answer, KEEP, NEXT, failed, missing, &checked]);
        assert_eq!(
            again(&no),
            "Result: not complete. 1 message could not be copied and 1 is missing at the destination."
        );
        no.records_go_at = Some(datetime!(2027-03-27 01:00 +3));
        let log = "The message log in the program lists";
        let until = "until the next run, at most until 26 March 2027.";
        assert_eq!(said(&no)[3], format!("{failed} {log} it {until}"));

        // Five rows at most.
        no.results.counts.failed = 1200;
        no.results.folders = vec![no.results.folders[0].clone(); 6];
        no.results.folders[1].counts.failed = 0;
        let answer = "Not complete: 1,200 messages could not be copied and 6 are missing at the destination.";
        let failed = format!("The failed messages are in rows 1, 3, 4, 5, 6. {log} them {until}");
        let missing = "The missing messages are in rows 1, 2, 3, 4, 5 and 1 more.";
        assert_eq!(said(&no), [answer, KEEP, NEXT, &failed, missing, &checked]);
        no.results.folders = vec![no.results.folders[0].clone(); 1205];
        let missing = "The missing messages are in rows 1, 2, 3, 4, 5 and 1,200 more.";
        assert_eq!(said(&no)[4], missing);
        no.results.counts.failed = 0;
        assert_eq!(
            said(&no)[0],
            "Not complete: 1,205 messages are missing at the destination."
        );

        // Without the advice to run it again: some jobs cannot.
        let mut no = run(JobStatus::Completed, Some(false), vec![full()]);
        no.mailboxes[0].error_code = Some(ErrorCode::new("engine:source-changed"));
        let answer = "Not complete: the old mailbox changed during the run.";
        assert_eq!(said(&no), [answer, KEEP, NEXT, CHANGED, &checked]);
        assert_eq!(
            again(&no),
            "Result: not complete. The old mailbox changed during the run."
        );
        // Beside another fact it is only a reason.
        no.results.folders[0].dest_missing = Some(1);
        let answer = "Not complete: 1 message is missing at the destination.";
        assert_eq!(said(&no)[0], answer);
        // The check could not read a destination folder.
        let mut unread = run(
            JobStatus::Partial,
            None,
            vec![full(), folder("Sent", [1, 0, 0], None)],
        );
        unread.mailboxes[0].error_code = Some(ErrorCode::new("engine:not-checked"));
        let answer = "Not checked: not every folder was compared.";
        assert_eq!(said(&unread), [answer, KEEP, NEXT, UNREAD, NUMBERS]);
        assert_eq!(
            again(&unread),
            "Result: not checked. Not every folder was compared."
        );
        // The engine keeps one code for each mailbox, and this one comes first.
        unread.mailboxes[0].error_code = Some(ErrorCode::new("engine:missing-at-destination"));
        unread.results.folders[0].dest_missing = Some(1);
        let answer = "Not complete: 1 message is missing at the destination and not every folder was compared.";
        let missing = "The missing message is in row 1.";
        assert_eq!(
            said(&unread),
            [answer, KEEP, NEXT, missing, UNREAD, NUMBERS]
        );
    }

    #[test]
    fn the_headline_has_every_fact() {
        let mut all = partial();
        all.results.matched = None;
        all.results.folders[1].dest_missing = Some(2);
        let compared = "not every folder was compared";
        let answer = format!(
            "Not complete: 3 messages could not be copied, 2 are missing at the destination and {compared}."
        );
        assert_eq!(said(&all)[0], answer);
        all.results.folders.push(refused("A"));
        let answer = "Not complete: 1 folder could not be read at the source, 3 messages could not be copied and 2 are missing at the destination.";
        assert_eq!(said(&all)[0], answer);
        all.results.counts.failed = 0;
        all.results.folders.push(refused("B"));
        let answer = "Not complete: 2 folders could not be read at the source and 2 messages are missing at the destination.";
        assert_eq!(said(&all)[..3], [answer, "A (row 3)", "B (row 4)"]);
    }

    /// A new run fails on the same messages, so nobody has to wait for a better report.
    #[test]
    fn messages_that_are_too_large_have_to_be_saved_by_hand() {
        let look = format!(
            "{} Before you delete it, make sure that new mail for your domain no longer goes there, and look for new mail in it.",
            checked("old mailbox")
        );
        let mut large = partial();
        large.results.failures = vec![
            (ErrorCode::new("graph:413"), 2),
            (ErrorCode::new("graph:too-large-signed"), 1),
        ];
        large.records_go_at = Some(datetime!(2027-03-27 05:00 UTC));
        let answer = "Not complete: 3 messages were too large to copy.";
        let keep = "Keep the old mailbox until you have saved the messages that were too large to copy or left them out.";
        let rows = "The failed messages are in row 1. The message log in the program lists them until the next run, at most until 27 March 2027.";
        assert_eq!(said(&large), [answer, keep, rows, &look]);
        assert_eq!(
            again(&large),
            "Result: not complete. 3 messages were too large to copy."
        );
        let mut one = large.clone();
        one.results.counts.failed = 1;
        one.results.failures = vec![(ErrorCode::new("imap:too-big"), 1)];
        let answer = "Not complete: 1 message was too large to copy.";
        let keep = "Keep the old mailbox until you have saved the message that was too large to copy or left it out.";
        assert_eq!(said(&one)[..2], [answer, keep]);
        // Who has saved them would delete the mail outside the limits.
        one.job.since = Some(datetime!(2026-01-01 00:00 UTC));
        let part = "Only a part of the mail is covered. Check the rest yourself before you delete the old mailbox.";
        assert_eq!(said(&one)[..3], [answer, part, keep]);
        assert!(
            !said(&one)
                .iter()
                .any(|text| text.starts_with("This migration covers"))
        );

        // Anything else that is open needs a new run.
        for open in [
            |run: &mut RunResult| run.results.failures[0].1 = 1,
            |run: &mut RunResult| run.results.folders[1].dest_missing = Some(1),
            |run: &mut RunResult| run.results.matched = None,
            |run: &mut RunResult| {
                run.mailboxes[0].error_code = Some(ErrorCode::new("engine:source-changed"));
            },
        ] {
            let mut run = large.clone();
            open(&mut run);
            let said = said(&run);
            assert!(
                said[0].contains("3 messages could not be copied"),
                "{said:?}"
            );
            assert_eq!(said[1..3], [KEEP, NEXT]);
        }

        // In a batch another mailbox has to stay for longer.
        large.mailboxes.push(mailbox(2, "b@old.com", "b@old.com"));
        large.records_go_at = None;
        let keep = "Keep the old mailboxes until you have saved the messages that were too large to copy or left them out.";
        assert_eq!(
            said(&large)[1..7],
            [
                keep,
                "The failed messages are in row 1.",
                "2 of 2 mailboxes need a look:",
                "a@example.com: 3 messages were too large to copy",
                "b@old.com: no folder that this migration covers, so nothing was copied",
                "Keep 1 old mailbox for now: b@old.com."
            ]
        );
        // The same as for one mailbox: the mail outside the limits is named before anybody deletes it.
        large.job.since = Some(datetime!(2026-01-01 00:00 UTC));
        let part = "Only a part of the mail is covered. Check the rest yourself before you delete the old mailboxes.";
        let said = said(&large);
        assert_eq!(said[1..3], [part, keep]);
        assert!(
            !said
                .iter()
                .any(|text| text.starts_with("This migration covers"))
        );
    }

    /// Each new run fails on them, and the result says so for ever. A person has to know when to stop.
    #[test]
    fn messages_that_no_other_run_can_copy_have_an_end() {
        let mut job = partial();
        job.results.failures = vec![
            (ErrorCode::new("graph:400:ErrorVirusDetected"), 2),
            (ErrorCode::new("graph:500:ErrorCorruptData"), 1),
        ];
        let answer = "Not complete: 3 messages could not be copied.";
        let rows = "The failed messages are in row 1.";
        let checked = checked("old mailbox");
        let look = format!(
            "{checked} Before you delete it, make sure that new mail for your domain no longer goes there, and look for new mail in it."
        );
        let keep = "Keep the old mailbox until you have done what the results page says about the 3 messages that could not be copied.";
        assert_eq!(said(&job), [answer, keep, rows, &look]);
        let mut batch = job.clone();
        batch.mailboxes.push(mailbox(2, "b@old.com", "b@old.com"));
        let line = "a@example.com: 3 messages could not be copied";
        assert!(said(&batch).contains(&line.to_owned()));
        // Not all of them are too large.
        let mut mixed = job.clone();
        mixed.results.failures[0].0 = ErrorCode::new("graph:413");
        assert_eq!(said(&mixed), [answer, keep, rows, &look]);
        // Beside something else that is open, each point has its own end.
        let done = "When you have done what the results page says about them, this point is done. The results page cannot see this, so its warning stays.";
        let missing = "The missing message is in row 2.";
        let is_missing =
            "Not complete: 3 messages could not be copied and 1 is missing at the destination.";
        mixed.results.folders[1].dest_missing = Some(1);
        assert_eq!(
            said(&mixed),
            [is_missing, KEEP, NEXT, rows, done, missing, &checked]
        );
        let mut large = partial();
        large.results.failures = vec![(ErrorCode::new("graph:413"), 3)];
        large.results.folders[1].dest_missing = Some(1);
        assert!(said(&large).contains(&done.to_owned()));
        // Each end stands behind its own messages.
        let mut both = job.clone();
        both.results.folders[0].to_compare = 1;
        both.results.failures = vec![
            (ErrorCode::new("graph:400:ErrorVirusDetected"), 2),
            (ErrorCode::new("engine:same-message-id"), 1),
        ];
        let keep = "Keep the old mailbox until you have done what the results page says about the 2 messages that could not be copied, and until you have compared the message by hand and nothing is missing.";
        assert_eq!(said(&both)[1], keep);
        let row = "The message to compare by hand is in row 1.";
        let compared = "When you have compared it and nothing is missing, this point is done. The results page cannot see this, so its warning stays.";
        both.results.folders[1].dest_missing = Some(1);
        assert_eq!(said(&both)[3..7], [rows, done, row, compared]);
        // Another run can copy one of them.
        job.results.failures[1].0 = ErrorCode::new("graph:400:Unknown");
        assert_eq!(said(&job), [answer, KEEP, NEXT, rows, &checked]);
        job.results.failures.remove(1);
        job.results.counts.failed = 1;
        job.results.folders[0].counts.failed = 1;
        job.results.failures[0].1 = 1;
        let keep = "Keep the old mailbox until you have done what the results page says about the message that could not be copied.";
        assert_eq!(said(&job)[1], keep);
        job.results.folders[1].dest_missing = Some(1);
        let done = "When you have done what the results page says about it, this point is done. The results page cannot see this, so its warning stays.";
        assert_eq!(said(&job)[4], done);
    }

    /// The codes are those whose advice names no other run. The three to compare have an end of their own.
    #[test]
    fn a_message_for_a_person_is_one_whose_advice_names_no_run() {
        let compare = [
            "ATTACHMENT_UNREADABLE",
            "ATTACHMENTS_DIFFER",
            "SAME_MESSAGE_ID",
        ];
        let page = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../web/src/routes/FailureList.tsx"
        );
        let page = std::fs::read_to_string(page).unwrap();
        let listed = page.split_once("isTooLarge(failure) || [").unwrap().1;
        let listed = listed.split_once(']').unwrap().0;
        for rule in ERROR_RULES {
            let is_one = rule.action == RemediationAction::SkipMessage
                && !rule.suggestion.contains("Run again")
                && !compare.contains(&rule.public_code);
            assert_eq!(
                is_for_hand(rule.public_code),
                is_one,
                "{}",
                rule.public_code
            );
            let on_page = listed.contains(&format!("\"{}\"", rule.public_code));
            let is_listed = is_one && !is_too_large(rule.public_code);
            assert_eq!(on_page, is_listed, "{}", rule.public_code);
            // "This point is done" stands behind it. Who only asked somebody still has the message in the old mailbox alone.
            let end = rule
                .suggestion
                .rsplit("ask ")
                .next()
                .unwrap()
                .to_lowercase();
            let is_end = ["copy ", "save ", "leave "]
                .iter()
                .any(|act| end.contains(act));
            assert!(!is_one || is_end, "{}", rule.suggestion);
        }
    }

    /// Their copies are at the destination, so nobody reads that they could not be copied.
    #[test]
    fn messages_to_compare_by_hand_are_no_failed_copies() {
        let look = format!(
            "{} Before you delete it, make sure that new mail for your domain no longer goes there, and look for new mail in it.",
            checked("old mailbox")
        );
        let mut job = partial();
        job.results.folders[0].to_compare = 3;
        job.results.failures = vec![(ErrorCode::new("engine:same-message-id"), 3)];
        let answer = "Not complete: 3 messages to compare by hand.";
        let keep = "Keep the old mailbox until you have compared the 3 messages by hand and nothing is missing.";
        let how = "The results page in the program says how to compare.";
        let rows = "The messages to compare by hand are in row 1.";
        assert_eq!(said(&job), [answer, keep, how, rows, &look]);
        assert_eq!(
            again(&job),
            "Result: not complete. 3 messages to compare by hand."
        );
        job.results.counts.failed = 1;
        job.results.folders[0].counts.failed = 1;
        job.results.folders[0].to_compare = 1;
        let answer = "Not complete: 1 message to compare by hand.";
        let keep = "Keep the old mailbox until you have compared the message by hand and nothing is missing.";
        let row = "The message to compare by hand is in row 1.";
        assert_eq!(said(&job), [answer, keep, how, row, &look]);

        // Beside one that is too large, a person has two things to do.
        let mut both = partial();
        both.results.folders[0].to_compare = 2;
        both.results.failures = vec![
            (ErrorCode::new("engine:attachments-differ"), 2),
            (ErrorCode::new("graph:413"), 1),
        ];
        let answer =
            "Not complete: 1 message was too large to copy. 2 messages to compare by hand.";
        let keep = "Keep the old mailbox until you have saved the message that was too large to copy or left it out, and until you have compared the 2 messages by hand and nothing is missing.";
        let failed = "The failed message is in row 1.";
        assert_eq!(said(&both), [answer, keep, how, failed, rows, &look]);

        // Beside one that was not copied, the mailbox stays for that one.
        both.results.failures[1].0 = ErrorCode::new("graph:500");
        both.results.folders[1].dest_missing = Some(1);
        let answer = "Not complete: 1 message could not be copied and 1 is missing at the destination. 2 messages to compare by hand.";
        let done = "When you have compared them and nothing is missing, this point is done. The results page cannot see this, so its warning stays.";
        let missing = "The missing message is in row 2.";
        let checked = checked("old mailbox");
        assert_eq!(
            said(&both),
            [answer, KEEP, NEXT, failed, rows, done, missing, &checked]
        );
        both.mailboxes.push(mailbox(2, "b@old.com", "b@old.com"));
        let line = "a@example.com: 1 message could not be copied, 1 message is missing at the destination, 2 messages to compare by hand";
        assert!(said(&both).contains(&line.to_owned()), "{:?}", said(&both));
    }

    /// The check cannot tell which of the two gave a message, so no answer of it is a proof.
    #[test]
    fn two_old_mailboxes_in_one_new_one_are_not_proven() {
        let mut batch = run(JobStatus::Completed, Some(true), vec![full()]);
        batch.mailboxes = vec![
            mailbox(1, "a@old.com", "team@new.com"),
            mailbox(2, "b@old.com", "Team@new.com"),
            mailbox(3, "c@old.com", "c@new.com"),
        ];
        // Nothing of the second one was copied yet.
        batch.mailboxes[0].counts.total = 1;
        assert_eq!(said(&batch)[0], GOOD);
        // Only A to Z are the same letter in both sizes: the rule of the page and of the scan.
        let mut letters = batch.clone();
        letters.mailboxes[0] = mailbox(1, "a@old.com", "\u{e4}@new.com");
        letters.mailboxes[1] = mailbox(2, "b@old.com", "\u{c4}@new.com");
        for mailbox in &mut letters.mailboxes {
            mailbox.counts.total = 1;
        }
        assert_eq!(said(&letters)[0], GOOD);
        for mailbox in &mut batch.mailboxes {
            mailbox.counts.total = 1;
        }
        batch.results.folders = [1, 2, 3]
            .map(|id| FolderResult {
                mailbox: Uuid::from_u128(id),
                ..full()
            })
            .to_vec();
        let answer = "The check found a copy of every message, but it cannot always tell apart mail that more than one of the old mailboxes had.";
        let keep = "Keep the old mailboxes until you have compared by hand the mail that more than one of them had and nothing is missing.";
        let numbers =
            "In source: 3. Found at destination: 3. Failed: 0. Missing at destination: 0.";
        let step = "More than one old mailbox went into team@new.com (from a@old.com, b@old.com). A message that was in more than one of them can be missing there, or be without its attachments, and this report cannot always see it. In the old mailboxes, look for mail that was sent to more than one of these addresses, or from one of them to another. Find each message in the new mailbox and compare the attachments. Copy by hand what is missing.";
        let line = "went into the same new mailbox as another one";
        let look = format!(
            "{} Before you delete them, make sure that new mail for your domain no longer goes there, and look for new mail in them.",
            checked("old mailboxes")
        );
        assert_eq!(
            said(&batch),
            [
                answer,
                keep,
                numbers,
                step,
                "2 of 3 mailboxes need a look:",
                &format!("a@old.com: {line}"),
                &format!("b@old.com: {line}"),
                &look
            ]
        );
        assert_eq!(again(&batch), format!("Result: {answer}"));
        assert_eq!(super::super::status(&batch), "Needs your attention");

        // Beside another fact the headline names that one, and the step stays.
        batch.results.matched = Some(false);
        batch.results.folders[0].dest_missing = Some(1);
        let said_now = said(&batch);
        let missing = "Not complete: 1 message is missing at the destination.";
        assert_eq!(said_now[..3], [missing, KEEP_ALL, NEXT]);
        assert!(said_now.contains(&step.to_owned()), "{said_now:?}");

        // Beside messages that are too large, a person has two things to do.
        batch.results.folders[0] = folder("Inbox", [1, 0, 1], Some([2, 1, 0]));
        batch.results.counts.failed = 1;
        batch.results.failures = vec![(ErrorCode::new("graph:413"), 1)];
        let keep = "Keep the old mailboxes until you have saved the message that was too large to copy or left it out, and until you have compared by hand the mail that more than one of them had and nothing is missing.";
        let said_now = said(&batch);
        assert_eq!(said_now[1], keep);
        assert!(said_now.contains(&step.to_owned()), "{said_now:?}");
    }

    #[test]
    fn numbers_that_nobody_finished_say_so() {
        let mut stopped = partial();
        stopped.results.matched = None;
        let answer =
            "Not complete: 3 messages could not be copied and not every folder was compared.";
        let failed = "The failed messages are in row 1.";
        assert_eq!(said(&stopped), [answer, KEEP, NEXT, failed, NUMBERS]);
        for status in [MailboxStatus::Failed, MailboxStatus::Cancelled] {
            stopped.mailboxes[0].status = status;
            assert_eq!(said(&stopped), [answer, KEEP, NEXT, failed, OPEN, NUMBERS]);
        }
        stopped.job.run_no = 2;
        assert_eq!(
            said(&stopped),
            [answer, KEEP, NEXT, failed, OPEN, EARLIER, NUMBERS]
        );
        // Nobody tried to read its folder.
        stopped.results.folders[1].source_count = None;
        assert_eq!(
            said(&stopped),
            [answer, KEEP, NEXT, failed, OPEN, EARLIER, NUMBERS]
        );

        // A folder that this run could not read keeps the numbers of the run before.
        let mut second = run(JobStatus::Partial, None, vec![refused("A")]);
        let answer = "Not complete: 1 folder could not be read at the source.";
        assert_eq!(said(&second), [answer, "A (row 1)", KEEP, NEXT]);
        second.job.run_no = 2;
        assert_eq!(said(&second), [answer, "A (row 1)", KEEP, NEXT, EARLIER]);
        // A part of the mail is no reason to delete anything while the result is not good.
        second.job.since = Some(datetime!(2026-01-01 00:00 UTC));
        let part = "This migration covers only this part of the mail. Check the rest yourself before you delete the old mailbox.";
        assert_eq!(
            said(&second),
            [answer, "A (row 1)", KEEP, NEXT, EARLIER, part]
        );
        second.job.since = None;
        second.mailboxes[0].status = MailboxStatus::Failed;
        second.results.folders.clear();
        let answer = "Not complete: the run stopped before its end.";
        assert_eq!(said(&second), [answer, KEEP, NEXT, OPEN]);
        // For how many, and not for one that never began: the list names that one.
        second.mailboxes.push(mailbox(2, "b@old.com", "b@old.com"));
        second.mailboxes.push(mailbox(3, "c@old.com", "c@old.com"));
        let one = "Not complete: the run stopped before its end for 1 mailbox.";
        assert_eq!(said(&second)[0], one);
        second.mailboxes[1].status = MailboxStatus::Cancelled;
        let two = "Not complete: the run stopped before its end for 2 mailboxes.";
        assert_eq!(said(&second)[0], two);
        second.mailboxes[1].started_at = None;
        assert_eq!(said(&second)[0], one);
        second.mailboxes[0].started_at = None;
        assert_eq!(said(&second)[0], answer);
        // Nobody stopped, and a folder of the new mailbox could not be read.
        for mailbox in &mut second.mailboxes {
            mailbox.status = MailboxStatus::Completed;
        }
        let answer = "Not checked: not every folder was compared.";
        assert_eq!(said(&second)[0], answer);

        let empty = run(JobStatus::Completed, None, vec![]);
        let answer = "This migration covered no folder.";
        assert_eq!(said(&empty), [answer, KEEP, NEXT]);
        let mut chosen = run(JobStatus::Completed, None, vec![]);
        chosen.job.include = vec![path("Work")];
        let answer = "No folder in the old mailbox fits the folders that you chose.";
        assert_eq!(said(&chosen)[0], answer);
        // By now there is one that fits.
        chosen.mailboxes[0].error_code = Some(ErrorCode::new("engine:source-changed"));
        assert_eq!(said(&chosen)[0], "This migration covered no folder.");
        chosen.mailboxes[0].error_code = None;
        chosen.mailboxes.push(mailbox(2, "b@old.com", "b@new.com"));
        let answer = "No folder in the old mailboxes fits the folders that you chose.";
        assert_eq!(said(&chosen)[0], answer);
        let empty = run(JobStatus::Failed, None, vec![]);
        let answer = "Not complete: the run stopped before its end.";
        assert_eq!(said(&empty)[0], answer);
        assert_eq!(
            again(&empty),
            "Result: not complete. The run stopped before its end."
        );
    }

    /// Nothing of the mailbox was copied, and only the name of the folder tells a person what to do.
    #[test]
    fn a_folder_that_the_new_mailbox_refuses_is_named() {
        let mut one = run(JobStatus::Failed, None, vec![]);
        one.mailboxes[0].status = MailboxStatus::Failed;
        one.mailboxes[0].current_folder = Some(path("Projects/2024"));
        let answer = "Not complete: the run stopped before its end.";
        let text = "The new mailbox did not take a folder, and the run ended there. Folder in the new mailbox: Projects/2024.";
        assert_eq!(said(&one), [answer, KEEP, NEXT, text, OPEN]);
        // While a mailbox is at work it is the folder of the moment.
        one.mailboxes[0].status = MailboxStatus::Running;
        assert!(!said(&one).contains(&text.to_owned()));

        one.mailboxes[0].status = MailboxStatus::Failed;
        one.mailboxes.push(mailbox(2, "b@old.com", "b@new.com"));
        let line =
            "a@example.com: did not finish, the new mailbox did not take the folder Projects/2024";
        assert!(said(&one).contains(&line.to_owned()), "{:?}", said(&one));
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
                of(2, folder("Sent", [1, 0, 0], None)),
                of(3, full()),
                of(4, refused("A")),
                of(4, refused("B")),
                of(4, folder("C", [0, 0, 1], Some([1, 0, 1]))),
                of(6, folder("Inbox", [0, 5, 0], None)),
                of(8, folder("Inbox", [0, 5, 0], None)),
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
        let look = |job: &RunResult| {
            let said = said(job);
            let head = said.iter().position(|text| text.ends_with("a look:"));
            said[head.unwrap()..].to_vec()
        };
        let named = [
            "7 of 8 mailboxes need a look:",
            "f@old.com: did not finish",
            "g@old.com: not started in this run",
            "d@old.com: 2 folders could not be read at the source, 1 message could not be copied, 1 message is missing at the destination",
            // This one has two reasons, and the engine has one code.
            "b@old.com: a folder of the new mailbox could not be read, 3 messages could not be copied, 2 messages are missing at the destination",
            "m8@old.com: a folder of the new mailbox could not be read",
            "m3@old.com: changed after this run had read its list of messages, for example by new mail",
            "e@old.com: no folder that this migration covers, so nothing was copied",
        ];
        assert_eq!(look(&job)[..8], named);
        job.job.run_no = 2;
        assert_eq!(
            look(&job)[1],
            "f@old.com: did not finish, its numbers can include an earlier run"
        );
        assert_eq!(look(&job)[2..8], named[2..]);

        let said = said(&job);
        let answer = "Not complete: 2 folders could not be read at the source, 4 messages could not be copied and 3 are missing at the destination.";
        assert_eq!(
            said[..5],
            [
                answer,
                "A (d@old.com, row 5)",
                "B (d@old.com, row 6)",
                KEEP_ALL,
                NEXT
            ]
        );
        // The only folder in scope came during the run: another run copies it.
        let mut came = job.clone();
        came.mailboxes[4] = with_code(5, "engine:source-changed");
        assert_eq!(
            look(&came)[7],
            "m5@old.com: changed after this run had read its list of messages, for example by new mail"
        );
        // The list says it, with the address.
        assert!(!said.iter().any(|text| [CHANGED, UNREAD].contains(&&**text)));
        // Nothing but new mail.
        job.results.matched = Some(false);
        job.results.folders.truncate(1);
        job.results.counts.failed = 0;
        let answer = |job: &RunResult| job.verdict(str::to_owned, ToString::to_string).answer;
        assert_eq!(
            answer(&job),
            "Not complete: 1 old mailbox changed during the run."
        );
        job.mailboxes[7].error_code = Some(ErrorCode::new("engine:source-changed"));
        assert_eq!(
            answer(&job),
            "Not complete: 2 old mailboxes changed during the run."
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
        // How many there are, when the list below does not say it.
        job.mailboxes.push(mailbox(2, "b@old.com", "b@old.com"));
        let many = "Source means the old mailboxes, destination the new ones.";
        assert_eq!(whose(&job, str::to_owned), many);
        let mut good = run(JobStatus::Completed, Some(true), vec![full(), full()]);
        good.results.folders[1].mailbox = Uuid::from_u128(2);
        good.mailboxes.push(mailbox(2, "b@old.com", "b@old.com"));
        let many = "Source means the 2 old mailboxes, destination the new ones.";
        assert_eq!(whose(&good, str::to_owned), many);
    }
}
