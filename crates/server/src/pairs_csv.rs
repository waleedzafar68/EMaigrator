//! Pairs of mailboxes: the CSV, and the checks that every pair goes through, also one that came as JSON.
//! The texts name the row, so that a person finds the mistake in the file.

use std::collections::HashSet;

use csv::ReaderBuilder;
use emaigrator_core::Account;
use emaigrator_engine::Pair;
use secrecy::{ExposeSecret, SecretString};

/// Of one job.
pub const MOST_PAIRS: usize = 10_000;
const MOST_ERRORS: usize = 100;

pub struct RawPair {
    /// The line in the file, where the header is line 1, or the place in a JSON list, from 1.
    pub row: u64,
    pub source: String,
    pub dest: String,
    pub secret: Option<SecretString>,
}

/// UTF-8, with or without a byte order mark. The header names the two columns, in any order; other columns are ignored.
/// Stops after the first pair that is over the limit.
pub fn read_csv(bytes: &[u8]) -> Result<Vec<RawPair>, Vec<String>> {
    let refused = |text: &str| Err(vec![text.to_owned()]);
    let mut reader = ReaderBuilder::new().flexible(true).from_reader(bytes);
    // Reading from memory does not fail.
    let header = reader.byte_headers().cloned().unwrap_or_default();
    if header.is_empty() {
        return refused("CSV is empty; expected a header 'source_mailbox,destination_mailbox'.");
    }
    let column = |name: &str| {
        let mut names = header.iter().map(<[u8]>::trim_ascii);
        names.position(|found| found.eq_ignore_ascii_case(name.as_bytes()))
    };
    let (Some(source), Some(dest)) = (column("source_mailbox"), column("destination_mailbox"))
    else {
        return refused("CSV header must contain 'source_mailbox' and 'destination_mailbox'.");
    };
    let rows = reader.byte_records().map_while(Result::ok);
    let pairs = rows.take(MOST_PAIRS + 1).map(|row| {
        // Text in another encoding is no address: `check` refuses this sign and names the row.
        let text = |at| str::from_utf8(row.get(at).unwrap_or_default()).unwrap_or("\u{FFFD}");
        RawPair {
            row: line(bytes, &row),
            source: text(source).to_owned(),
            dest: text(dest).to_owned(),
            secret: None,
        }
    });
    let pairs: Vec<_> = pairs.collect();
    if pairs.is_empty() {
        return refused("CSV contains no mailbox pairs.");
    }
    Ok(pairs)
}

/// The position of a record is the end of the one before it, so the empty lines between them are not counted yet.
fn line(bytes: &[u8], row: &csv::ByteRecord) -> u64 {
    let Some(at) = row.position() else { return 0 };
    let start = usize::try_from(at.byte()).unwrap_or(usize::MAX);
    let rest = bytes.get(start..).unwrap_or_default().iter();
    let empty = rest.take_while(|byte| matches!(byte, b'\r' | b'\n'));
    at.line() + empty.map(|byte| u64::from(*byte == b'\n')).sum::<u64>()
}

/// For each row the first of: blank, invalid, duplicate. Up to 100 texts, in the order of the rows.
pub fn check(pairs: Vec<RawPair>) -> Result<Vec<Pair>, Vec<String>> {
    let (mut good, mut errors) = (Vec::with_capacity(pairs.len()), Vec::new());
    let mut seen = HashSet::new();
    for pair in pairs {
        let (row, source, dest) = (pair.row, pair.source.trim(), pair.dest.trim());
        // CONTRACTS section 3, "Same address". Also for a row with another mistake: the next upload would show it.
        let first = seen.insert(source.to_ascii_lowercase());
        let error = if source.is_empty() || dest.is_empty() {
            format!("Blank mailbox value at row {row}.")
        } else {
            match (Account::parse(source), Account::parse(dest)) {
                (Ok(source), Ok(dest)) if first => {
                    let secret = pair.secret;
                    good.push(Pair {
                        source,
                        dest,
                        source_secret: secret.filter(|text| !text.expose_secret().is_empty()),
                    });
                    continue;
                }
                (Ok(_), Ok(_)) => format!("duplicate source mailbox '{source}' at row {row}."),
                _ => format!("Invalid mailbox address at row {row}."),
            }
        };
        errors.push(error);
        if errors.len() == MOST_ERRORS {
            break;
        }
    }
    if errors.is_empty() {
        Ok(good)
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "source_mailbox,destination_mailbox";

    /// Each pair as `source destination`, or the texts.
    fn read(text: impl AsRef<[u8]>) -> Result<Vec<String>, Vec<String>> {
        let pairs = check(read_csv(text.as_ref())?)?;
        let shown = pairs
            .iter()
            .map(|pair| format!("{} {}", pair.source.as_str(), pair.dest.as_str()));
        Ok(shown.collect())
    }

    #[track_caller]
    fn is(text: impl AsRef<[u8]>, expected: &[&str]) {
        assert_eq!(read(text).unwrap(), expected);
    }

    #[track_caller]
    fn refused(text: impl AsRef<[u8]>, expected: &[&str]) {
        assert_eq!(read(text).unwrap_err(), expected);
    }

    #[test]
    fn the_inputs_of_the_old_parser_have_the_same_answers() {
        is(
            format!("{H}\na@old.com,a@new.com\nb@old.com,b@new.com\n"),
            &["a@old.com a@new.com", "b@old.com b@new.com"],
        );
        is(
            "SOURCE_MAILBOX,Destination_Mailbox\nx@old.com,x@new.com\n",
            &["x@old.com x@new.com"],
        );
        refused(
            "a@old.com,a@new.com\n",
            &["CSV header must contain 'source_mailbox' and 'destination_mailbox'."],
        );
        refused(
            format!("{H}\na@old.com,\n"),
            &["Blank mailbox value at row 2."],
        );
        refused(
            format!("{H}\na@old.com,a@new.com\na@old.com,c@new.com\n"),
            &["duplicate source mailbox 'a@old.com' at row 3."],
        );
        let empty = "CSV is empty; expected a header 'source_mailbox,destination_mailbox'.";
        refused("", &[empty]);
        refused(format!("{H}\n"), &["CSV contains no mailbox pairs."]);
        refused(
            format!("{H}\nalice,a@new.com\n"),
            &["Invalid mailbox address at row 2."],
        );
        refused(
            format!("{H}\nA@old.com,x@n.com\na@OLD.com,y@n.com\n"),
            &["duplicate source mailbox 'a@OLD.com' at row 3."],
        );
        is(
            "destination_mailbox,note,source_mailbox\nd@n.com,hi,s@o.com\n",
            &["s@o.com d@n.com"],
        );
        is(
            format!("\u{FEFF}{H}\na@old.com,a@new.com\n"),
            &["a@old.com a@new.com"],
        );
        for nothing in ["\u{FEFF}", "\n\r\n"] {
            refused(nothing, &[empty]);
        }
    }

    #[test]
    fn a_row_is_named_by_its_line_in_the_file() {
        // Empty lines, a name over two lines, and both kinds of line ends.
        for end in ["\n", "\r\n"] {
            let lines = [
                "",
                "source_mailbox,destination_mailbox,note",
                "",
                "a,b@n.c",
                "",
                "",
                "c@o.c,c@n.c,\"two",
                "lines\"",
                " , ",
                "\" d@o.c \",d@n.c",
                "D@o.c,d@n.c",
                "only@o.c",
            ];
            refused(
                lines.join(end),
                &[
                    "Invalid mailbox address at row 4.",
                    "Blank mailbox value at row 9.",
                    "duplicate source mailbox 'D@o.c' at row 11.",
                    "Blank mailbox value at row 12.",
                ],
            );
        }
        // Not UTF-8. The other columns may hold anything.
        let mut file = format!("{H},note\n").into_bytes();
        file.extend(b"a@o.c,a@n.c,M\xfcller\nm\xfcller@o.c,b@n.c\n");
        refused(file, &["Invalid mailbox address at row 3."]);
    }

    #[test]
    fn at_most_100_mistakes_are_named() {
        let rows = |count: usize| format!("{H}\n{}", "a,b\n".repeat(count));
        assert_eq!(read(rows(99)).unwrap_err().len(), 99);
        let errors = read(rows(200)).unwrap_err();
        assert_eq!(errors.len(), 100);
        assert_eq!(errors[99], "Invalid mailbox address at row 101.");
        // A file of 5 MiB can have two million rows.
        let many = read_csv(rows(MOST_PAIRS * 2).as_bytes()).ok().unwrap();
        assert_eq!(many.len(), MOST_PAIRS + 1);
    }

    #[test]
    fn only_the_letters_a_to_z_have_no_case() {
        let file = format!("{H}\n\u{e4}@o.c,a@n.c\n\u{c4}@o.c,a@n.c\n");
        assert_eq!(read(file).unwrap().len(), 2);
    }
}
