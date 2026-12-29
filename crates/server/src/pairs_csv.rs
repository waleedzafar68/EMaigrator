//! Pairs of mailboxes: the CSV, and the checks that every pair goes through, also one that came as JSON.
//! The texts name the row, so that a person finds the mistake in the file.

use std::collections::HashSet;

use csv_core::{ReadRecordResult, Reader, ReaderBuilder};
use emaigrator_core::Account;
use emaigrator_engine::Pair;
use secrecy::{ExposeSecret, SecretString};

/// Of one job.
pub const MOST_PAIRS: usize = 10_000;
pub(crate) const MOST_ERRORS: usize = 100;

pub struct RawPair {
    /// The line in the file, where the header is line 1, or the place in a JSON list, from 1.
    pub row: u64,
    pub source: String,
    pub dest: String,
    /// `None`: the file has no column for it.
    pub secret: Option<SecretString>,
}

/// UTF-8, with or without a byte order mark. The header names the two columns, in any order, and `source_password` where
/// each source mailbox has its own; other columns are ignored. No text shows what a row holds: it can be a password.
/// Each line is read on its own, so that an open quote cannot swallow the lines after it.
/// Stops after the first pair that is over the limit.
pub fn read_csv(bytes: &[u8]) -> Result<Vec<RawPair>, Vec<String>> {
    let refused = |text: &str| Err(vec![text.to_owned()]);
    if bytes.starts_with(b"\xFF\xFE") || bytes.starts_with(b"\xFE\xFF") {
        return refused("Save the file as CSV UTF-8 and upload it again.");
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let mut lines = (1..).zip(lines(bytes)).filter(|(row, line)| {
        // What Excel ("sep=") and Export-Csv of Windows ("#TYPE") write above the header.
        let note = line.starts_with(b"sep=") || line.starts_with(b"#TYPE");
        !(line.is_empty() || *row == 1 && note)
    });
    let Some((first, header)) = lines.next() else {
        return refused("CSV is empty; expected a header 'source_mailbox,destination_mailbox'.");
    };
    let found = b",;\t".iter().find_map(|&separator| {
        let mut rows = Rows::new(separator);
        let (header, open) = rows.fields(header);
        let column = |name: &str| {
            let mut names = header.iter().map(|found| found.trim_ascii());
            names.position(|found| found.eq_ignore_ascii_case(name.as_bytes()))
        };
        let (source, dest) = (column("source_mailbox")?, column("destination_mailbox")?);
        let password = column("source_password").map(|at| (at, header.len()));
        let mut names = header
            .iter()
            .map(|name| name.trim_ascii().to_ascii_lowercase());
        let of_passwords = names
            .clone()
            .filter(|name| name == b"source_password")
            .count();
        let is_unclear =
            of_passwords != 1 && names.any(|name| name.windows(8).any(|part| part == b"password"));
        Some((rows, separator, [source, dest], password, open, is_unclear))
    });
    let Some((mut rows, separator, [source, dest], password, open, is_unclear)) = found else {
        return refused(
            "CSV header must contain 'source_mailbox' and 'destination_mailbox'. Each column name must stand in a cell of its own. The names and the rows must use the same separator, for example a comma.",
        );
    };
    if is_unclear {
        return refused(
            "CSV header must name the column of the passwords 'source_password', and only once. Each column name must stand in a cell of its own. The names and the rows must use the same separator, for example a comma.",
        );
    }
    let text = |row| format!("Row {row} opens a quote that does not end in the same line.");
    let (mut pairs, mut errors) = (Vec::new(), Vec::new());
    if open {
        errors.push(text(first));
    }
    for (row, line) in lines {
        let (found, open) = rows.fields(line);
        if open {
            errors.push(text(row));
        } else if found.iter().any(|field| !field.is_empty()) {
            // Text in another encoding is no address: `check` refuses this sign and names the row.
            let text = |at: usize| {
                str::from_utf8(found.get(at).copied().unwrap_or_default()).unwrap_or("\u{FFFD}")
            };
            let secret = match password {
                Some((_, columns)) if found.len() > columns || has_text_after_quote(line, separator) => Err(
                    "has a separator or a quote in the wrong place. Put a name or a password that holds one in double quotes, and write each quote in it twice.",
                ),
                // Taken as it is: a space can be a part of a password.
                Some((at, _)) => str::from_utf8(found.get(at).copied().unwrap_or_default())
                    .map(|text| Some(text.into()))
                    .map_err(|_| "has a password that is not UTF-8 text. Save the file as CSV UTF-8 and upload it again."),
                None => Ok(None),
            };
            match secret {
                Ok(secret) => pairs.push(RawPair {
                    row,
                    source: text(source).to_owned(),
                    dest: text(dest).to_owned(),
                    secret,
                }),
                Err(problem) => errors.push(format!("Row {row} {problem}")),
            }
        }
        if pairs.len() > MOST_PAIRS || errors.len() == MOST_ERRORS {
            break;
        }
    }
    if !errors.is_empty() {
        errors.extend(check(pairs, None, None).err().into_iter().flatten());
        errors.truncate(MOST_ERRORS);
        return Err(errors);
    }
    if pairs.is_empty() {
        return refused("CSV contains no mailbox pairs.");
    }
    Ok(pairs)
}

/// Lines end with LF, CR LF or CR.
fn lines(mut rest: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        let end = rest.iter().position(|byte| matches!(byte, b'\n' | b'\r'));
        let (line, tail) = rest.split_at(end.unwrap_or(rest.len()));
        let ended = !rest.is_empty();
        rest = tail
            .strip_prefix(b"\r\n")
            .or_else(|| tail.get(1..))
            .unwrap_or_default();
        ended.then_some(line)
    })
}

/// Whether text follows a closing quote, as in `"hun"ter2`. The parser would only leave the quotes out.
fn has_text_after_quote(line: &[u8], separator: u8) -> bool {
    let mut rest = line;
    loop {
        if let Some(mut quoted) = rest.strip_prefix(b"\"") {
            // A doubled quote is a sign of the text.
            loop {
                let Some(end) = quoted.iter().position(|&byte| byte == b'"') else {
                    return false;
                };
                rest = &quoted[end + 1..];
                match rest.strip_prefix(b"\"") {
                    Some(more) => quoted = more,
                    None => break,
                }
            }
            if rest.first().is_some_and(|&byte| byte != separator) {
                return true;
            }
        }
        match rest.iter().position(|&byte| byte == separator) {
            Some(end) => rest = &rest[end + 1..],
            None => return false,
        }
    }
}

/// Reads line after line with one parser. `csv::Reader` would have to be made anew for each, 5 MiB took it 30 s.
struct Rows {
    parser: Reader,
    text: Vec<u8>,
    ends: Vec<usize>,
}

impl Rows {
    fn new(separator: u8) -> Self {
        Self {
            parser: ReaderBuilder::new().delimiter(separator).build(),
            text: Vec::new(),
            ends: Vec::new(),
        }
    }

    /// The fields, and whether a quote is still open at the end of the line.
    fn fields(&mut self, line: &[u8]) -> (Vec<&[u8]>, bool) {
        // A line has at most one field more than it has bytes. The end of the line needs a place too.
        let most = self.text.len().max(line.len() + 1);
        self.text.resize(most, 0);
        self.ends.resize(most, 0);
        self.parser.reset();
        let (_, _, text, count) = self
            .parser
            .read_record(line, &mut self.text, &mut self.ends);
        let (text, ends) = (&mut self.text[text..], &mut self.ends[count..]);
        let (end, _, _, more) = self.parser.read_record(b"\n", text, ends);
        let ends = &self.ends[..count + more];
        let starts = std::iter::once(&0).chain(ends);
        let fields = starts
            .zip(ends)
            .map(|(start, end)| &self.text[*start..*end]);
        (fields.collect(), end != ReadRecordResult::Record)
    }
}

/// For each row the first of: blank, invalid, duplicate, another destination, no password. Up to 100 texts, in the order of the rows.
/// A file without the column of the passwords is named once, not for each row.
/// `with_secret`: the source accounts that need no new password. `None`: no pair needs one.
/// `only_dest`: the account of a destination whose password opens no other mailbox. Several old mailboxes may go into it.
pub fn check(
    pairs: Vec<RawPair>,
    with_secret: Option<&[Account]>,
    only_dest: Option<&Account>,
) -> Result<Vec<Pair>, Vec<String>> {
    let (mut good, mut errors) = (Vec::with_capacity(pairs.len()), Vec::new());
    let mut seen = HashSet::new();
    let mut lacks_column = false;
    let known = with_secret.map(|accounts| {
        let accounts = accounts.iter().map(|one| one.as_str().to_ascii_lowercase());
        accounts.collect::<HashSet<_>>()
    });
    for pair in pairs {
        let (row, source, dest) = (pair.row, pair.source.trim(), pair.dest.trim());
        // CONTRACTS section 3, "Same address". Also for a row with another mistake: the next upload would show it.
        let folded = source.to_ascii_lowercase();
        let has_secret = known.as_ref().is_none_or(|known| known.contains(&folded));
        let first = seen.insert(folded);
        let is_other = only_dest.is_some_and(|only| !only.as_str().eq_ignore_ascii_case(dest));
        let error = if source.is_empty() || dest.is_empty() {
            format!("Row {row}: a mailbox is missing.")
        } else {
            match (Account::parse(source), Account::parse(dest)) {
                (Ok(_), Ok(_)) if first && is_other => {
                    format!(
                        "Destination mailbox at row {row} is not the account of the connection."
                    )
                }
                (Ok(from), Ok(to)) if first => {
                    let has_column = pair.secret.is_some();
                    let source_secret = pair.secret.filter(|text| !text.expose_secret().is_empty());
                    if source_secret.is_some() || has_secret {
                        good.push(Pair {
                            source: from,
                            dest: to,
                            source_secret,
                        });
                        continue;
                    }
                    if has_column {
                        format!("No password for '{source}' at row {row}.")
                    } else if lacks_column {
                        continue;
                    } else {
                        lacks_column = true;
                        "The file has no column source_password. Add it with the password of each old mailbox.".to_owned()
                    }
                }
                (Ok(_), Ok(_)) => format!("Row {row}: the source mailbox {source} is there twice."),
                _ => format!("Row {row}: a mailbox address is not valid."),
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
        let pairs = check(read_csv(text.as_ref())?, None, None)?;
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
            &[
                "CSV header must contain 'source_mailbox' and 'destination_mailbox'. Each column name must stand in a cell of its own. The names and the rows must use the same separator, for example a comma.",
            ],
        );
        refused(
            format!("{H}\na@old.com,\n"),
            &["Row 2: a mailbox is missing."],
        );
        refused(
            format!("{H}\na@old.com,a@new.com\na@old.com,c@new.com\n"),
            &["Row 3: the source mailbox a@old.com is there twice."],
        );
        let empty = "CSV is empty; expected a header 'source_mailbox,destination_mailbox'.";
        refused("", &[empty]);
        refused(format!("{H}\n"), &["CSV contains no mailbox pairs."]);
        refused(
            format!("{H}\nalice,a@new.com\n"),
            &["Row 2: a mailbox address is not valid."],
        );
        refused(
            format!("{H}\nA@old.com,x@n.com\na@OLD.com,y@n.com\n"),
            &["Row 3: the source mailbox a@OLD.com is there twice."],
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
        for end in ["\n", "\r\n", "\r"] {
            let lines = [
                "",
                " Source_Mailbox ,\tdestination_mailbox,note",
                "",
                "a,b@n.c",
                "",
                ",,",
                "c@o.c,c@n.c,\"one, two\"",
                "",
                " , ",
                "\" d@o.c \",d@n.c",
                "D@o.c,d@n.c",
                "only@o.c",
                "\"\",\"\"",
                "x@o.c,x",
                "X@o.c,x@n.c",
            ];
            refused(
                lines.join(end),
                &[
                    "Row 4: a mailbox address is not valid.",
                    "Row 9: a mailbox is missing.",
                    "Row 11: the source mailbox D@o.c is there twice.",
                    "Row 12: a mailbox is missing.",
                    "Row 14: a mailbox address is not valid.",
                    "Row 15: the source mailbox X@o.c is there twice.",
                ],
            );
        }
        // Not UTF-8. The other columns may hold anything.
        let mut file = format!("{H},note\n").into_bytes();
        file.extend(b"a@o.c,a@n.c,M\xfcller\nm\xfcller@o.c,b@n.c\n");
        refused(file, &["Row 3: a mailbox address is not valid."]);
    }

    #[test]
    fn at_most_100_mistakes_are_named() {
        let rows = |count: usize| format!("{H}\n{}", "a,b\n".repeat(count));
        assert_eq!(read(rows(99)).unwrap_err().len(), 99);
        let errors = read(rows(200)).unwrap_err();
        assert_eq!(errors.len(), 100);
        assert_eq!(errors[99], "Row 101: a mailbox address is not valid.");
        // A file of 5 MiB can have two million rows.
        let many = read_csv(rows(MOST_PAIRS * 2).as_bytes()).ok().unwrap();
        assert_eq!(many.len(), MOST_PAIRS + 1);
    }

    /// It would swallow the pairs up to the next quote.
    #[test]
    fn a_quote_ends_in_its_own_line() {
        let open = |row| format!("Row {row} opens a quote that does not end in the same line.");
        let rows = |n| format!("{n}@o.c,b@n.c,\n");
        let rows = (0..5000).map(rows).collect::<String>();
        let file = format!("{H},note\na@o.c,a@n.c,\"5 inch\n{rows}c@o.c,c@n.c,6\" or \"7\n");
        refused(file, &[&open(2)]);
        // Every row is looked at, also after such a one.
        let file = format!("{H},note\r\na@o.c,a@n.c,\"two\r\nlines\"\r\nb@o.c,b@n.c,\"x\r\n");
        refused(file, &[&open(2), &open(4), "Row 3: a mailbox is missing."]);
        refused(format!("{H},\"note\na@o.c,a@n.c,\n"), &[&open(1)]);
        let closed = format!("{H},note\na@o.c,a@n.c,5\" wide\nb@o.c,b@n.c,\"5\"\" wide\"\n");
        is(closed, &["a@o.c a@n.c", "b@o.c b@n.c"]);
        // At most 100, of both kinds together.
        for count in [99, 200] {
            let many = format!("{H}\n{}{}", "a@o.c,\"\n".repeat(count), "a,b\n".repeat(9));
            assert_eq!(read(many).unwrap_err().len(), 100);
        }
    }

    #[test]
    fn files_of_excel_and_windows_are_read() {
        let text = "source_mailbox,destination_mailbox\r\na@o.c,a@n.c\r\n";
        let pair = ["a@o.c a@n.c"];
        for file in [
            text.replace(',', ";"),
            text.replace(',', "\t"),
            format!("sep=,\r\n{text}"),
            format!("\u{FEFF}sep=;\r\n{}", text.replace(',', ";")),
            "#TYPE System.Management.Automation.PSCustomObject\r\n\"source_mailbox\",\"destination_mailbox\"\r\n\"a@o.c\",\"a@n.c\"\r\n"
                .to_owned(),
        ] {
            is(file, &pair);
        }
        // The line counts.
        refused(
            format!("sep=;\n{}\na;b\n", H.replace(',', ";")),
            &["Row 3: a mailbox address is not valid."],
        );
        // Below the header it is a row like any other.
        is(format!("{H}\nsep=a@o.c,a@n.c\n"), &["sep=a@o.c a@n.c"]);
        for (mark, order) in [
            (b"\xFF\xFE", u16::to_le_bytes as fn(u16) -> [u8; 2]),
            (b"\xFE\xFF", u16::to_be_bytes),
        ] {
            for text in [text.to_owned(), text.replace(',', "\t")] {
                let mut file = mark.to_vec();
                file.extend(text.encode_utf16().flat_map(order));
                refused(file, &["Save the file as CSV UTF-8 and upload it again."]);
            }
        }
        let empty = "CSV is empty; expected a header 'source_mailbox,destination_mailbox'.";
        refused("sep=;\n", &[empty]);
    }

    #[test]
    fn only_the_letters_a_to_z_have_no_case() {
        let file = format!("{H}\n\u{e4}@o.c,a@n.c\n\u{c4}@o.c,a@n.c\n");
        assert_eq!(read(file).unwrap().len(), 2);
    }

    /// Each password, `-` for none.
    fn passwords(text: impl AsRef<[u8]>) -> Vec<String> {
        let pairs = check(read_csv(text.as_ref()).unwrap(), None, None).unwrap();
        let shown = pairs.into_iter().map(|pair| match pair.source_secret {
            Some(secret) => secret.expose_secret().to_owned(),
            None => "-".to_owned(),
        });
        shown.collect()
    }

    #[test]
    fn the_third_column_holds_the_passwords_as_they_are() {
        let rows = "a@o.c,a@n.c,plain\r\n b@o.c ,b@n.c, two spaces \r\nc@o.c,c@n.c,\"one, \"\"two\"\" \"\r\n\
            d@o.c,d@n.c,\r\ne@o.c,e@n.c\r\nf@o.c,f@n.c,\"\"\r\ng@o.c,g@n.c,;pa\"ss\u{e4}\r\n";
        let expected = [
            "plain",
            " two spaces ",
            "one, \"two\" ",
            "-",
            "-",
            "-",
            ";pa\"ss\u{e4}",
        ];
        let file = format!("\u{FEFF}{H},source_password\r\n{rows}");
        assert_eq!(passwords(&file), expected);
        // As a spreadsheet program in another country saves it.
        let file = "Destination_Mailbox; Source_Password ;SOURCE_MAILBOX\r\n\
            a@n.c;\" x;y \";a@o.c\r\nb@n.c;1,5;b@o.c\r\n";
        assert_eq!(passwords(file), [" x;y ", "1,5"]);
        assert_eq!(read(file).unwrap(), ["a@o.c a@n.c", "b@o.c b@n.c"]);
        // Without the column nobody has a password.
        let file = format!("{H},note\na@o.c,a@n.c,hunter2\n");
        assert_eq!(passwords(file), ["-"]);
    }

    /// Else the passwords of a whole file would be left out without a word.
    #[test]
    fn a_password_column_with_another_name_is_refused() {
        let text = "CSV header must name the column of the passwords 'source_password', and only once. Each column name must stand in a cell of its own. The names and the rows must use the same separator, for example a comma.";
        // The template of the page, after a spreadsheet program that separates with `;`.
        refused(
            format!("{H},source_password;;\na@o.c;a@n.c;hunter2\n"),
            &[text],
        );
        for names in [
            "password",
            " Source PassWord ",
            "source_passwords",
            "source_password,SOURCE_PASSWORD",
        ] {
            let file = format!("{H},{names}\na@o.c,a@n.c,hunter2,hunter2\n");
            refused(file, &[text]);
        }
        let file = format!("{H},source_password,password_hint\na@o.c,a@n.c,right,wrong\n");
        assert_eq!(passwords(file), ["right"]);
    }

    /// The parser would drop the quotes, and `"hun"ter2` be stored as `hunter2`.
    #[test]
    fn text_after_a_closing_quote_is_refused_when_there_are_passwords() {
        let text = |row| {
            format!(
                "Row {row} has a separator or a quote in the wrong place. Put a name or a password that holds one in double quotes, and write each quote in it twice."
            )
        };
        let bad = ["\"hun\"ter2", "\"\"hunter2", "\"hunter2\" ", "\"a\"\"b\"c"];
        for password in bad {
            let file = format!("{H},source_password\na@o.c,a@n.c,x\nb@o.c,b@n.c,{password}\n");
            refused(file, &[&text(3)]);
        }
        let file = "source_password;source_mailbox;destination_mailbox\n\"hun\"ter2;a@o.c;a@n.c\n";
        refused(file, &[&text(2)]);
        // Any column: a name, and as the text says to write it.
        let file = |name| format!("{H},name,source_password\na@o.c,a@n.c,{name},hunter2\n");
        refused(file("\"Ann\" Lee"), &[&text(2)]);
        assert_eq!(passwords(file("\"\"\"Ann\"\" Lee\"")), ["hunter2"]);
        let good = [
            ("hun\"ter\"2", "hun\"ter\"2"),
            ("\"\"\"hunter2\"\"\"", "\"hunter2\""),
            ("\"a,\"\"b\"", "a,\"b"),
        ];
        for (written, password) in good {
            let file = format!("{H},source_password\na@o.c,a@n.c,{written}\n");
            assert_eq!(passwords(file), [password]);
        }
        // Such a file was read before there were passwords.
        let file = format!("{H},note\na@o.c,a@n.c,\"5\" wide\n");
        is(file, &["a@o.c a@n.c"]);
    }

    /// A part of a password would be stored, and the rest of it be taken for something else. No text shows either.
    #[test]
    fn a_row_with_more_fields_than_the_header_is_refused_when_there_are_passwords() {
        let text = |row| {
            format!(
                "Row {row} has a separator or a quote in the wrong place. Put a name or a password that holds one in double quotes, and write each quote in it twice."
            )
        };
        let file = format!("{H},source_password\na@o.c,a@n.c,hunter2\nb@o.c,b@n.c,hun,ter2\n");
        refused(file, &[&text(3)]);
        let file = "source_password,source_mailbox,destination_mailbox\nhun,ter2,a@o.c,a@n.c\n";
        refused(file, &[&text(2)]);
        // Such a file was read before there were passwords.
        is(format!("{H}\na@o.c,a@n.c,more\n"), &["a@o.c a@n.c"]);
    }

    #[test]
    fn no_text_shows_a_password() {
        let head = format!("{H},source_password\n");
        let mut other = format!("{head}a@o.c,a@n.c,hunter").into_bytes();
        other.extend(b"\xfc2\n");
        refused(
            other,
            &[
                "Row 2 has a password that is not UTF-8 text. Save the file as CSV UTF-8 and upload it again.",
            ],
        );
        for row in [
            "a@o.c,a@n.c,\"hunter2",
            "hunter2,a@n.c,hunter2",
            "a@o.c,,hunter2",
            "a@o.c,hunter2,hunter2",
            ",hunter2",
        ] {
            let texts = read(format!("{head}{row}\n")).unwrap_err().concat();
            assert!(
                texts.contains("Row 2") && !texts.contains("hunter2"),
                "{texts}"
            );
        }
        let texts = read("hunter2,source_password\nhunter2\n")
            .unwrap_err()
            .concat();
        assert!(!texts.contains("hunter2"), "{texts}");
    }

    #[test]
    fn a_pair_without_a_password_is_named_once_and_last() {
        let known = ["Own@o.c", "kept@o.c"].map(|text| Account::parse(text).unwrap());
        let asked = |text: &str| check(read_csv(text.as_bytes())?, Some(&known), None);
        let file = format!(
            "{H},source_password\nown@O.c,a@n.c,\nKEPT@o.c,b@n.c\nnew@o.c,c@n.c,x\nlacks@o.c,d@n.c,\n\
             ,e@n.c,\nlacks@o.c,f@n.c,\nbad,g@n.c,\n"
        );
        let expected = [
            "No password for 'lacks@o.c' at row 5.",
            "Row 6: a mailbox is missing.",
            "Row 7: the source mailbox lacks@o.c is there twice.",
            "Row 8: a mailbox address is not valid.",
        ];
        assert_eq!(asked(&file).unwrap_err(), expected);
        let good = file.lines().take(4).collect::<Vec<_>>().join("\n");
        assert_eq!(asked(&good).unwrap().len(), 3);
        assert_eq!(
            read(file.lines().take(5).collect::<Vec<_>>().join("\n"))
                .unwrap()
                .len(),
            4
        );
        let rows: Vec<_> = (0..200).map(|n| format!("{n}@o.c,a@n.c")).collect();
        let many = rows.join("\n");
        let file = format!("{H},source_password\n{many}");
        assert_eq!(asked(&file).unwrap_err().len(), 100);
        // The one thing to correct, once. Every other mistake is still named.
        let expected = [
            "The file has no column source_password. Add it with the password of each old mailbox.",
            "Row 203: a mailbox address is not valid.",
        ];
        assert_eq!(
            asked(&format!("{H}\nown@o.c,a@n.c\n{many}\nbad,b@n.c")).unwrap_err(),
            expected
        );
    }
}
