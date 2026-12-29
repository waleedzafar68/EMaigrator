//! Every row of the ledger, and the verification report. Never a subject: the file leaves the server.

use std::{
    collections::HashMap,
    io::{self, Write},
};

use emaigrator_core::{Access, ErrorCode};
use emaigrator_engine::{AuditFilter, AuditRow, Page, Store, StoreError};
use time::{Duration, OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};
use uuid::Uuid;

use super::{
    NO_TOTAL, check, covered, dates, new_address, run_name, status, table_notes,
    verdict::{MAIL_ONLY, not_copied, whose},
};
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

/// Made for a spreadsheet: the sentences of the PDF, none of them shortened, and the numbers of the results page.
pub(crate) fn verification_csv(run: &RunResult, [from, to]: [&str; 2]) -> String {
    let RunResult {
        job,
        mailboxes,
        results,
        ..
    } = run;
    let or_empty =
        |number: Option<i64>| number.map_or_else(String::new, |number| number.to_string());
    let when = |at: Option<_>| at.map_or_else(String::new, sortable);
    let verdict = run.verdict(str::to_owned, ToString::to_string);
    let mut head = vec![
        ("EMaigrator verification report", String::new()),
        ("From", from.to_owned()),
        ("To", to.to_owned()),
        ("Mailboxes", whose(run, str::to_owned)),
        ("Result", verdict.answer),
    ];
    // Without a name: they go on with the result.
    let untouched = verdict.untouched.map(|open| match open.these {
        Some(these) => these.to_owned(),
        None => open.elsewhere(|_| true).to_owned(),
    });
    let look = (!verdict.look.is_empty()).then(|| verdict.count + ":");
    let more = verdict.refused.into_iter().chain(verdict.only_part);
    let more = more
        .chain(verdict.keep)
        .chain(verdict.next.map(str::to_owned));
    let more = more.chain(verdict.reasons).chain(look).chain(verdict.look);
    let more = more.chain(untouched).chain(verdict.checked);
    head.extend(more.map(|text| ("", text)));
    head.push(("Dates", dates(job, |at| sortable(at) + " UTC")));
    head.extend(covered(job, usize::MAX, ToString::to_string));
    head.push(("", MAIL_ONLY.to_owned()));
    head.extend(verdict.part.map(|text| ("", text)));
    head.extend([
        ("Status in the program", status(run).to_owned()),
        ("Run", run_name(job)),
        ("Started (UTC)", when(job.started_at)),
        ("Finished (UTC)", when(job.finished_at)),
        (
            "Duration (min)",
            run.duration.map_or_else(String::new, minutes),
        ),
        ("Migration", job.id.to_string()),
    ]);
    let head = head.into_iter();
    let mut lines: Vec<_> = head
        .map(|(name, value)| format!("{name},{}", cell(&value)))
        .collect();
    lines.push(String::new());
    lines.push(
        "Folder,Copied,Already there,Failed,Mailbox,Destination folder,In source,Found at destination,Missing at destination,Row,Check,To compare by hand"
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
            "{},{},{},{},{},{},{at_source},{found},{missing},{number},{},{}",
            cell(&row.source.to_string()),
            row.counts.migrated,
            row.counts.skipped,
            not_copied(row),
            addresses.get(&row.mailbox).map_or("", String::as_str),
            cell(&row.dest.to_string()),
            check(row).unwrap_or("compared"),
            row.to_compare,
        ));
    }
    let counts = results.counts;
    let totals = [
        run.total(|row| row.source_count),
        run.total(|row| row.dest_found),
        run.total(|row| row.dest_missing),
    ];
    let check = if totals.contains(&None) { NO_TOTAL } else { "" };
    let [at_source, found, missing] = totals.map(or_empty);
    lines.push(format!(
        "TOTAL,{},{},{},,,{at_source},{found},{missing},,{check},{}",
        counts.migrated,
        counts.skipped,
        run.not_copied(),
        run.to_compare(),
    ));
    lines.push(String::new());
    let notes = table_notes(run);
    if !notes.is_empty() {
        lines.extend(notes.iter().map(|note| cell(note)));
        lines.push(String::new());
    }
    // The mark tells Excel that the names are UTF-8.
    format!("\u{feff}{}", lines.join("\r\n"))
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
        job.mailboxes
            .push(mailbox(2, "=b@example.com", "b@example.com"));
        let text = verification_csv(&job, WAY);
        let text = text.strip_prefix('\u{feff}').unwrap();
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
        // A spreadsheet needs the mark to read the names as UTF-8.
        let text = text.strip_prefix('\u{feff}').unwrap();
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
                "EMaigrator verification report,",
                "From,IMAP",
                "To,Microsoft 365",
                "Mailboxes,\"Mailbox: a@example.com, the same address at the source (the old mailbox) and the destination \
                 (the new mailbox).\"",
                "Result,Not complete: 3 messages could not be copied.",
                ",Keep the old mailbox for now.",
                ",\"The results page in the program names the next step. After the next run, make a new report.\"",
                ",The failed messages are in row 1.",
                ",Checked on 27 December 2026 at 05:05 UTC. Mail that reached the old mailbox later is not in this result.",
                "Dates,all",
                "Folders left out,none",
                ",\"Mail only. Contacts, calendars and mail rules are not part of it.\"",
                "Status in the program,Needs your attention",
                "Run,1 of this migration (Copy)",
                "Started (UTC),2026-12-27 04:53",
                "Finished (UTC),2026-12-27 05:06",
                "Duration (min),12",
                "Migration,0193e7a0-0000-7000-8000-000000000001",
            ]
        );
        let names = "Folder,Copied,Already there,Failed,Mailbox,Destination folder,In source,Found at destination,Missing at destination,Row,Check,To compare by hand";
        let inbox = "Inbox,2180,12,3,a@example.com,Inbox,2195,2192,0,1,compared,0";
        let projects =
            "Projects/2026,1000,6,0,a@example.com,Projects/2026,1006,1006,0,2,compared,0";
        let total = "TOTAL,3180,18,3,,,3201,3198,0,,,0";
        let failed = "Failed messages are not counted under Missing at destination.";
        assert_eq!(table, [names, inbox, projects, total, "", failed]);

        // Their copies are at the destination.
        job.results.folders[0].to_compare = 2;
        let (_, shown) = parts(&job);
        assert_eq!(
            shown[1..],
            [
                "Inbox,2180,12,1,a@example.com,Inbox,2195,2192,0,1,compared,2",
                projects,
                "TOTAL,3180,18,1,,,3201,3198,0,,,2",
                "",
                failed,
                "2 messages to compare by hand are not counted under Failed.",
            ]
        );
        job.results.folders[0].to_compare = 0;

        job.results.folders.push(refused("Shared"));
        job.results.folders.push(folder("Sent", [0; 3], None));
        job.results.matched = None;
        job.results.checked_at = None;
        let (head, table) = parts(&job);
        let result = [
            "Result,Not complete: 1 folder could not be read at the source and 3 messages could not be copied.",
            ",Shared (row 3)",
            ",Keep the old mailbox for now.",
            ",\"The results page in the program names the next step. After the next run, make a new report.\"",
            ",The failed messages are in row 1.",
        ];
        assert_eq!(head[4..9], result);
        assert_eq!(
            table[3..6],
            [
                "Shared,0,0,0,a@example.com,Shared,,,,3,could not be read,0",
                "Sent,0,0,0,a@example.com,Sent,,,,4,not checked,0",
                "TOTAL,3180,18,3,,,,,,,no total: not all compared,0"
            ]
        );
    }

    #[test]
    fn new_mail_is_named_beside_a_refused_folder() {
        let mut job = run(JobStatus::Partial, None, vec![refused("Shared")]);
        job.mailboxes[0].error_code = Some(ErrorCode::new("engine:source-changed"));
        let (head, _) = parts(&job);
        let result = "Result,Not complete: 1 folder could not be read at the source.";
        assert!(head.iter().any(|line| line == result), "{head:?}");
        let changed = "Some of its mail may not be in the new mailbox yet.";
        assert!(head.iter().any(|line| line.contains(changed)), "{head:?}");
    }

    #[test]
    fn a_total_is_empty_when_a_number_of_it_is() {
        let numbers = |matched| {
            let mut job = partial();
            job.results.matched = matched;
            parts(&job).1.swap_remove(3)
        };
        assert_eq!(numbers(Some(true)), "TOTAL,3180,18,3,,,3201,3198,0,,,0");
        // Folders of another mailbox can be missing in the table.
        let none = "TOTAL,3180,18,3,,,,,,,no total: not all compared,0";
        assert_eq!(numbers(None), none);
        let mut job = partial();
        job.results.folders[1].dest_found = None;
        assert_eq!(
            parts(&job).1[3],
            "TOTAL,3180,18,3,,,3201,,0,,no total: not all compared,0"
        );
        let mut big = partial();
        for row in &mut big.results.folders {
            row.source_count = Some(i32::MAX);
        }
        assert_eq!(parts(&big).1[3], "TOTAL,3180,18,3,,,4294967294,3198,0,,,0");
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
        assert_eq!(
            line(&job, "Run"),
            "Run,3 of this migration (Check and repair)"
        );
        assert_eq!(line(&job, "Dates"), "Dates,since 2025-12-31 22:00 UTC");
        job.job.before = Some(datetime!(2026-02-01 08:00:30 UTC));
        let both = r#"Dates,"since 2025-12-31 22:00 UTC, before 2026-02-01 08:00:30 UTC""#;
        assert_eq!(line(&job, "Dates"), both);
        job.job.since = None;
        assert_eq!(line(&job, "Dates"), "Dates,before 2026-02-01 08:00:30 UTC");

        job.job.exclude = vec![path("Junk"), path("Projects/Old")];
        let left = r#"Folders left out,"Junk; Projects/Old (each with all subfolders)""#;
        assert_eq!(line(&job, "Folders"), left);
        job.job.include = vec![path("Inbox"), path("Projects")];
        let only = r#"Folders covered,"only Inbox; Projects (each with all subfolders)""#;
        assert_eq!(line(&job, "Folders covered"), only);
        assert_eq!(line(&job, "Folders left out"), left);
        let part = ",This migration covers only this part of the mail. Check the rest yourself before you delete the old mailbox.";
        assert_eq!(line(&job, ",This"), part);
        job.job.exclude.clear();
        assert!(
            !parts(&job)
                .0
                .iter()
                .any(|line| line.starts_with("Folders left out"))
        );

        // Both addresses only when they differ.
        assert_eq!(parts(&job).1[1].split(',').nth(4), Some("a@example.com"));
        job.mailboxes = vec![mailbox(1, "a@old.com", "a@new.com")];
        let shown = parts(&job).1[1].clone();
        assert_eq!(shown.split(',').nth(4), Some("a@old.com to a@new.com"));
        job.mailboxes = vec![mailbox(1, "A@old.com", "a@OLD.com")];
        assert_eq!(parts(&job).1[1].split(',').nth(4), Some("A@old.com"));
    }

    /// The PDF leads here for what it has no room for.
    #[test]
    fn every_mailbox_and_folder_is_named() {
        let mut job = partial();
        job.results.matched = None;
        job.results.folders = (1..=11).map(|n| refused(&format!("Refused {n}"))).collect();
        job.job.exclude = (1..=11).map(|n| path(&format!("Left {n}"))).collect();
        for id in 2..=13 {
            let address = format!("m{id}@old.com");
            let mut mailbox = mailbox(id, &address, &address);
            mailbox.status = MailboxStatus::Failed;
            mailbox.started_at = None;
            job.mailboxes.push(mailbox);
        }
        let head = parts(&job).0;
        for id in 2..=13 {
            let line = format!(",m{id}@old.com: not started in this run");
            assert!(head.contains(&line), "{line}: {head:?}");
        }
        for n in 1..=11 {
            let line = format!(",\"Refused {n} (a@example.com, row {n})\"");
            assert!(head.contains(&line), "{line}: {head:?}");
        }
        let left = (1..=11)
            .map(|n| format!("Left {n}"))
            .collect::<Vec<_>>()
            .join("; ");
        assert!(head.contains(&format!(
            "Folders left out,\"{left} (each with all subfolders)\""
        )));
    }

    #[test]
    fn the_totals_say_that_missing_messages_are_counted() {
        let mut job = partial();
        job.results.counts.failed = 0;
        let note = |job: &RunResult| {
            let text = verification_csv(job, WAY);
            text.rsplit_once("\r\n\r\n").unwrap().1.to_owned()
        };
        assert!(note(&job).starts_with("Folder,"));
        job.results.folders[1].dest_missing = Some(1);
        let one = "The message that was missing at the destination is still counted under Copied or Already there.";
        assert_eq!(note(&job), format!("{one}\r\n"));
        job.results.folders[0].dest_missing = Some(1999);
        let more = "The 2,000 messages that were missing at the destination are still counted under Copied or Already there.";
        assert_eq!(note(&job), format!("\"{more}\"\r\n"));
    }

    /// They change no other line.
    #[test]
    fn mail_new_16_the_notes_stand_below_the_table() {
        let mut job = partial();
        let (head, table) = parts(&job);
        job.results.notes = vec![
            (ErrorCode::new("gmail:date-from-header"), 1200),
            (ErrorCode::new("gmail:label-replaced"), 1),
        ];
        let (now, mut shown) = parts(&job);
        assert_eq!(now, head);
        let notes = shown.split_off(table.len());
        assert_eq!(shown, table);
        assert_eq!(
            notes,
            [
                "\"Copied, with a change, 1,200 messages: This mail has arrived, but Gmail may show another date for it than the \
                 old mailbox. Nothing to do. Gmail takes the date from the message, usually the day on which it was sent. \
                 This cannot be changed.\"",
                "\"Copied, with a change, 1 message: This mail has arrived, but Gmail did not accept one of its labels. Gmail uses \
                 labels in place of folders. Nothing to do. You find the mail under the label of its folder or in All Mail. \
                 Sent mail may be under Sent Mail (imported), and drafts under Drafts (imported). The results still name the \
                 folder that the mail was meant for.\"",
            ]
        );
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
        assert!(parts(&job).0.contains(&"Duration (min),".to_owned()));
    }
}
