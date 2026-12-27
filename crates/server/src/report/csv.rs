//! Every row of the ledger, and the verification report. Never a subject: the file leaves the server.

use std::{
    collections::HashMap,
    io::{self, Write},
};

use emaigrator_core::{Access, ErrorCode};
use emaigrator_engine::{AuditFilter, AuditRow, Page, Store, StoreError};
use time::{Duration, OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};
use uuid::Uuid;

use super::{dates, left_out, new_address, run_name, status};
use crate::routes::results::RunResult;

const HEADER: &str = "messageId,date,sourceFolder,destFolder,status,errorCode,size";
/// The largest page that `audit` gives.
const PAGE: u16 = 500;

#[derive(thiserror::Error, Debug)]
pub enum ReportError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("the report cannot be written: {0}")]
    Write(#[from] io::Error),
}

/// One finished field. A spreadsheet runs a field as a formula by its first sign, and strangers choose the names of
/// folders and the Message-IDs. A field that begins like one gets a `'` and quotes. Behind a sign that ends a field
/// for some spreadsheet, most of all `;`, another one begins.
pub fn cell(text: &str) -> String {
    let mut field = String::with_capacity(text.len() + 2);
    let (mut begins, mut guarded) = (true, false);
    for (at, sign) in text.char_indices() {
        let is_formula = matches!(sign, '=' | '+' | '-' | '@' | '＝' | '＋' | '－' | '＠');
        if begins && is_formula || at == 0 && matches!(sign, '\t' | '\r' | '\n') {
            field.push('\'');
            guarded = true;
        }
        field.push(sign);
        if sign == '"' {
            field.push('"');
        }
        let ends_field = matches!(sign, ';' | ',' | '\t' | '"' | '\r' | '\n');
        begins = ends_field || begins && sign.is_whitespace();
    }
    let needs_quotes =
        text.contains([',', ';', '"', '\r', '\n']) || text.starts_with(' ') || text.ends_with(' ');
    if guarded || needs_quotes {
        format!("\"{field}\"")
    } else {
        field
    }
}

/// Writes page by page, so a large job needs little memory. Nothing is written for a job that is not there.
pub async fn ledger(
    store: &Store,
    access: Access,
    job: Uuid,
    out: &mut (dyn Write + Send),
) -> Result<(), ReportError> {
    let mut after = None;
    loop {
        let limit = Some(PAGE);
        let first = after.is_none();
        let page = Page { after, limit };
        let rows = store
            .audit(access, job, AuditFilter::default(), page)
            .await?;
        if first {
            writeln!(out, "{HEADER}")?;
        }
        let lines: String = rows
            .iter()
            .map(|row| record(row).join(",") + "\n")
            .collect();
        out.write_all(lines.as_bytes())?;
        out.flush()?;
        match rows.last() {
            Some(last) if rows.len() == usize::from(PAGE) => after = Some(last.id.to_string()),
            _ => return Ok(()),
        }
    }
}

fn record(row: &AuditRow) -> [String; 7] {
    // A year that RFC 3339 cannot write leaves the field empty.
    let date = row.date.and_then(|date| date.format(&Rfc3339).ok());
    let code = row.error_code.as_ref().map(ErrorCode::as_str);
    [
        cell(row.message_id.as_deref().unwrap_or_default()),
        date.unwrap_or_default(),
        cell(&row.source.to_string()),
        cell(&row.dest.to_string()),
        row.status.to_owned(),
        cell(code.unwrap_or_default()),
        row.size.map_or_else(String::new, |size| size.to_string()),
    ]
}

/// Made for a spreadsheet: the numbers of the results page for each folder, and the same totals.
pub(crate) fn verification_csv(run: &RunResult, [from, to]: [&str; 2]) -> String {
    let RunResult {
        job,
        mailboxes,
        results,
        ..
    } = run;
    let folder = ToString::to_string;
    let or_empty =
        |number: Option<i64>| number.map_or_else(String::new, |number| number.to_string());
    let mut lines: Vec<String> = [
        ("Migration", job.id.to_string()),
        ("From", from.to_owned()),
        ("To", to.to_owned()),
        ("Status", status(job).to_owned()),
        (
            "Duration (min)",
            run.duration.map_or_else(String::new, minutes),
        ),
        ("Run", run_name(job)),
        (
            "Finished (UTC)",
            job.finished_at.map_or_else(String::new, sortable),
        ),
        ("Result", cell(&run.verdict(folder))),
        ("Dates", cell(&dates(job, |at| sortable(at) + " UTC"))),
        ("Folders left out", cell(&left_out(job, usize::MAX, folder))),
    ]
    .map(|(name, value)| format!("{name},{value}"))
    .into();
    lines.push(String::new());
    lines.push(
        "Folder,Copied,Already there,Failed,Mailbox,Destination folder,In source now,Found at destination,Missing at destination,Row"
            .to_owned(),
    );
    let addresses = mailboxes.iter().map(|row| {
        let source = row.source.as_str();
        let both = new_address(row).map(|dest| format!("{source} to {dest}"));
        (row.id, cell(both.as_deref().unwrap_or(source)))
    });
    let addresses: HashMap<_, _> = addresses.collect();
    for (number, row) in (1..).zip(&results.folders) {
        let live = [row.source_count, row.dest_found, row.dest_missing];
        let [at_source, found, missing] = live.map(|count| or_empty(count.map(i64::from)));
        lines.push(format!(
            "{},{},{},{},{},{},{at_source},{found},{missing},{number}",
            cell(&row.source.to_string()),
            row.counts.migrated,
            row.counts.skipped,
            row.counts.failed,
            addresses.get(&row.mailbox).map_or("", String::as_str),
            cell(&row.dest.to_string()),
        ));
    }
    let counts = results.counts;
    lines.push(format!(
        "TOTAL,{},{},{},,,{},{},{},",
        counts.migrated,
        counts.skipped,
        counts.failed,
        or_empty(run.total(|row| row.source_count)),
        or_empty(run.total(|row| row.dest_found)),
        or_empty(run.total(|row| row.dest_missing)),
    ));
    lines.push(String::new());
    lines.join("\r\n")
}

/// `2026-12-27 05:05`. The seconds only when there are some: a job can be limited to them.
fn sortable(at: OffsetDateTime) -> String {
    let at = at.to_offset(UtcOffset::UTC);
    let seconds = match at.second() {
        0 => String::new(),
        seconds => format!(":{seconds:02}"),
    };
    format!("{} {:02}:{:02}{seconds}", at.date(), at.hour(), at.minute())
}

/// With one decimal at most, half to even.
fn minutes(duration: Duration) -> String {
    let seconds = duration.whole_seconds();
    let (tenths, rest) = (seconds / 6, seconds % 6);
    let tenths = tenths + i64::from(rest > 3 || rest == 3 && tenths % 2 == 1);
    match tenths % 10 {
        0 => (tenths / 10).to_string(),
        decimal => format!("{}.{decimal}", tenths / 10),
    }
}

#[cfg(test)]
mod tests {
    use emaigrator_core::{FolderPath, JobStatus, MailboxStatus, Mode};
    use time::macros::datetime;

    use super::{
        super::sample::{WAY, folder, mailbox, partial, path, refused, run},
        *,
    };

    #[test]
    fn ops_new_25_formula_cells_are_plain_text() {
        for (text, field) in [
            ("=1+1", r#""'=1+1""#),
            ("=1+\"2", r#""'=1+""2""#),
            ("=a,b", r#""'=a,b""#),
            ("a,b", r#""a,b""#),
            ("Inbox", "Inbox"),
            ("＝1", "\"'＝1\""),
            ("＋1", "\"'＋1\""),
            ("－1", "\"'－1\""),
            ("＠1", "\"'＠1\""),
            ("-5", r#""'-5""#),
            ("+5", r#""'+5""#),
            ("@A1", r#""'@A1""#),
            ("\tx", "\"'\tx\""),
            ("\rx", "\"'\rx\""),
            ("\nx", "\"'\nx\""),
            ("a;b", r#""a;b""#),
            ("x;=1+1;y", r#""x;'=1+1;y""#),
            ("x; =1", r#""x; '=1""#),
            ("x,@1", r#""x,'@1""#),
            ("x\t-1", "\"x\t'-1\""),
            ("x\n=1", "\"x\n'=1\""),
            ("x\"=1", r#""x""'=1""#),
            ("x;＝1", "\"x;'＝1\""),
            (" =1", r#"" '=1""#),
            ("\u{a0}=1", "\"\u{a0}'=1\""),
            ("\t=1", "\"'\t'=1\""),
            ("x-y", "x-y"),
            ("a@example.com", "a@example.com"),
            (" x", r#"" x""#),
            ("x ", r#""x ""#),
            ("", ""),
        ] {
            assert_eq!(cell(text), field, "{text:?}");
        }
        // Whatever stands in a field, a parser gives it back, but for the signs of the guard.
        let odd = "=a;=b,\"-c\"\n@d";
        let mut read = ::csv::ReaderBuilder::new();
        let line = format!("{},x\n", cell(odd));
        let mut read = read.has_headers(false).from_reader(line.as_bytes());
        let row = read.records().next().unwrap().unwrap();
        assert_eq!((row[0].replace('\'', ""), &row[1]), (odd.to_owned(), "x"));

        // Both files.
        let evil = "=HYPERLINK(\"http://example.com\")";
        let row = AuditRow {
            id: 1,
            mailbox: Uuid::from_u128(1),
            subject: Some("a secret subject".to_owned()),
            message_id: Some("=1@example.com".to_owned()),
            date: None,
            source: FolderPath(vec![evil.to_owned()]),
            dest: FolderPath(vec![evil.to_owned()]),
            status: "Failed",
            error_code: None,
            size: Some(1),
        };
        let mut all = record(&row).to_vec();
        assert!(all.iter().all(|field| !field.contains("subject")));
        let mut job = run(JobStatus::Completed, None, vec![refused(evil)]);
        job.job.exclude = vec![FolderPath(vec![evil.to_owned()])];
        let text = verification_csv(&job, WAY);
        let mut read = ::csv::ReaderBuilder::new();
        let mut read = read
            .has_headers(false)
            .flexible(true)
            .from_reader(text.as_bytes());
        let fields = read.records().flat_map(|row| {
            let row = row.unwrap();
            row.iter().map(str::to_owned).collect::<Vec<_>>()
        });
        all.extend(fields);
        assert!(
            all.iter()
                .filter(|field| field.contains("HYPERLINK"))
                .count()
                >= 6
        );
        assert!(all.iter().all(|field| !field.starts_with('=')), "{all:?}");
    }

    /// The lines before the table, and the table.
    fn parts(run: &RunResult) -> (Vec<String>, Vec<String>) {
        let text = verification_csv(run, WAY);
        assert!(text.ends_with("\r\n") && !text.replace("\r\n", "").contains(['\r', '\n']));
        let (head, table) = text.split_once("\r\n\r\n").unwrap();
        let lines = |part: &str| part.lines().map(str::to_owned).collect();
        (lines(head), lines(table))
    }

    #[test]
    fn f2_report_shows_both_live_counts() {
        let mut job = partial();
        let (head, table) = parts(&job);
        assert_eq!(
            head,
            [
                "Migration,0193e7a0-0000-7000-8000-000000000001",
                "From,IMAP",
                "To,Microsoft 365",
                "Status,Needs your decision",
                "Duration (min),12",
                "Run,Copy (run 1)",
                "Finished (UTC),2026-12-27 05:06",
                "Result,The two mailboxes do not match yet. Checked on 27 December 2026 at 05:05 UTC. \
                 Mail that reached the old mailbox later is not in this result.",
                "Dates,all",
                "Folders left out,none",
            ]
        );
        let names = "Folder,Copied,Already there,Failed,Mailbox,Destination folder,In source now,Found at destination,Missing at destination,Row";
        let inbox = "Inbox,2180,12,3,a@example.com,Inbox,2195,2192,0,1";
        let projects = "Projects/2026,1000,6,0,a@example.com,Projects/2026,1006,1006,0,2";
        let total = "TOTAL,3180,18,3,,,3201,3198,0,";
        assert_eq!(table, [names, inbox, projects, total]);

        job.results.folders.push(refused("Shared"));
        job.results.matched = None;
        job.results.checked_at = None;
        let (head, table) = parts(&job);
        assert_eq!(
            head[7],
            "Result,Not complete: the source refused to open Shared."
        );
        assert_eq!(table[3], "Shared,0,0,0,a@example.com,Shared,,,,3");
        assert_eq!(table[4], "TOTAL,3180,18,3,,,,,,");
    }

    #[test]
    fn a_total_is_empty_when_a_number_of_it_is() {
        let numbers = |matched| {
            let mut job = partial();
            job.results.matched = matched;
            parts(&job).1.pop().unwrap()
        };
        assert_eq!(numbers(Some(true)), "TOTAL,3180,18,3,,,3201,3198,0,");
        // Folders of another mailbox can be missing in the table.
        assert_eq!(numbers(None), "TOTAL,3180,18,3,,,,,,");
        let mut job = partial();
        job.results.folders[1].dest_found = None;
        assert_eq!(parts(&job).1.pop().unwrap(), "TOTAL,3180,18,3,,,3201,,0,");
        let mut big = partial();
        for row in &mut big.results.folders {
            row.source_count = Some(i32::MAX);
        }
        let total = parts(&big).1.pop().unwrap();
        assert_eq!(total, "TOTAL,3180,18,3,,,4294967294,3198,0,");
    }

    #[test]
    fn the_report_says_what_was_in_scope() {
        let mut job = partial();
        job.job.mode = Mode::Reconcile;
        job.job.run_no = 3;
        job.job.since = Some(datetime!(2026-01-01 00:00 +2));
        let line = |job: &RunResult, name: &str| {
            let mut lines = parts(job).0.into_iter();
            lines.find(|line| line.starts_with(name)).unwrap()
        };
        assert_eq!(line(&job, "Run"), "Run,Check and repair (run 3)");
        assert_eq!(line(&job, "Dates"), "Dates,since 2025-12-31 22:00 UTC");
        job.job.before = Some(datetime!(2026-02-01 08:00:30 UTC));
        let both = r#"Dates,"since 2025-12-31 22:00 UTC, before 2026-02-01 08:00:30 UTC""#;
        assert_eq!(line(&job, "Dates"), both);
        job.job.since = None;
        assert_eq!(line(&job, "Dates"), "Dates,before 2026-02-01 08:00:30 UTC");

        job.job.exclude = vec![path("Junk"), path("Projects/Old")];
        let left = |job: &RunResult| line(job, "Folders left out");
        assert_eq!(left(&job), r#"Folders left out,"Junk; Projects/Old""#);
        job.job.include = vec![path("Inbox"), path("Projects")];
        let all = r#"Folders left out,"all but Inbox; Projects; and also Junk; Projects/Old""#;
        assert_eq!(left(&job), all);
        job.job.exclude.clear();
        assert_eq!(left(&job), r#"Folders left out,"all but Inbox; Projects""#);

        // Both addresses only when they differ.
        assert_eq!(parts(&job).1[1].split(',').nth(4), Some("a@example.com"));
        job.mailboxes = vec![mailbox(1, "a@old.com", "a@new.com")];
        let shown = parts(&job).1[1].clone();
        assert_eq!(shown.split(',').nth(4), Some("a@old.com to a@new.com"));
        job.mailboxes = vec![mailbox(1, "A@old.com", "a@OLD.com")];
        assert_eq!(parts(&job).1[1].split(',').nth(4), Some("A@old.com"));
    }

    #[test]
    fn a_duration_has_one_decimal_at_most() {
        for (seconds, text) in [
            (0, "0"),
            (90, "1.5"),
            (720, "12"),
            (3, "0"),
            (9, "0.2"),
            (15, "0.2"),
            (16, "0.3"),
            (597, "10"),
            (603, "10"),
            (604, "10.1"),
        ] {
            assert_eq!(minutes(Duration::seconds(seconds)), text, "{seconds}");
        }
        let mut job = partial();
        job.duration = None;
        assert_eq!(parts(&job).0[4], "Duration (min),");
    }

    #[test]
    fn the_verdict_claims_only_what_was_counted() {
        const CHECKED: &str = "Checked on 27 December 2026 at 05:05 UTC. Mail that reached the old mailbox later is not in this result.";
        const NUMBERS: &str =
            "The folders with numbers were compared on 27 December 2026 at 05:05 UTC or later.";
        const OPEN: &str =
            "This run did not finish. Messages that it had not reached are in no column.";
        let said = |job: &RunResult| job.verdict(ToString::to_string);
        let full = || folder("Inbox", [1, 0, 0], Some([1, 1, 0]));

        let yes = run(JobStatus::Completed, Some(true), vec![full()]);
        let sentence = "Every message that this migration covers is at the destination.";
        assert_eq!(said(&yes), format!("{sentence} {CHECKED}"));

        let mut no = run(JobStatus::Partial, Some(false), vec![full()]);
        no.mailboxes[0].error_code = Some(ErrorCode::new("engine:missing-at-destination"));
        no.mailboxes[0].status = MailboxStatus::Partial;
        let sentence = "The two mailboxes do not match yet.";
        assert_eq!(said(&no), format!("{sentence} {CHECKED}"));
        no.mailboxes[0].error_code = Some(ErrorCode::new("engine:source-changed"));
        let again = "Run it again. Mail that is already there is not copied twice.";
        assert_eq!(said(&no), format!("{sentence} {again} {CHECKED}"));

        let sentence = "Not checked: the run ended before every folder was compared.";
        let unchecked = folder("Sent", [0; 3], None);
        let mut stopped = run(JobStatus::Cancelled, None, vec![full(), unchecked]);
        assert_eq!(said(&stopped), format!("{sentence} {NUMBERS}"));
        for status in [MailboxStatus::Failed, MailboxStatus::Cancelled] {
            stopped.mailboxes[0].status = status;
            assert_eq!(said(&stopped), format!("{sentence} {OPEN} {NUMBERS}"));
        }
        for (id, more) in [
            (2, "1 mailbox was not started in this run."),
            (3, "2 mailboxes were not started in this run."),
        ] {
            let mut waiting = mailbox(id, "b@example.com", "b@example.com");
            waiting.status = MailboxStatus::Cancelled;
            waiting.started_at = None;
            stopped.mailboxes.push(waiting);
            assert_eq!(
                said(&stopped),
                format!("{sentence} {OPEN} {more} {NUMBERS}")
            );
        }

        let names = ["A", "B", "C", "D", "E"];
        for (count, named) in [(1, "A"), (3, "A, B, C"), (4, "A, B, C and 1 more")] {
            let folders = names[..count].iter().map(|name| refused(name)).collect();
            let job = run(JobStatus::Partial, None, folders);
            let sentence = format!("Not complete: the source refused to open {named}.");
            assert_eq!(said(&job), sentence);
        }
        let folders = names.map(refused).into_iter().chain([full()]).collect();
        let job = run(JobStatus::Partial, None, folders);
        let sentence = "Not complete: the source refused to open A, B, C and 2 more.";
        assert_eq!(said(&job), format!("{sentence} {NUMBERS}"));

        let empty = run(JobStatus::Completed, None, vec![]);
        let sentence = "No folder was in the scope of this migration.";
        assert_eq!(said(&empty), sentence);
        let empty = run(JobStatus::Failed, None, vec![]);
        assert!(said(&empty).starts_with("Not checked:"));
    }
}
