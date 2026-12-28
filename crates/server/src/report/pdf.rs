//! The verification report as pages to print and to sign.
//!
//! `layout` places the texts without a font, `Pen` draws them. Names of folders come from strangers: nothing in them may
//! turn the text beside them around, leave its column or stop the report.

use std::{
    cell::Cell,
    collections::{HashMap, VecDeque},
    ops::Range,
    sync::LazyLock,
};

use emaigrator_core::FolderPath;
use emaigrator_engine::{FolderResult, Mailbox};
use harfrust::{Buffer, BufferFlags, Direction, Script, ShapeOptions, ShapePlan, ShaperFont};
use krilla::{
    Document,
    color::luma,
    geom::{PathBuilder, Point, Rect},
    metadata::Metadata,
    page::PageSettings,
    paint::Fill,
    surface::Surface,
    text::{GlyphId, KrillaGlyph},
};
use unicode_bidi::{BidiClass, Level, ParagraphBidiInfo, bidi_class};

use super::{
    COMMAND, NO_TOTAL, check, columns, covered, dates, few, grouped, new_address, run_name, status,
    steps, table_notes,
    verdict::{MAIL_ONLY, Verdict, not_copied, signed, whose},
};
use crate::routes::results::{RunResult, moment};

/// A4, landscape, in points.
const PAGE: (f32, f32) = (841.89, 595.28);
const MARGIN: f32 = 40.0;
const RIGHT: f32 = PAGE.0 - MARGIN;
const BOTTOM: f32 = PAGE.1 - MARGIN;
const WIDTH: f32 = RIGHT - MARGIN;

const RESULT: f32 = 14.0;
const HEAD: f32 = 11.0;
const BODY: f32 = 9.0;
/// From one line to the next, in font sizes.
const LINE: f32 = 1.4;
/// No letter of the bold face is wider than this beside `widest`.
const BOLDER: f32 = 1.12;

/// A row of the table with one line, and what each further line adds.
const ROW: f32 = 15.0;
const MORE: f32 = 11.0;
/// The widths of the row number and of one of the six numbers.
const ROW_NUMBER: f32 = 42.0;
const NUMBER: f32 = 56.0;
/// Between what the migration did and what the check found.
const SPLIT: f32 = 10.0;
/// Where the numbers begin.
const NUMBERS: f32 = RIGHT - 6.0 * NUMBER - SPLIT;
/// Between two columns.
const GAP: f32 = 4.0;

/// So many names of folders stand in the lines above the table, and each is cut there after so many letters.
const MOST_NAMES: usize = 10;
const MOST_LETTERS: usize = 90;
/// A longer text is cut before anybody measures it.
const MOST_MEASURED: usize = 400;
/// So many letters of a name are read. No column and no line has room for more.
const MOST_READ: usize = 150;
/// More marks than this on one letter would grow into the lines above and below.
const MOST_MARKS: usize = 3;

/// Begins and ends a piece whose direction is its own: no name moves what stands beside it.
const ISOLATE: char = '\u{2068}';
const END_ISOLATE: char = '\u{2069}';
const BETWEEN: &str = " › ";
/// In place of the first levels of a folder.
const FRONT: &str = "… › ";
/// `BETWEEN` is wider than that, in font sizes.
const LEAST_BETWEEN: f32 = 0.8;
/// For a sign that no font has.
const BOX: &str = "□";
/// How high the head of the table is, and the line of the totals with its bars.
const TABLE_HEAD: f32 = 43.0;
const TOTALS: f32 = 20.0;
/// Around the list of the mailboxes, and above the sentence that somebody signs.
const SPACE: f32 = 4.0;
/// The width of the names of the columns where they are explained.
const TERM: f32 = 120.0;

/// The first one is for bold texts only. Then in the order in which they are tried. The last one draws an empty box for what it does not have.
const FONTS: [(&str, &[u8]); 8] = [
    (
        "NotoSans-Bold.ttf",
        include_bytes!("../../assets/fonts/NotoSans-Bold.ttf"),
    ),
    (
        "NotoSans-Regular.ttf",
        include_bytes!("../../assets/fonts/NotoSans-Regular.ttf"),
    ),
    (
        "NotoSansArabic-Regular.ttf",
        include_bytes!("../../assets/fonts/NotoSansArabic-Regular.ttf"),
    ),
    (
        "NotoSansHebrew-Regular.ttf",
        include_bytes!("../../assets/fonts/NotoSansHebrew-Regular.ttf"),
    ),
    (
        "NotoSansDevanagari-Regular.ttf",
        include_bytes!("../../assets/fonts/NotoSansDevanagari-Regular.ttf"),
    ),
    (
        "NotoSansThai-Regular.ttf",
        include_bytes!("../../assets/fonts/NotoSansThai-Regular.ttf"),
    ),
    (
        "NanumGothic-Regular.ttf",
        include_bytes!("../../assets/fonts/NanumGothic-Regular.ttf"),
    ),
    (
        "DroidSansFallbackFull.ttf",
        include_bytes!("../../assets/fonts/DroidSansFallbackFull.ttf"),
    ),
];

#[derive(thiserror::Error, Debug)]
pub(crate) enum PdfError {
    #[error("a font of the program cannot be read")]
    Font,
    #[error("the size of a page or a line is wrong")]
    Size,
    #[error("{0}")]
    Write(String),
}

/// One text at its place. Without text it is a bar.
struct Line {
    x: f32,
    /// Of the feet of the letters. Of a bar the upper edge.
    y: f32,
    /// A longer text is cut.
    width: f32,
    /// Of a bar the height.
    size: f32,
    /// Ends at `x + width` in place of beginning at `x`.
    is_right: bool,
    /// A bar is black then, else grey.
    is_bold: bool,
    text: String,
}

struct Paper {
    pages: Vec<Vec<Line>>,
    /// Where the next line begins.
    y: f32,
    /// How far the text stands from both margins.
    inset: f32,
    /// How much farther it stands from the left one.
    indent: f32,
    /// The widths of row, mailbox and both folders.
    names: [f32; 4],
}

impl Paper {
    /// A table with one mailbox does not name it in each row.
    fn new(is_batch: bool) -> Self {
        let spare = NUMBERS - MARGIN - ROW_NUMBER;
        let names = if is_batch {
            [ROW_NUMBER, spare / 3.0, spare / 3.0, spare / 3.0]
        } else {
            [ROW_NUMBER, 0.0, spare / 2.0, spare / 2.0]
        };
        Self {
            pages: vec![vec![]],
            y: MARGIN,
            inset: 0.0,
            indent: 0.0,
            names,
        }
    }

    fn line(&mut self, line: Line) {
        if let Some(page) = self.pages.last_mut() {
            page.push(line);
        }
    }

    fn bar(&mut self, x: f32, width: f32, height: f32, is_black: bool) {
        self.line(Line {
            x,
            y: self.y,
            width,
            size: height,
            is_right: false,
            is_bold: is_black,
            text: String::new(),
        });
    }

    /// The text of one column in the present line.
    fn put(&mut self, x: f32, width: f32, text: impl Into<String>) {
        self.set(x, width, BODY, false, text.into());
    }

    fn set(&mut self, x: f32, width: f32, size: f32, is_bold: bool, text: String) {
        if !text.is_empty() {
            self.line(Line {
                x,
                y: self.y + size * 1.1,
                width,
                size,
                is_right: false,
                is_bold,
                text,
            });
        }
    }

    /// `put` with its end at the right edge of the column.
    fn put_right(&mut self, x: f32, width: f32, text: impl Into<String>) {
        self.put(x, width, text);
        if let Some(line) = self.pages.last_mut().and_then(|page| page.last_mut()) {
            line.is_right = true;
        }
    }

    /// Over the whole page, in as many lines as it needs.
    fn paragraph(&mut self, text: &str) {
        self.write(BODY, false, text);
    }

    fn write(&mut self, size: f32, is_bold: bool, text: &str) {
        let width = WIDTH - 2.0 * self.inset - self.indent;
        // `widest` is about the regular face.
        let room = width / size / if is_bold { BOLDER } else { 1.0 };
        for line in wrap(text, room) {
            if self.y + size * LINE > BOTTOM {
                self.pages.push(vec![]);
                self.y = MARGIN;
            }
            let x = MARGIN + self.inset + self.indent;
            self.set(x, width, size, is_bold, line);
            self.y += size * LINE;
        }
    }

    /// A paragraph that begins farther to the right.
    fn indented(&mut self, by: f32, text: &str) {
        self.indent = by;
        self.paragraph(text);
        self.indent = 0.0;
    }

    fn heading(&mut self, text: &str) {
        // It does not stand alone at the end of a page.
        if self.y + 40.0 > BOTTOM {
            self.pages.push(vec![]);
            self.y = MARGIN;
        }
        self.y += 8.0;
        self.write(HEAD, true, text);
        self.y += 1.0;
    }

    /// On one page, when a page has room for it.
    fn together(&mut self, write: impl Fn(&mut Self)) {
        let mut trial = Self {
            pages: vec![vec![]],
            ..*self
        };
        write(&mut trial);
        if trial.pages.len() > 1 || trial.y > BOTTOM {
            self.pages.push(vec![]);
            self.y = MARGIN;
        }
        write(self);
    }

    /// A black frame around what `write` writes, on each page that it needs.
    fn framed(&mut self, write: impl FnOnce(&mut Self)) {
        let (first, top) = (self.pages.len() - 1, self.y);
        self.y += 5.0;
        self.inset = 8.0;
        write(self);
        self.inset = 0.0;
        self.y += 5.0;
        let last = self.pages.len() - 1;
        for (at, page) in self.pages.iter_mut().enumerate().skip(first) {
            let top = if at == first { top } else { MARGIN - 5.0 };
            let bottom = if at == last { self.y } else { BOTTOM + 5.0 };
            for (x, y, width, size) in [
                (MARGIN, top, WIDTH, 1.0),
                (MARGIN, bottom - 1.0, WIDTH, 1.0),
                (MARGIN, top, 1.0, bottom - top),
                (RIGHT - 1.0, top, 1.0, bottom - top),
            ] {
                page.push(Line {
                    x,
                    y,
                    width,
                    size,
                    is_right: false,
                    is_bold: true,
                    text: String::new(),
                });
            }
        }
    }

    /// Six numbers, or what stands in place of the last three. Bold: what is not at the destination.
    fn numbers(&mut self, counts: [i64; 3], live: Result<[i64; 3], (&str, bool)>) {
        let numbers = counts.into_iter().chain(live.into_iter().flatten());
        for (at, count) in (0..).zip(numbers) {
            let text = grouped(count);
            let is_bold = count > 0 && matches!(at, 2 | 5);
            // A number is never cut: a long one is written smaller.
            let needs: f32 = text.chars().map(widest).sum();
            self.line(Line {
                x: number_at(at) + GAP,
                y: self.y + BODY * 1.1,
                width: NUMBER - GAP,
                size: BODY.min((NUMBER - GAP) / needs / if is_bold { BOLDER } else { 1.0 }),
                is_right: true,
                is_bold,
                text,
            });
        }
        if let Err((text, is_bold)) = live {
            let x = number_at(3) + GAP;
            self.set(x, RIGHT - x, BODY, is_bold, text.to_owned());
        }
    }

    fn table_head(&mut self) {
        for (at, text) in [(0, "What the migration did"), (3, "What the check found")] {
            let (x, width) = (number_at(at) + GAP, 3.0 * NUMBER - GAP);
            self.put(x, width, text);
            self.y += BODY * LINE;
            self.bar(x, width, 0.5, false);
            self.y -= BODY * LINE;
        }
        self.y += BODY * LINE + 1.0;
        let top = self.y;
        self.y += BODY * LINE;
        let [row, mailbox, source, dest] = self.names;
        self.put_right(MARGIN, row - 2.0 * GAP, "Row");
        let mut x = MARGIN + row;
        if mailbox > 0.0 {
            self.put(x, mailbox - GAP, "Mailbox");
        }
        x += mailbox;
        self.put(x, source - GAP, "Folder");
        self.put(x + source, dest - GAP, "Destination folder");
        for (text, at) in [
            ["", "Copied"],
            ["Already", "there"],
            ["", "Failed"],
            ["", "In source"],
            ["Found at", "destination"],
            ["Missing at", "destination"],
        ]
        .into_iter()
        .zip(0..)
        {
            for (line, part) in [top, top + BODY * LINE].into_iter().zip(text) {
                if !part.is_empty() {
                    self.y = line;
                    self.put_right(number_at(at) + GAP, NUMBER - GAP, part);
                }
            }
        }
        self.y = top + 2.0 * BODY * LINE + 2.0;
        self.bar(MARGIN, WIDTH, 0.75, true);
        self.y += 1.5;
    }

    fn new_page(&mut self) {
        self.pages.push(vec![]);
        self.y = MARGIN;
        self.table_head();
    }

    /// The head does not stand alone at the end of a page: `needs` is what follows it, and some rows are nicer than one.
    fn begin_table(&mut self, needs: f32) {
        if self.y + TABLE_HEAD + needs.max(73.0) > BOTTOM {
            self.new_page();
        } else {
            self.table_head();
        }
    }

    fn row(&mut self, number: usize, folder: &FolderResult, row: Row) {
        let (top, height) = (self.y, row.height());
        let [row_width, mailbox_width, source_width, dest_width] = self.names;
        self.put_right(MARGIN, row_width - 2.0 * GAP, number.to_string());
        let mut x = MARGIN + row_width;
        for (lines, width) in [
            (row.owner, mailbox_width),
            (row.source, source_width),
            (row.dest, dest_width),
        ] {
            for line in lines {
                self.put(x, width - GAP, line);
                self.y += MORE;
            }
            self.y = top;
            x += width;
        }
        let live = all_three(folder.source_count, folder.dest_found, folder.dest_missing);
        let live = live.ok_or((check(folder).unwrap_or_default(), true));
        let counts = [
            folder.counts.migrated,
            folder.counts.skipped,
            not_copied(folder),
        ];
        self.numbers(counts.map(i64::from), live.map(|live| live.map(i64::from)));
        self.y = top + height;
    }
}

/// Where the column of one of the six numbers begins.
fn number_at(at: u8) -> f32 {
    NUMBERS + f32::from(at) * NUMBER + if at > 2 { SPLIT } else { 0.0 }
}

/// An upper bound for the width of a letter in font sizes, so that a paragraph can be cut into lines without a font.
fn widest(letter: char) -> f32 {
    match letter {
        ISOLATE | END_ISOLATE => 0.0,
        ' ' | '!' | '\'' | ',' | '.' | ':' | ';' | 'i' | 'j' | 'l' => 0.29,
        '(' | ')' | '`' | 'f' | 't' => 0.4,
        'c' | 'r' | 's' | 'z' => 0.49,
        '%' | '@' | 'M' | 'W' | 'm' => 0.95,
        'A'..='Z' | 'w' | '&' => 0.8,
        'a'..='z' | '0'..='9' => 0.62,
        '\0'..='~' => 0.65,
        _ => 1.0,
    }
}

fn wrap(text: &str, width: f32) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0.0;
    for word in text.split_inclusive(' ') {
        let needs: f32 = word.trim_end().chars().map(widest).sum();
        if used + needs > width && used > 0.0 {
            lines.push(String::new());
            used = 0.0;
        }
        for letter in word.chars() {
            // A word that is longer than a line.
            if used + widest(letter) > width && letter != ' ' {
                lines.push(String::new());
                used = 0.0;
            }
            if let Some(line) = lines.last_mut() {
                line.push(letter);
            }
            used += widest(letter);
        }
    }
    lines
}

/// A name of somebody else, without what would turn the text around or grow out of its line.
fn clean(name: &str) -> String {
    let mut marks = 0;
    let clean = name.chars().filter_map(|letter| {
        marks = if is_mark(letter) { marks + 1 } else { 0 };
        let shown = if letter.is_control() || turns_text(letter) {
            ' '
        } else {
            letter
        };
        (marks <= MOST_MARKS).then_some(shown)
    });
    let mut clean: String = clean.take(MOST_READ + 1).collect();
    if let Some((end, _)) = clean.char_indices().nth(MOST_READ) {
        clean.replace_range(end.., "…");
    }
    clean
}

/// Signs that change the direction of the text around them, or its line.
pub(crate) fn turns_text(letter: char) -> bool {
    matches!(letter,
        '\u{61C}' | '\u{200E}' | '\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn is_mark(letter: char) -> bool {
    bidi_class(letter) == BidiClass::NSM
}

/// For the middle of a text of ours.
fn isolated(name: &str) -> String {
    joined(&[clean(name)])
}

fn folder(path: &FolderPath) -> String {
    let names: Vec<_> = path.segments().iter().map(|name| clean(name)).collect();
    joined(&names)
}

/// The levels of a folder, or of a part of it. Each is a piece whose direction is its own.
fn joined(names: &[String]) -> String {
    let names: Vec<_> = names
        .iter()
        .map(|name| format!("{ISOLATE}{name}{END_ISOLATE}"))
        .collect();
    names.join(BETWEEN)
}

/// For the lines above the table.
fn short_folder(path: &FolderPath) -> String {
    let names = path.segments();
    let is_short = |names: &[String]| names.join(" › ").chars().count() <= MOST_LETTERS;
    // The last levels tell two folders apart.
    match (0..names.len()).find(|&from| is_short(&names[from..])) {
        Some(0) => folder(path),
        Some(from) => format!("{FRONT}{}", folder(&FolderPath(names[from..].to_vec()))),
        None => {
            let last = names.last().into_iter().flat_map(|name| name.chars());
            let last = isolated(&(last.take(MOST_LETTERS).collect::<String>() + "…"));
            if names.len() > 1 {
                format!("{FRONT}{last}")
            } else {
                last
            }
        }
    }
}

/// How much of the names in the table is there.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kept {
    All,
    /// Some name lost its end.
    Start,
    /// Some folder lost its first levels.
    End,
}

fn layout(run: &RunResult, way: [&str; 2], pen: &mut Pen) -> Vec<Vec<Line>> {
    let cut = Cell::new(Kept::All);
    let folder = |path: &FolderPath| {
        let short = short_folder(path);
        let letters = path.segments().join(BETWEEN).chars().count();
        if letters > MOST_LETTERS {
            let kept = if short.starts_with(FRONT) {
                Kept::End
            } else {
                Kept::Start
            };
            cut.set(cut.get().max(kept));
        }
        short
    };
    let address = |name: &str| {
        if name.chars().count() > MOST_READ {
            cut.set(cut.get().max(Kept::Start));
        }
        isolated(name)
    };
    let verdict = run.verdict(address, folder);
    let mut paper = Paper::new(run.is_batch());
    // The bold face has few scripts, and a name that is broken over two lines is hard to read.
    let one_line = |pen: &mut Pen, text: &str| {
        let is_short = wrap(text, (WIDTH - 16.0) / HEAD / BOLDER).len() == 1;
        is_short && pen.is_in_bold(text)
    };
    let untouched = verdict.untouched.as_ref().map(|open| {
        let elsewhere = open.elsewhere(|text| one_line(pen, text));
        (open.these.unwrap_or(elsewhere), elsewhere)
    });
    let (here, last) = untouched.unzip();
    above_the_table(&mut paper, run, way, &verdict, here, address, folder);
    // What has a sign that no font has. The bars have no text.
    let above = paper.pages.iter().flatten().map(|line| &line.text);
    let more = verdict.look.iter().skip(MOST_NAMES);
    for text in above.chain(more).filter(|text| !text.is_empty()) {
        pen.shape(text, false);
    }
    for text in table(&mut paper, run, pen, cut.get()) {
        paper.paragraph(&text);
    }
    if verdict.look.len() > MOST_NAMES {
        paper.heading("More mailboxes that need a look");
        for name in verdict.look.iter().skip(MOST_NAMES) {
            paper.paragraph(name);
        }
    }
    help(&mut paper, run);
    paper.together(|paper| signature(paper, run, &verdict, last));
    foot(&mut paper, run);
    paper.pages
}

fn above_the_table(
    paper: &mut Paper,
    run: &RunResult,
    [from, to]: [&str; 2],
    verdict: &Verdict,
    untouched: Option<&str>,
    address: impl Fn(&str) -> String,
    folder: impl Fn(&FolderPath) -> String,
) {
    let job = &run.job;
    paper.write(HEAD, false, "EMaigrator verification report");
    paper.paragraph(&format!("Mail migration from {from} to {to}"));
    paper.paragraph(&whose(run, address));
    paper.y += 6.0;
    paper.framed(|paper| {
        paper.write(RESULT, true, &verdict.answer);
        for name in few(&verdict.refused, 3, "") {
            paper.paragraph(&name);
        }
        for text in verdict.only_part.iter().chain(&verdict.keep) {
            paper.write(HEAD, true, text);
        }
        if let Some(next) = verdict.next {
            paper.paragraph(next);
            paper.y += SPACE;
        }
        for text in &verdict.reasons {
            paper.paragraph(text);
        }
        if !verdict.look.is_empty() {
            paper.y += SPACE;
            paper.paragraph(&format!("{}:", verdict.count));
            for name in few(&verdict.look, MOST_NAMES, ", named below the table") {
                paper.indented(10.0, &name);
            }
            paper.y += SPACE;
        }
        if let Some(keep) = untouched {
            paper.write(HEAD, true, keep);
        }
        if let Some(checked) = &verdict.checked {
            paper.paragraph(checked);
        }
    });
    paper.heading("What this migration covers");
    paper.paragraph(&format!("Dates: {}", dates(job, moment)));
    for (name, value) in covered(job, MOST_NAMES, folder) {
        paper.paragraph(&format!("{name}: {value}"));
    }
    paper.paragraph(MAIL_ONLY);
    if let Some(text) = &verdict.part {
        paper.paragraph(text);
    }
    paper.y += 6.0;
    let when = |at: Option<_>| at.map_or_else(|| "unknown".to_owned(), moment);
    paper.paragraph(&format!(
        "Status in the program: {}. Run: {}.",
        status(run),
        run_name(job)
    ));
    paper.paragraph(&format!(
        "Started: {}. Finished: {}.",
        when(job.started_at),
        when(job.finished_at)
    ));
    paper.y += 10.0;
}

/// The names of one row, as they are written.
struct Row {
    owner: Vec<String>,
    source: Vec<String>,
    dest: Vec<String>,
    kept: Kept,
}

impl Row {
    /// `owner`: the mailbox, when the table names it.
    fn new(row: &FolderResult, owner: Option<&Mailbox>, names: [f32; 4], pen: &mut Pen) -> Self {
        let [_, mailbox, source, dest] = names.map(|width| (width - GAP) / BODY);
        let lacked = std::mem::take(&mut pen.lacks_sign);
        let mut kept = Kept::All;
        let mut names = Vec::new();
        if let Some(owner) = owner {
            let to = new_address(owner).map(|dest| format!("to {}", isolated(dest)));
            for text in [Some(isolated(owner.source.as_str())), to]
                .into_iter()
                .flatten()
            {
                let cut = pen.fit(&text, mailbox, false).0;
                if cut != text {
                    kept = Kept::Start;
                }
                names.push(cut);
            }
        }
        let room = source;
        let (mut source, first) = pen.cell(&row.source, room);
        let (dest, second) = if row.dest == row.source {
            (source.clone(), first)
        } else {
            pen.cell(&row.dest, dest)
        };
        if row.to_compare > 0 {
            let count = format!("{} to compare", grouped(row.to_compare.into()));
            source.push(pen.fit(&count, room, false).0);
        }
        // A sign that was only measured, and is not in the row, does not count.
        if std::mem::replace(&mut pen.lacks_sign, lacked) {
            for text in names.iter().chain(&source).chain(&dest) {
                pen.shape(text, false);
            }
        }
        Self {
            owner: names,
            source,
            dest,
            kept: kept.max(first).max(second),
        }
    }

    fn height(&self) -> f32 {
        let lines = [&self.owner, &self.source, &self.dest].map(Vec::len);
        #[expect(clippy::cast_precision_loss, reason = "three at most")]
        let more = lines.into_iter().max().unwrap_or(1).max(1) as f32 - 1.0;
        ROW + more * MORE + 0.5
    }
}

/// Gives back the notes that belong below it. They have room on the page of the totals.
fn table(paper: &mut Paper, run: &RunResult, pen: &mut Pen, above: Kept) -> Vec<String> {
    let mailboxes: HashMap<_, _> = run.mailboxes.iter().map(|row| (row.id, row)).collect();
    let folders = &run.results.folders;
    let owner = |row: &FolderResult| {
        let owner = mailboxes.get(&row.mailbox).copied();
        owner.filter(|_| run.is_batch())
    };
    let end = |kept: Kept, pen: &Pen| {
        let notes = notes(run, kept, above, pen.lacks_sign);
        let lines: usize = notes
            .iter()
            .map(|text| wrap(text, WIDTH / BODY).len())
            .sum();
        #[expect(clippy::cast_precision_loss, reason = "a few lines")]
        let height = TOTALS + lines as f32 * BODY * LINE;
        height
    };
    let mut kept = Kept::All;
    // The totals never stand alone on a page: the last two rows go with them, and so they are measured together.
    let mut ready = VecDeque::new();
    if folders.is_empty() {
        paper.begin_table(end(kept, pen));
    }
    for (at, folder) in folders.iter().enumerate() {
        let left = folders.len() - at;
        while ready.len() < if left == 2 { 2 } else { 1 } {
            let next = &folders[at + ready.len()];
            ready.push_back(Row::new(next, owner(next), paper.names, pen));
        }
        let Some(row) = ready.pop_front() else {
            break;
        };
        kept = kept.max(row.kept);
        let next = ready.front();
        let after = match left {
            1 | 2 => {
                let kept = next.map_or(kept, |next| kept.max(next.kept));
                next.map_or(0.0, Row::height) + end(kept, pen)
            }
            _ => 0.0,
        };
        let needs = row.height() + after;
        if at == 0 {
            paper.begin_table(needs);
        } else if paper.y + needs > BOTTOM {
            paper.new_page();
        }
        paper.row(at + 1, folder, row);
        if left > 1 {
            paper.y -= 0.5;
            paper.bar(MARGIN, WIDTH, 0.5, false);
            paper.y += 0.5;
        }
    }
    totals(paper, run);
    notes(run, kept, above, pen.lacks_sign)
}

fn all_three<T>(at_source: Option<T>, found: Option<T>, missing: Option<T>) -> Option<[T; 3]> {
    Some([at_source?, found?, missing?])
}

fn totals(paper: &mut Paper, run: &RunResult) {
    paper.y += 1.0;
    paper.bar(MARGIN, WIDTH, 0.75, true);
    paper.y += 1.5;
    paper.put(MARGIN + paper.names[0], 100.0, "TOTAL");
    let live = all_three(
        run.total(|row| row.source_count),
        run.total(|row| row.dest_found),
        run.total(|row| row.dest_missing),
    );
    let counts = run.results.counts;
    let counts = [
        counts.migrated.into(),
        counts.skipped.into(),
        run.not_copied(),
    ];
    let live = live.ok_or((NO_TOTAL, false));
    paper.numbers(counts, live);
    paper.y += ROW + 2.0;
}

/// Only what this table needs. `kept`: of its names, `above`: of those above it.
fn notes(run: &RunResult, kept: Kept, above: Kept, lacks_sign: bool) -> Vec<String> {
    let mut notes = table_notes(run);
    if kept.max(above) != Kept::All {
        let row = if kept == Kept::All {
            ""
        } else {
            " under the same row number"
        };
        let front = if kept.max(above) == Kept::End {
            " Where … stands first, the first folder levels are left out."
        } else {
            ""
        };
        notes.push(format!(
            "A name with … is shortened. The CSV report has the whole name{row}.{front}"
        ));
    }
    if lacks_sign {
        notes.push(format!(
            "A box {BOX} stands for a sign that this report cannot print. The CSV report has it."
        ));
    }
    notes
}

fn help(paper: &mut Paper, run: &RunResult) {
    paper.together(|paper| {
        paper.heading("What the columns mean");
        for (name, text) in columns(&run.job) {
            paper.set(MARGIN, TERM, BODY, true, name.to_owned());
            paper.indented(TERM, &text);
        }
    });
    paper.together(|paper| {
        paper.heading("How to check these numbers yourself");
        for text in steps(&run.job) {
            paper.indented(if text == COMMAND { 12.0 } else { 0.0 }, text);
            paper.y += 3.0;
        }
    });
}

/// Nobody signs a sheet that does not say the result.
fn signature(paper: &mut Paper, run: &RunResult, verdict: &Verdict, untouched: Option<&str>) {
    paper.y += 12.0;
    paper.write(HEAD, true, &verdict.again());
    let bold = verdict.only_part.iter().chain(&verdict.keep);
    for text in bold.map(String::as_str).chain(untouched) {
        paper.write(HEAD, true, text);
    }
    if verdict.keep.is_some() && !verdict.look.is_empty() {
        paper.paragraph(&format!("{}.", verdict.count));
    }
    paper.y += SPACE;
    paper.paragraph(&signed(run, isolated));
    paper.y += 32.0 - SPACE;
    let width = (WIDTH - 60.0) / 4.0;
    let mut x = MARGIN;
    for text in ["Name", "Company or role", "Date of signature", "Signature"] {
        paper.bar(x, width, 0.75, true);
        paper.put(x, width, text);
        x += width + 20.0;
    }
    paper.y += BODY * LINE;
}

/// Each page says what it is, also when it is alone.
fn foot(paper: &mut Paper, run: &RunResult) {
    let job = &run.job;
    let end = job
        .finished_at
        .map_or_else(String::new, |at| format!(" · finished {}", moment(at)));
    let name = format!(
        "EMaigrator verification report · run {}{end} · Migration {}",
        job.run_no, job.id
    );
    let count = paper.pages.len();
    for (number, page) in (1..).zip(&mut paper.pages) {
        let mut put = |x, width, is_right, text| {
            page.push(Line {
                x,
                y: PAGE.1 - 24.0,
                width,
                size: BODY,
                is_right,
                is_bold: false,
                text,
            });
        };
        put(MARGIN, WIDTH - 100.0, false, name.clone());
        put(
            RIGHT - 100.0,
            100.0,
            true,
            format!("Page {number} of {count}"),
        );
    }
}

struct Face {
    shapes: harfrust::Font,
    draws: krilla::text::Font,
}

/// `None` when one of them cannot be read, which a test excludes.
static FACES: LazyLock<Option<Vec<Face>>> = LazyLock::new(|| {
    let faces = FONTS.iter().map(|(_, bytes)| {
        let bytes: &'static [u8] = bytes;
        Some(Face {
            shapes: harfrust::Font::new(bytes, 0)?,
            draws: krilla::text::Font::new(bytes.into(), 0)?,
        })
    });
    faces.collect()
});

/// Glyphs of one font, from left to right. Their widths are in font sizes.
struct Run {
    face: usize,
    glyphs: Vec<KrillaGlyph>,
}

fn width(runs: &[Run]) -> f32 {
    let glyphs = runs.iter().flat_map(|run| &run.glyphs);
    glyphs.map(|glyph| glyph.x_advance).sum()
}

struct Pen {
    faces: Vec<(ShaperFont<'static, 'static>, &'static Face)>,
    /// To make one takes longer than to use it.
    plans: HashMap<(usize, Direction, Option<Script>), ShapePlan>,
    buffer: Buffer,
    /// Some text had a sign that no font has.
    lacks_sign: bool,
    /// The glyph for such a sign, and its font.
    empty: Option<(usize, KrillaGlyph)>,
    /// How many letters were measured.
    #[cfg(test)]
    measured: usize,
}

impl Pen {
    fn new() -> Option<Self> {
        let faces = FACES.as_ref()?.iter();
        let mut pen = Self {
            faces: faces
                .map(|face| (ShaperFont::new(&face.shapes), face))
                .collect(),
            plans: HashMap::new(),
            buffer: Buffer::new(),
            lacks_sign: false,
            empty: None,
            #[cfg(test)]
            measured: 0,
        };
        let shown = pen.shape(BOX, false).pop()?;
        pen.empty = Some((shown.face, shown.glyphs.into_iter().next()?));
        Some(pen)
    }

    /// Whether the bold face has all signs of this text.
    fn is_in_bold(&mut self, text: &str) -> bool {
        let lacked = self.lacks_sign;
        let is_bold = self.shape(text, true).iter().all(|run| run.face == 0);
        self.lacks_sign = lacked;
        is_bold
    }

    /// The glyphs of a text without line breaks, in the order in which they are seen.
    fn shape(&mut self, text: &str, is_bold: bool) -> Vec<Run> {
        #[cfg(test)]
        {
            self.measured += text.chars().count();
        }
        let bidi = ParagraphBidiInfo::new(text, Some(Level::ltr()));
        let (levels, pieces) = bidi.visual_runs(0..text.len());
        let mut runs = Vec::new();
        for piece in pieces {
            let is_rtl = levels[piece.start].is_rtl();
            self.piece(text, piece, is_rtl, usize::from(!is_bold), &mut runs);
        }
        runs
    }

    /// One direction. What this font does not have goes to the next one.
    fn piece(
        &mut self,
        text: &str,
        piece: Range<usize>,
        is_rtl: bool,
        face: usize,
        runs: &mut Vec<Run>,
    ) {
        let (font, drawn) = &self.faces[face];
        self.buffer.reset();
        self.buffer.set_direction(if is_rtl {
            Direction::RightToLeft
        } else {
            Direction::LeftToRight
        });
        self.buffer
            .set_flags(BufferFlags::REMOVE_DEFAULT_IGNORABLES);
        self.buffer.push_str(&text[piece.clone()]);
        self.buffer.guess_segment_properties();
        let (direction, script) = (self.buffer.direction(), self.buffer.script());
        let plan = self.plans.entry((face, direction, script));
        let plan =
            plan.or_insert_with(|| ShapePlan::new(&drawn.shapes, direction, script, None, &[]));
        // Only a plan for another script or direction is an error.
        let options = ShapeOptions::new().plan(Some(plan));
        if harfrust::shape(font, &mut self.buffer, options).is_err() {
            tracing::error!("a text of a report cannot be drawn");
            return;
        }
        let infos = self.buffer.glyph_infos();
        let mut starts: Vec<_> = infos.iter().map(|info| info.cluster as usize).collect();
        starts.sort_unstable();
        starts.dedup();
        let units = drawn.draws.units_per_em();
        #[expect(clippy::cast_precision_loss, reason = "units of a font are small")]
        let part = |units_of_font: i32| units_of_font as f32 / units;
        let glyphs = infos.iter().zip(self.buffer.glyph_positions());
        let glyphs = glyphs.map(|(info, position)| {
            let next = starts.partition_point(|start| *start <= info.cluster as usize);
            let end = starts.get(next).map_or(piece.end, |end| piece.start + end);
            KrillaGlyph::new(
                GlyphId::new(info.glyph_id),
                part(position.x_advance),
                part(position.x_offset),
                part(position.y_offset),
                part(position.y_advance),
                piece.start + info.cluster as usize..end,
                None,
            )
        });
        let glyphs: Vec<_> = glyphs.collect();
        let is_last = face + 1 == self.faces.len();
        // The letters of a cluster stay in one font.
        let clusters = glyphs.chunk_by(|a, b| a.text_range == b.text_range);
        let clusters: Vec<_> = clusters
            .map(|glyphs| {
                let is_whole = glyphs.iter().all(|glyph| glyph.glyph_id != GlyphId::new(0));
                (glyphs, is_whole)
            })
            .collect();
        for part in clusters.chunk_by(|a, b| a.1 == b.1) {
            if part[0].1 {
                let glyphs = part.iter().flat_map(|(glyphs, _)| glyphs.iter().cloned());
                runs.push(Run {
                    face,
                    glyphs: glyphs.collect(),
                });
            } else if is_last {
                self.lacks_sign = true;
                let (face, empty) = self.empty.clone().unwrap_or((face, part[0].0[0].clone()));
                let boxes = part.iter().map(|(glyphs, _)| KrillaGlyph {
                    text_range: glyphs[0].text_range.clone(),
                    ..empty.clone()
                });
                runs.push(Run {
                    face,
                    glyphs: boxes.collect(),
                });
            } else {
                let ranges = part.iter().map(|(glyphs, _)| &glyphs[0].text_range);
                let start = ranges.clone().map(|range| range.start).min();
                let end = ranges.map(|range| range.end).max();
                let missing = start.unwrap_or(piece.start)..end.unwrap_or(piece.end);
                self.piece(text, missing, is_rtl, face + 1, runs);
            }
        }
    }

    /// The text as it is drawn, with its glyphs: cut with `…` when it is wider than `room` font sizes.
    fn fit(&mut self, text: &str, room: f32, is_bold: bool) -> (String, Vec<Run>) {
        let most = text.char_indices().nth(MOST_MEASURED);
        let start = most.map_or(text, |(end, _)| &text[..end]);
        let runs = self.shape(start, is_bold);
        if most.is_none() && width(&runs) <= room {
            return (text.to_owned(), runs);
        }
        let mut ends: Vec<_> = runs.iter().flat_map(|run| &run.glyphs).collect();
        ends.sort_by_key(|glyph| glyph.text_range.start);
        let mut left = room - 1.0;
        ends.retain(|glyph| {
            left -= glyph.x_advance;
            left >= 0.0
        });
        // The letters before the cut can take another form, so it is measured again.
        loop {
            let end = ends.pop().map_or(0, |glyph| glyph.text_range.end);
            let cut = format!("{}…", start[..end].trim_end());
            let runs = self.shape(&cut, is_bold);
            if end == 0 || width(&runs) <= room {
                return (cut, runs);
            }
        }
    }

    /// A folder in one or two lines. What has no room: first whole levels at the front, then the end of the last one.
    /// The first line ends after a level or a word when that gives room for all, else inside a word.
    fn cell(&mut self, path: &FolderPath, room: f32) -> (Vec<String>, Kept) {
        let names: Vec<_> = path.segments().iter().map(|name| clean(name)).collect();
        let last = names.len().saturating_sub(1);
        let kept = |from| match from {
            0 if names.iter().all(|name| name.chars().count() <= MOST_READ) => Kept::All,
            0 => Kept::Start,
            _ => Kept::End,
        };
        // Only as many levels as two lines could hold are measured, whatever the number of the others is.
        let (mut first, mut letters, mut used) = (last, 0, 0.0);
        for (from, name) in names.iter().enumerate().rev() {
            letters += name.chars().count();
            used += width(&self.shape(&joined(std::slice::from_ref(name)), false));
            if from < last {
                used += LEAST_BETWEEN;
                if letters > MOST_MEASURED || used > 2.0 * room {
                    break;
                }
            }
            first = from;
        }
        for from in first..names.len() {
            let rest = &names[from..];
            let front = if from > 0 { FRONT } else { "" };
            let whole = front.to_owned() + &joined(rest);
            if self.is_within(&whole, room) {
                return (vec![whole], kept(from));
            }
            // A break inside a word is better than a level that goes: two folders can differ in that level alone.
            for in_words in [false, true] {
                let Some((first, second)) = self.halves(front, rest, room, in_words) else {
                    continue;
                };
                if self.is_within(&second, room) {
                    return (vec![first, second], kept(from));
                }
                if from == last && in_words {
                    let cut = self.fit(&second, room, false).0;
                    return (vec![first, cut], kept(from).max(Kept::Start));
                }
            }
            if from == last {
                let cut = self.fit(&whole, room, false).0;
                return (vec![cut], kept(from).max(Kept::Start));
            }
        }
        (vec![], Kept::All)
    }

    fn is_within(&mut self, text: &str, room: f32) -> bool {
        width(&self.shape(text, false)) <= room
    }

    /// The first line takes as much as it has room for, and ends after a level, after a word or, with `in_words`, after
    /// a letter. Each half of a name is a piece of its own, so that its direction stays.
    fn halves(
        &mut self,
        front: &str,
        names: &[String],
        room: f32,
        in_words: bool,
    ) -> Option<(String, String)> {
        let mut ends = Vec::new();
        for (at, name) in names.iter().enumerate() {
            let mut before = ' ';
            for (end, letter) in name.char_indices() {
                if end > 0 && (before == ' ' || in_words && !is_mark(letter)) {
                    ends.push((at, end));
                }
                before = letter;
            }
            if at + 1 < names.len() {
                ends.push((at + 1, 0));
            }
        }
        let first = |&(at, end): &(usize, usize)| {
            let mut kept = names[..at].to_vec();
            if end == 0 {
                return format!("{front}{} ›", joined(&kept));
            }
            kept.push(names[at][..end].to_owned());
            front.to_owned() + &joined(&kept)
        };
        let count = ends.partition_point(|end| self.is_within(&first(end), room));
        let end = ends.get(count.checked_sub(1)?)?;
        let mut rest = names[end.0..].to_vec();
        rest[0].drain(..end.1);
        Some((first(end), joined(&rest)))
    }

    fn draw(&mut self, line: &Line, surface: &mut Surface<'_>) -> Result<(), PdfError> {
        if line.text.is_empty() {
            let bar = Rect::from_xywh(line.x, line.y, line.width, line.size);
            let mut path = PathBuilder::new();
            path.push_rect(bar.ok_or(PdfError::Size)?);
            surface.set_fill(Some(Fill {
                paint: luma::Color::new(if line.is_bold { 0 } else { 170 }).into(),
                ..Fill::default()
            }));
            surface.draw_path(&path.finish().ok_or(PdfError::Size)?);
            surface.set_fill(None);
            return Ok(());
        }
        let (text, runs) = self.fit(&line.text, line.width / line.size, line.is_bold);
        let mut x = line.x;
        if line.is_right {
            x += line.width - width(&runs) * line.size;
        }
        for run in runs {
            let font = self.faces[run.face].1.draws.clone();
            let start = Point::from_xy(x, line.y);
            surface.draw_glyphs(start, &run.glyphs, font, &text, line.size, false);
            x += width(std::slice::from_ref(&run)) * line.size;
        }
        Ok(())
    }
}

/// `way`: what people call the source and the destination. A large job takes some time and memory: not on a thread that
/// answers requests.
pub(crate) fn verification_pdf(run: &RunResult, way: [&str; 2]) -> Result<Vec<u8>, PdfError> {
    let mut pen = Pen::new().ok_or(PdfError::Font)?;
    let mut document = Document::new();
    let title = "EMaigrator verification report".to_owned();
    document.set_metadata(Metadata::new().title(title).language("en".to_owned()));
    for lines in layout(run, way, &mut pen) {
        let size = PageSettings::from_wh(PAGE.0, PAGE.1).ok_or(PdfError::Size)?;
        let mut page = document.start_page_with(size);
        let mut surface = page.surface();
        for line in &lines {
            pen.draw(line, &mut surface)?;
        }
    }
    let file = document.finish();
    file.map_err(|error| PdfError::Write(error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use emaigrator_core::{ErrorCode, JobStatus, MailboxStatus};
    use time::macros::datetime;

    use super::{
        super::sample::{WAY, folder as row, mailbox, partial, path, refused, run},
        *,
    };

    const NAMES: [&str; 11] = [
        "Entwürfe",
        "Входящие",
        "Εισερχόμενα",
        "受信トレイ",
        "收件箱",
        "받은편지함",
        "البريد الوارد",
        "דואר נכנס",
        "इनबॉक्स",
        "กล่องจดหมาย",
        "Tiếng Việt",
    ];

    fn pages(run: &RunResult) -> Vec<Vec<Line>> {
        layout(run, WAY, &mut Pen::new().unwrap())
    }

    fn plain(text: &str) -> String {
        text.replace([ISOLATE, END_ISOLATE], "")
    }

    fn texts(page: &[Line]) -> Vec<String> {
        let lines = page.iter().filter(|line| !line.text.is_empty());
        lines.map(|line| plain(&line.text)).collect()
    }

    /// The whole report. A paragraph is in one piece, whatever its lines are.
    fn all(run: &RunResult) -> String {
        pages(run).iter().flat_map(|page| texts(page)).collect()
    }

    /// The texts in the line of the first text that is `name`, each with the edge that it stands at.
    fn line_of(page: &[Line], name: &str) -> Vec<(f32, String)> {
        let y = page.iter().find(|line| line.text == name).unwrap().y;
        let line = page
            .iter()
            .filter(|line| (line.y - y).abs() < 0.1 && !line.text.is_empty());
        let line = line.map(|line| {
            let edge = if line.is_right { line.width } else { 0.0 };
            ((line.x + edge).round(), plain(&line.text))
        });
        line.collect()
    }

    /// The pieces of a text as they are seen from left to right.
    fn seen(text: &str) -> Vec<String> {
        let runs = Pen::new().unwrap().shape(text, false);
        let piece = |run: &Run| {
            let ranges = || run.glyphs.iter().map(|glyph| glyph.text_range.clone());
            let start = ranges().map(|range| range.start).min().unwrap();
            let end = ranges().map(|range| range.end).max().unwrap();
            plain(&text[start..end])
        };
        runs.iter().map(piece).collect()
    }

    /// Everything is on the paper, in its column, and beside its neighbours.
    fn check_places(run: &RunResult) -> usize {
        let mut pen = Pen::new().unwrap();
        let pages = layout(run, WAY, &mut pen);
        for page in &pages {
            let lines: Vec<_> = page.iter().filter(|line| !line.text.is_empty()).collect();
            for line in &lines {
                assert!(line.x >= MARGIN && line.x + line.width <= RIGHT + 0.1);
                assert!(line.y > MARGIN && line.y <= PAGE.1 - 24.0, "{}", line.text);
                let is_foot = line.y > PAGE.1 - 24.1;
                assert!(is_foot || line.y <= BOTTOM, "{}", line.text);
                // The layout has cut everything already, so that it can say so.
                let (drawn, runs) = pen.fit(&line.text, line.width / line.size, line.is_bold);
                assert_eq!(drawn, line.text);
                assert!(width(&runs) * line.size <= line.width, "{}", line.text);
            }
            for (at, a) in lines.iter().enumerate() {
                for b in &lines[at + 1..] {
                    let is_beside = a.x + a.width <= b.x + 0.01 || b.x + b.width <= a.x + 0.01;
                    let is_below = (a.y - b.y).abs() >= a.size.min(b.size);
                    assert!(is_beside || is_below, "{} over {}", a.text, b.text);
                }
            }
        }
        pages.len()
    }

    #[test]
    fn the_fonts_are_the_ones_that_are_named() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/fonts");
        let sums = fs::read_to_string(format!("{folder}/SHA256SUMS")).unwrap();
        let embedded = FONTS.map(|(name, bytes)| {
            let sum = <sha2::Sha256 as sha2::Digest>::digest(bytes);
            let sum = sum
                .iter()
                .fold(String::new(), |hex, byte| format!("{hex}{byte:02x}"));
            format!("{sum}  {name}")
        });
        assert_eq!(sums.lines().collect::<Vec<_>>(), embedded);
        let licences = fs::read_to_string(format!("{folder}/LICENCES.md")).unwrap();
        assert!(FONTS.iter().all(|(name, _)| licences.contains(name)));
    }

    #[test]
    fn f2_names_in_eleven_scripts_are_drawn() {
        let mut pen = Pen::new().unwrap();
        let ids = |runs: &[Run]| -> Vec<u32> {
            let glyphs = runs.iter().flat_map(|run| &run.glyphs);
            glyphs.map(|glyph| glyph.glyph_id.to_u32()).collect()
        };
        for name in NAMES {
            let glyphs = ids(&pen.shape(&isolated(name), false));
            assert!(!glyphs.is_empty() && !glyphs.contains(&0), "{name}");
        }
        // No font has the first one. It is an empty box.
        for name in ["📁", "\u{7}", "\u{202E}", "a\u{0}b"] {
            assert!(!pen.shape(&isolated(name), false).is_empty(), "{name:?}");
        }
        let mut pen = Pen::new().unwrap();
        pen.shape("Inbox 受信", false);
        assert!(!pen.lacks_sign);
        let folder_sign = pen.shape("📁", false);
        assert!(pen.lacks_sign);
        // The same box as in the line that explains it.
        let shown = pen.shape(BOX, false);
        assert!(!ids(&shown).contains(&0));
        assert_eq!(ids(&folder_sign), ids(&shown));
        assert_eq!(folder_sign[0].face, shown[0].face);

        let arabic = "البريد الوارد";
        let whole = folder(&path(&format!("Inbox/{arabic}/2025")));
        // The space of the Arabic name is in the first font, and what is read first stands at the right.
        let joined = seen(&whole).join("");
        assert_eq!(joined, "Inbox › الوارد البريد › 2025");
        // Two names that are read from the right stay in the order of the path.
        let hebrew = folder(&path("אב/גד"));
        assert_eq!(seen(&hebrew).join(""), "אב › גד");
        // A digit at the end of a name does not go to its other side for what follows.
        assert_eq!(seen(&folder(&path("אב/2"))).join(""), "אב › 2");

        // Nothing in a name turns the text around.
        for turns in [
            '\u{202E}', '\u{2067}', '\u{200F}', '\u{61C}', '\u{2029}', '\u{85}',
        ] {
            assert_eq!(
                isolated(&format!("a{turns}b")),
                isolated("a b"),
                "{turns:?}"
            );
        }
        let grown = format!("e{}x", "\u{301}".repeat(50));
        assert_eq!(isolated(&grown), isolated("e\u{301}\u{301}\u{301}x"));
        for name in NAMES {
            assert!(isolated(name).contains(name), "{name}");
        }
    }

    #[test]
    fn a_long_name_is_cut_in_its_column() {
        let mut pen = Pen::new().unwrap();
        for name in NAMES.map(|name| name.repeat(9)) {
            let name = isolated(&name);
            let (cut, runs) = pen.fit(&name, 15.0, false);
            assert!(cut.ends_with('…') && name.starts_with(cut.trim_end_matches('…')));
            let used = width(&runs);
            assert!(used <= 15.0 && used > 12.0, "{cut}: {used}");
            let kept = pen.fit(&name, 200.0, false).0;
            assert_eq!(kept, name);
        }
        // It is read from the right, so its end stands at the left.
        let (cut, _) = pen.fit(&isolated(&"אבגד ".repeat(9)), 15.0, false);
        assert!(seen(&cut)[0].starts_with('…'), "{:?}", seen(&cut));
        // A text without any width.
        let nothing = "\u{200B}".repeat(100_000);
        assert_eq!(pen.fit(&nothing, 15.0, false).0.chars().last(), Some('…'));
        assert_eq!(pen.fit("W", 0.5, false).0, "…");
        // Nobody waits for the end of a very long name.
        let long = isolated(&"x".repeat(1000));
        assert!(long.chars().count() < 160 && plain(&long).ends_with('…'));
    }

    #[test]
    fn a_line_of_a_paragraph_is_never_wider_than_the_page() {
        let mut pen = Pen::new().unwrap();
        for letter in ' '..='~' {
            for (is_bold, most) in [(false, 1.0), (true, BOLDER)] {
                let real = width(&pen.shape(&letter.to_string(), is_bold));
                assert!(real <= widest(letter) * most, "{letter}: {real}");
            }
        }
        let text = format!("{} {} end", "word ".repeat(30), "W".repeat(30));
        let lines = wrap(&text, 20.0);
        assert_eq!(lines.concat(), text);
        for line in &lines {
            assert!(width(&pen.shape(line.trim_end(), false)) <= 20.0, "{line}");
        }
        assert_eq!(wrap("a b", 20.0), ["a b"]);
    }

    /// The answer first, then what to do, why, and what it is about.
    #[test]
    fn f2_the_first_page_gives_the_answer_first() {
        let mut job = partial();
        job.records_go_at = Some(datetime!(2027-03-27 05:06 UTC));
        let first = [
            "EMaigrator verification report",
            "Mail migration from IMAP to Microsoft 365",
            "Mailbox: a@example.com, the same address at the source (the old mailbox) and the destination (the new mailbox).",
            "Not complete: 3 messages could not be copied.",
            "Keep the old mailbox for now.",
            "The results page in the program names the next step. After the next run, make a new report.",
            "The failed messages are in row 1. The message log in the program lists them until the next run, at most until \
             27 March 2027.",
            "Checked on 27 December 2026 at 05:05 UTC. Mail that reached the old mailbox later is not in this result.",
            "What this migration covers",
            "Dates: all",
            "Folders left out: none",
            "Mail only. Contacts, calendars and mail rules are not part of it.",
            "Status in the program: Needs your attention. Run: 1 of this migration (Copy).",
            "Started: 27 December 2026 at 04:53 UTC. Finished: 27 December 2026 at 05:06 UTC.",
            "What the migration did",
        ];
        let shown = all(&job);
        assert!(shown.starts_with(&first.concat()), "{shown}");
        let mut rest = shown.as_str();
        for text in [
            "2,195",
            "2,192",
            "3,201",
            "3,198",
            "Failed messages are not counted under Missing at destination.",
            "What the columns mean",
            "Copied",
            "messages that this run copied to the destination.",
            "Already there",
            "Failed",
            "In source",
            "the messages in the source folder when it was checked.",
            "Found at destination",
            "Missing at destination",
            "How to check these numbers yourself",
            "1. Old mailbox:",
            "2. New mailbox:",
            "sign in with Connect-ExchangeOnline and run this command",
            "Get-EXOMailboxFolderStatistics -Identity <address> | Format-Table FolderPath,ItemsInFolder",
            "Result: not complete. 3 messages could not be copied.",
            "Keep the old mailbox for now.",
            "I have read this report on the mailbox a@example.com and its result.",
            "Name",
            "Company or role",
            "Date of signature",
            "Signature",
        ] {
            let at = rest.find(text).unwrap_or_else(|| panic!("{text}: {rest}"));
            rest = &rest[at + text.len()..];
        }
        for text in [
            "not checked",
            "no total",
            "still counted",
            "shortened",
            "□",
            "need a look",
        ] {
            assert!(!shown.contains(text), "{text}");
        }
    }

    /// Also with a folder that nobody could read.
    #[test]
    fn f2_the_table_begins_on_the_first_page() {
        let mut job = partial();
        job.records_go_at = Some(datetime!(2027-03-27 05:06 UTC));
        job.results.matched = None;
        job.results.folders.push(refused("Shared/Team"));
        job.results.folders.push(row("Sent", [0; 3], None));
        job.job.since = Some(datetime!(2020-01-01 00:00 UTC));
        job.job.exclude = vec![path("Junk"), path("Projects/Old")];
        let page = pages(&job).remove(0);
        let shown = texts(&page);
        for (at, text) in [
            (
                3,
                "Not complete: 1 folder could not be read at the source and 3 messages could not be copied.",
            ),
            (4, "Shared › Team (row 3)"),
            (5, "Keep the old mailbox for now."),
        ] {
            assert_eq!(shown[at], text);
        }
        job.results
            .folders
            .extend((1..=5).map(|n| refused(&format!("R{n}"))));
        let more = texts(&pages(&job)[0]);
        assert_eq!(more[6..8], ["R2 (row 6)", "and 3 more"]);
        for text in ["Row", "1", "2", "3", "4"] {
            assert!(shown.iter().any(|shown| shown == text), "{text}");
        }
        assert!(!shown.iter().any(|text| text == "3,201"));
        let covered = "Folders left out: Junk; Projects › Old (each with all subfolders)";
        assert!(shown.iter().any(|text| text == covered), "{shown:?}");
        let part = "This migration covers only this part of the mail. Check the rest yourself before you delete the old mailbox.";
        assert!(shown.concat().contains(part), "{shown:?}");
        // What stands in place of numbers begins under the first of them.
        for text in [
            "could not be read",
            "not checked",
            "no total: not all compared",
        ] {
            let found: Vec<_> = page.iter().filter(|line| line.text == text).collect();
            assert_eq!(found.len(), 1, "{text}");
            assert!((found[0].x - number_at(3) - GAP).abs() < 0.1 && !found[0].is_right);
            assert_eq!(found[0].is_bold, text != "no total: not all compared");
        }
    }

    #[test]
    #[expect(
        clippy::float_cmp,
        reason = "the sizes are constants that nobody computes"
    )]
    fn the_result_is_the_largest_text_in_a_black_frame() {
        for job in [partial(), many_mailboxes(), crowded()] {
            let pages = pages(&job);
            let page = &pages[0];
            let sized = |size: f32| {
                let lines = page
                    .iter()
                    .filter(move |line| !line.text.is_empty() && line.size == size);
                lines.collect::<Vec<_>>()
            };
            let result = sized(RESULT);
            assert!(!result.is_empty() && result.iter().all(|line| line.is_bold));
            let keep = page
                .iter()
                .find(|line| line.text.starts_with("Keep the old"))
                .unwrap();
            assert!(keep.is_bold && keep.size == HEAD);
            assert_eq!(page[0].text, "EMaigrator verification report");
            assert!(page[0].size == HEAD && !page[0].is_bold);
            // Upper, lower, left and right edge.
            let edges = page.iter().filter(|line| {
                line.text.is_empty() && line.is_bold && (line.size == 1.0 || line.width == 1.0)
            });
            let edges: Vec<_> = edges.collect();
            assert_eq!(edges.len(), 4);
            let (top, bottom) = (edges[0].y, edges[1].y);
            for line in [result[0], keep] {
                assert!(line.y - line.size > top && line.y < bottom, "{}", line.text);
                assert!(line.x > MARGIN && line.x + line.width < RIGHT);
            }
            let covers = page
                .iter()
                .find(|line| line.text == "What this migration covers");
            assert!(covers.is_none_or(|line| line.y - line.size > bottom));
            for page in &pages {
                for line in page.iter().filter(|line| !line.text.is_empty()) {
                    let is_number =
                        line.is_right && line.text.starts_with(|sign: char| sign.is_ascii_digit());
                    assert!(
                        [RESULT, HEAD, BODY].contains(&line.size) || is_number,
                        "{}",
                        line.text
                    );
                }
            }
        }
    }

    /// Each number stands under its head, in the row of its folder.
    #[test]
    fn every_number_stands_under_its_head() {
        let mut one = row("A", [11, 22, 33], Some([44, 55, 66]));
        one.dest = path("B");
        let mut two = row("C", [101, 102, 0], Some([104, 105, 0]));
        two.dest = path("D");
        two.mailbox = uuid::Uuid::from_u128(2);
        let mut job = run(JobStatus::Partial, Some(false), vec![one, two]);
        job.mailboxes = vec![
            mailbox(1, "a@old.com", "a@new.com"),
            mailbox(2, "b@old.com", "b@old.com"),
        ];
        let page = pages(&job).remove(0);
        let read = |name: &str| {
            line_of(&page, name)
                .into_iter()
                .unzip::<_, _, Vec<_>, Vec<_>>()
        };
        let groups = ["What the migration did", "What the check found"];
        assert_eq!(read(groups[0]).1, groups);
        let begins = [number_at(0), number_at(3)].map(|x| (x + GAP).round());
        assert_eq!(read(groups[0]).0, begins);
        let (heads, names) = read("Row");
        let mut lower = vec!["Row", "Mailbox", "Folder", "Destination folder"];
        lower.extend([
            "Copied",
            "there",
            "Failed",
            "In source",
            "destination",
            "destination",
        ]);
        assert_eq!(names, lower);
        assert_eq!(read("Already").1, ["Already", "Found at", "Missing at"]);
        let below = heads[4..].to_vec();
        let (edges, first) = read("1");
        assert_eq!(
            first,
            [
                "1",
                "a@old.com",
                "A",
                "B",
                "11",
                "22",
                "33",
                "44",
                "55",
                "66"
            ]
        );
        assert_eq!(edges[..4], heads[..4]);
        assert_eq!(edges[4..], below);
        let (edges, second) = read("2");
        assert_eq!(
            second,
            [
                "2",
                "b@old.com",
                "C",
                "D",
                "101",
                "102",
                "0",
                "104",
                "105",
                "0"
            ]
        );
        assert_eq!(edges[4..], below);
        let (edges, totals) = read("TOTAL");
        assert_eq!(totals, ["TOTAL", "112", "124", "33", "148", "160", "66"]);
        assert_eq!(edges[1..], below);
        let shown = texts(&page);
        let to = shown.iter().filter(|text| text.starts_with("to "));
        assert_eq!(to.collect::<Vec<_>>(), ["to a@new.com"]);
        let bold = page.iter().filter(|line| line.is_bold && line.is_right);
        let bold: Vec<_> = bold.map(|line| line.text.as_str()).collect();
        assert_eq!(bold, ["33", "66", "33", "66"]);
        let note = "The 66 messages that were missing at the destination are still counted under Copied or Already there.";
        assert!(shown.iter().any(|text| text == note), "{shown:?}");

        // The address stands above, so the folders get its room.
        let page = pages(&partial()).remove(0);
        let (heads, names) = line_of(&page, "Row")
            .into_iter()
            .unzip::<_, _, Vec<_>, Vec<_>>();
        assert_eq!(names[..3], ["Row", "Folder", "Destination folder"]);
        assert!(heads[2] - heads[1] > 170.0);
        assert_eq!(line_of(&page, "1")[1].1, "Inbox");
        // The number of the last folder of the largest job.
        let mut pen = Pen::new().unwrap();
        assert_eq!(
            pen.fit("999999", (ROW_NUMBER - 2.0 * GAP) / BODY, false).0,
            "999999"
        );
    }

    #[test]
    fn mail_new_16_the_notes_stand_below_the_table() {
        let whole = row("Inbox", [7, 0, 0], Some([7, 7, 0]));
        let mut job = run(JobStatus::Completed, Some(true), vec![whole]);
        let without = all(&job);
        job.results.notes = vec![(ErrorCode::new("gmail:date-from-header"), 2)];
        let with = all(&job);
        let note = "Copied, with a change, 2 messages: This mail has arrived, but Gmail may show another date for it than the old mailbox.";
        assert!(
            with.contains(note) && !without.contains("with a change"),
            "{with}"
        );
        let answer = "Every message that this migration covers is at the destination.";
        assert!(with.contains(answer) && with.contains("Status in the program: Complete."));
        check_places(&job);
    }

    /// Their copies are not lost, so they are in no number of the failed ones. The row names them itself.
    #[test]
    fn messages_to_compare_stand_apart_from_the_failed_ones() {
        let mut inbox = row("Inbox", [7, 0, 3], Some([10, 7, 0]));
        inbox.to_compare = 2;
        let whole = row("Sent", [1, 0, 0], Some([1, 1, 0]));
        let mut job = run(JobStatus::Partial, Some(false), vec![inbox, whole]);
        let numbers = |page: &[Line], name: &str| {
            let line = line_of(page, name).into_iter().map(|(_, text)| text);
            let mut line: Vec<_> = line.collect();
            line.split_off(line.len() - 6)
        };
        let page = pages(&job).remove(0);
        assert_eq!(numbers(&page, "1"), ["7", "0", "1", "10", "7", "0"]);
        assert_eq!(numbers(&page, "TOTAL"), ["8", "0", "1", "11", "8", "0"]);
        // Below the name of the folder, and above the next row.
        let at = |text: &str| page.iter().find(|line| plain(&line.text) == text).unwrap();
        let (name, count) = (at("Inbox"), at("2 to compare"));
        assert!(((count.x - name.x).abs() < 0.1) && count.y > name.y && count.y < at("Sent").y);
        assert_eq!(
            texts(&page)
                .iter()
                .filter(|text| text.ends_with(" to compare"))
                .count(),
            1
        );
        // Also when both names need two lines, and there is a column for the mailbox.
        let long = path(&["a rather long name of a folder"; 4].join("/"));
        for folder in &mut job.results.folders {
            (folder.source, folder.dest) = (long.clone(), long.clone());
            folder.counts.failed = i32::MAX;
            folder.to_compare = i32::MAX;
        }
        check_places(&job);
        job.mailboxes.push(mailbox(2, "b@old.com", "b@new.com"));
        check_places(&job);
    }

    #[test]
    fn the_file_has_its_size_title_and_language() {
        let file = verification_pdf(&partial(), WAY).unwrap();
        let file = String::from_utf8_lossy(&file);
        for text in [
            "/BaseFont/",
            "/MediaBox[0 0 841.89 595.28]",
            "/Lang(en)",
            "/Title(EMaigrator verification report)",
        ] {
            assert!(file.contains(text), "{text}");
        }
    }

    #[test]
    fn a_folder_keeps_its_last_levels() {
        let short = |text: &str| plain(&short_folder(&path(text)));
        assert_eq!(short("Projects/2026"), "Projects › 2026");
        let deep =
            "Projects/Customers/Germany/Berlin/Year 2024/Quarter 3/Invoices and other papers";
        let end =
            "Customers › Germany › Berlin › Year 2024 › Quarter 3 › Invoices and other papers";
        assert_eq!(short(&deep["Projects/".len()..]), end);
        assert_eq!(short(deep), format!("… › {end}"));
        let long = format!("A/{}", "b".repeat(MOST_LETTERS + 1));
        let cut = format!("{}…", "b".repeat(MOST_LETTERS));
        assert_eq!(short(&long), format!("… › {cut}"));
        assert_eq!(short(&long[2..]), cut);
        let whole = "b".repeat(MOST_LETTERS);
        assert_eq!(short(&format!("A/{whole}")), format!("… › {whole}"));

        // In the table: two lines first, then whole levels at the front go.
        let mut pen = Pen::new().unwrap();
        assert!(width(&pen.shape(BETWEEN, false)) > LEAST_BETWEEN);
        let mut cell = |text: &str, room: f32| {
            let (lines, kept) = pen.cell(&path(text), room);
            for line in &lines {
                assert!(pen.is_within(line, room), "{line}");
            }
            (
                lines.iter().map(|line| plain(line)).collect::<Vec<_>>(),
                kept,
            )
        };
        let lines = |lines: &[&str]| {
            lines
                .iter()
                .map(|&line| line.to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            cell("Projects/2026", 20.0),
            (lines(&["Projects › 2026"]), Kept::All)
        );
        let two = lines(&["Customers › Germany ›", "Invoices"]);
        assert_eq!(cell("Customers/Germany/Invoices", 13.0), (two, Kept::All));
        let (shown, kept) = cell("Projects/Customers/Germany/Berlin/Quarter 3/Invoices", 13.0);
        assert!(
            shown[0].starts_with("… › ") && shown[1].ends_with("Invoices"),
            "{shown:?}"
        );
        assert_eq!((shown.len(), kept), (2, Kept::End));
        // Only the first line tells these two apart, so a word is broken before a level goes.
        for customer in ["Customer_A", "Customer_B"] {
            let name = format!("Projects/{customer}/Correspondence-and-Invoices-2024-Q3-final");
            let (shown, kept) = cell(&name, 18.0);
            assert_eq!(kept, Kept::All);
            assert!(shown[0].contains(customer), "{shown:?}");
            assert_eq!(shown.concat(), name.replace('/', BETWEEN), "{shown:?}");
        }
        // A last level without room for itself loses its end.
        let (shown, kept) = cell(&format!("A/{}", "word ".repeat(30).trim_end()), 13.0);
        assert!(
            shown[0].starts_with("… › word") && shown[1].ends_with('…'),
            "{shown:?}"
        );
        assert_eq!((shown.len(), kept), (2, Kept::End));
        let (shown, kept) = cell(&"x".repeat(200), 13.0);
        assert!(shown[1].ends_with('…'));
        assert_eq!((shown.len(), kept), (2, Kept::Start));
        // Whatever it is, no half of it turns the other one around.
        for name in NAMES.map(|name| name.repeat(4)) {
            let (shown, _) = cell(&format!("{name}/{name}/2025"), 13.0);
            assert!(!shown.is_empty() && shown.len() <= 2);
        }
    }

    /// A line below the table for each thing that needs one, and none without a reason.
    #[test]
    fn what_a_name_lost_is_said_below_the_table() {
        let live = Some([1, 1, 0]);
        let short = "A name with … is shortened. The CSV report has the whole name";
        let cut = format!("{short} under the same row number.");
        let front = format!("{cut} Where … stands first, the first folder levels are left out.");
        let above = format!("{short}.");
        let sign =
            "A box □ stands for a sign that this report cannot print. The CSV report has it."
                .to_owned();
        let deep = ["Projects of the customers", "Year 2024"]
            .join("/")
            .repeat(4);
        let many = NAMES.map(|name| name.repeat(2)).join(" ");
        for (name, needs) in [
            ("Inbox", vec![]),
            // It is part of the name.
            ("Wait…", vec![]),
            ("📁 Projects", vec![&sign]),
            (many.as_str(), vec![&cut]),
            (deep.as_str(), vec![&front]),
        ] {
            let shown = all(&run(
                JobStatus::Completed,
                Some(true),
                vec![row(name, [1, 0, 0], live)],
            ));
            for text in [&cut, &front, &above, &sign] {
                // Each of the first three begins like the others.
                let is_said = shown.contains(&format!("{text}What the columns mean"));
                assert_eq!(is_said, needs.contains(&text), "{name}: {text}");
            }
            assert_eq!(
                shown.contains(short),
                needs.iter().any(|text| text.starts_with(short)),
                "{name}"
            );
        }
        let mut job = run(
            JobStatus::Completed,
            Some(true),
            vec![row("Inbox", [1, 0, 0], live)],
        );
        job.job.exclude = vec![path(&"x".repeat(100))];
        assert!(all(&job).contains(&format!("{above}What the columns mean")));
        let lost = format!("{above} Where … stands first, the first folder levels are left out.");
        job.job.exclude = vec![path(&"Level/".repeat(30))];
        assert!(all(&job).contains(&format!("{lost}What the columns mean")));
        // Two of them can differ in the levels that are left out.
        job.job.exclude = vec![path(&format!("Customers/{}", "x".repeat(100)))];
        let shown = all(&job);
        assert!(shown.contains("Folders left out: … › xxx"), "{shown}");
        assert!(shown.contains(&format!("{lost}What the columns mean")));
        job.job.exclude = vec![path("Wait…")];
        assert!(!all(&job).contains(short));
        // A sign above the table, and one in the names below it.
        job.job.exclude = vec![path("📁")];
        assert!(all(&job).contains(&sign));
        job.job.exclude.clear();
        assert!(!all(&job).contains(&sign));
        let mut batch = many_mailboxes();
        batch.job.exclude.clear();
        assert!(!all(&batch).contains(&sign));
        batch.mailboxes[12] = Mailbox {
            started_at: None,
            status: MailboxStatus::Failed,
            ..mailbox(13, "📁@old.com", "b@new.com")
        };
        assert!(all(&batch).contains(&sign));
        // The level with the sign has no room, so no box is printed.
        let gone = "📁 Old/Customers/Germany/Berlin/Year 2024/Quarter 3/Invoices and other papers/of the customers";
        let gone = all(&run(
            JobStatus::Completed,
            Some(true),
            vec![row(gone, [1, 0, 0], live)],
        ));
        assert!(gone.contains(&front) && !gone.contains(&sign), "{gone}");

        // Each name of the table counts: the destination folder, and both addresses.
        let long = "x".repeat(140);
        let mut moved = run(
            JobStatus::Completed,
            Some(true),
            vec![row("Inbox", [1, 0, 0], live)],
        );
        moved.results.folders[0].dest = path(&long);
        assert!(all(&moved).contains(&cut));
        for (source, dest) in [(long.as_str(), "b"), ("b", long.as_str())] {
            let mut batch = good_batch(&["c@old.com"]);
            let [source, dest] = [source, dest].map(|name| format!("{name}@old.com"));
            batch.mailboxes[0] = mailbox(1, &source, &dest);
            assert!(all(&batch).contains(&cut), "{source}");
        }
        // Above the table no row has a number.
        let mut one = run(
            JobStatus::Completed,
            Some(true),
            vec![row("Inbox", [1, 0, 0], live)],
        );
        let address = format!("{}@old.com", "x".repeat(MOST_READ));
        one.mailboxes = vec![mailbox(1, &address, &address)];
        assert!(all(&one).contains(&format!("{above}What the columns mean")));
    }

    #[test]
    fn a_number_is_never_cut() {
        let mut pen = Pen::new().unwrap();
        for number in [0, 9_999_999, i64::from(i32::MAX), i64::MAX] {
            let mut paper = Paper::new(false);
            paper.numbers([number; 3], Ok([number; 3]));
            for line in &paper.pages[0] {
                let (text, _) = pen.fit(&line.text, line.width / line.size, line.is_bold);
                assert_eq!(text.replace(',', ""), number.to_string());
                assert!(line.size == BODY || number > 999_999, "{text}");
            }
        }
    }

    /// What holds on each page, wherever the pages end.
    fn check_pages(job: &RunResult) {
        let pages = pages(job);
        let count = job.results.folders.len();
        let mut rows = 0;
        for (number, page) in (1..).zip(&pages) {
            let shown = texts(page);
            let has = |text: &str| shown.iter().filter(|shown| *shown == text).count();
            assert_eq!(has(&format!("Page {number} of {}", pages.len())), 1);
            let foot = "EMaigrator verification report · run 1 · finished 27 December 2026 at 05:06 UTC · Migration \
                        0193e7a0-0000-7000-8000-000000000001";
            assert_eq!(has(foot), 1);
            let here = shown
                .iter()
                .filter(|text| text.starts_with("Folder no"))
                .count()
                / 2;
            rows += here;
            let has_total = has("TOTAL") == 1;
            assert_eq!(
                has("Row") == 1,
                here > 0 || count == 0 && has_total,
                "{count}: page {number}"
            );
            assert_eq!(
                has("Copied") >= 1,
                has("Row") == 1 || has("What the columns mean") == 1
            );
            assert!(
                !has_total || here >= count.min(2),
                "{count}: the totals stand alone"
            );
            for note in [
                "Failed messages are not",
                "Mail that arrived after",
                "A name with …",
                "A box □",
            ] {
                let is_here = shown.iter().any(|text| text.starts_with(note));
                assert!(!is_here || has_total, "{count}: {note}");
            }
            // The sheet that somebody signs says what is signed.
            let is_last = number == pages.len();
            let signs = ["Name", "Company or role", "Date of signature", "Signature"];
            let read = shown
                .iter()
                .filter(|text| text.starts_with("I have read this report on "));
            assert_eq!(read.count(), usize::from(is_last), "{count}");
            assert!(
                signs.iter().all(|text| has(text) == usize::from(is_last)),
                "{count}"
            );
            assert_eq!(
                shown.iter().any(|text| text.starts_with("Result: ")),
                is_last,
                "{count}"
            );
        }
        assert_eq!(rows, count);
        assert_eq!(check_places(job), pages.len());
    }

    #[test]
    fn f2_long_reports_repeat_the_table_head() {
        let many = |count: usize| {
            let live = Some([10, 10, 0]);
            let folders = (0..count).map(|n| row(&format!("Folder no {n}"), [10, 0, 0], live));
            run(JobStatus::Completed, Some(true), folders.collect())
        };
        // Each number of rows, so that every way to end a page is among them.
        for count in 0..=75 {
            check_pages(&many(count));
        }
        // With every note below the table.
        for count in 1..=45 {
            let mut job = many(count);
            job.results.matched = Some(false);
            job.results.counts.failed = 1;
            job.mailboxes[0].error_code = Some(ErrorCode::new("engine:source-changed"));
            let last = job.results.folders.last_mut().unwrap();
            last.source = path(&format!("Folder no {count} 📁 {}", "x".repeat(200)));
            last.dest = last.source.clone();
            let text = all(&job);
            assert!(text.contains("A box □") && text.contains("Mail that arrived after"));
            check_pages(&job);
        }
        // Each height of what stands above the table, with rows of two lines.
        for above in 0..=14 {
            for count in 1..=3 {
                let mut job = many(count);
                job.results.matched = Some(false);
                job.mailboxes = (1..=above + 2)
                    .map(|id| {
                        let mut mailbox = mailbox(id, "a@old.com", "a@new.com");
                        mailbox.status = MailboxStatus::Failed;
                        mailbox
                    })
                    .collect();
                if above > 10 {
                    job.job.exclude =
                        vec![path(&"x".repeat(80)); usize::try_from(above).unwrap() - 8];
                }
                check_pages(&job);
            }
        }
        assert_eq!(pages(&many(2)).len(), 2);
        assert_eq!(pages(&many(60)).len(), 4);
    }

    /// Twelve mailboxes that need a look, and eleven folders that are left out.
    fn many_mailboxes() -> RunResult {
        let mut job = partial();
        job.job.status = JobStatus::Failed;
        job.results.matched = None;
        job.mailboxes = (1..=13)
            .map(|id| {
                let address = format!("m{id}@old.com");
                let mut mailbox = mailbox(id, &address, &address);
                // It failed before it began.
                if id > 1 {
                    mailbox.status = MailboxStatus::Failed;
                    mailbox.started_at = None;
                }
                mailbox
            })
            .collect();
        job.job.exclude = (1..=11).map(|n| path(&format!("Left {n}"))).collect();
        job
    }

    #[test]
    fn the_first_page_names_ten_and_says_how_many_more() {
        let page = pages(&many_mailboxes()).remove(0);
        let shown = texts(&page);
        let head = "13 of 13 mailboxes need a look:";
        let from = shown.iter().position(|text| text == head).unwrap();
        // The worst first: what could be read stands before what failed.
        assert_eq!(shown[from + 1], "m2@old.com: not started in this run");
        assert_eq!(shown[from + 10], "m11@old.com: not started in this run");
        assert_eq!(shown[from + 11], "and 3 more, named below the table");
        let name = page
            .iter()
            .find(|line| line.text.contains("m2@old.com"))
            .unwrap();
        assert!(name.text.starts_with(&isolated("m2@old.com")));
        let left = "Folders left out: Left 1; Left 2; Left 3; Left 4; Left 5; Left 6; Left 7; Left 8; Left 9; Left 10 and \
                    1 more (each with all subfolders), see the CSV report";
        assert!(shown.concat().contains(left), "{shown:?}");
    }

    fn bold(page: &[Line]) -> Vec<String> {
        let lines = page
            .iter()
            .filter(|line| line.is_bold && (line.size - HEAD).abs() < 0.1);
        lines.map(|line| plain(&line.text)).collect()
    }

    /// `empty`: the addresses from which nothing was copied.
    fn good_batch(empty: &[&str]) -> RunResult {
        let mut job = run(
            JobStatus::Completed,
            Some(true),
            vec![row("Inbox", [1, 0, 0], Some([1, 1, 0]))],
        );
        for (id, address) in (2..).zip(empty) {
            job.mailboxes.push(mailbox(id, address, address));
        }
        job
    }

    /// Who signs it reads there what the migration did not cover.
    #[test]
    fn a_limit_stands_above_the_signature_when_the_mailbox_may_go() {
        let part = "Only a part of the mail is covered. Check the rest yourself before you delete the old mailbox.";
        let mut large = partial();
        large.job.since = Some(datetime!(2026-01-01 00:00 UTC));
        large.results.failures = vec![(ErrorCode::new("graph:413"), 3)];
        let good = run(
            JobStatus::Completed,
            Some(true),
            vec![row("Inbox", [1, 0, 0], Some([1, 1, 0]))],
        );
        let good = RunResult {
            job: large.job.clone(),
            ..good
        };
        for job in [large, good] {
            let pages = pages(&job);
            for page in [&pages[0], &pages[pages.len() - 1]] {
                assert!(bold(page).concat().contains(part), "{:?}", bold(page));
            }
        }
    }

    /// Who signs the last page has not read the first one again.
    #[test]
    fn the_signature_stands_below_what_has_to_stay() {
        let last = |job: &RunResult| {
            let page = pages(job).pop().unwrap();
            let bold = bold(&page);
            let from = bold.iter().position(|text| text.starts_with("Result: "));
            (bold[from.unwrap()..].to_vec(), texts(&page))
        };
        let good = "Result: Every message that this migration covers is at the destination.";
        let kept = |counted: &str| vec![good.to_owned(), counted.to_owned()];
        let one = good_batch(&["b@old.com"]);
        assert_eq!(last(&one).0, kept("Keep 1 old mailbox for now: b@old.com."));
        let first = pages(&one).remove(0);
        assert_eq!(bold(&first)[0], "Keep this mailbox for now.");
        assert!(!last(&one).1.concat().contains("need"));
        let three = good_batch(&["b@old.com", "c@old.com", "d@old.com"]);
        let named = "Keep 3 old mailboxes for now: b@old.com, c@old.com, d@old.com.";
        assert_eq!(last(&three).0, kept(named));
        assert_eq!(bold(&pages(&three)[0])[0], "Keep these mailboxes for now.");
        let four = good_batch(&["b@old.com", "c@old.com", "d@old.com", "e@old.com"]);
        let many = "Keep 4 old mailboxes for now. The report names them under \"4 of 5 mailboxes need a look\".";
        assert_eq!(last(&four).0, kept(many));
        // The bold face does not have these letters, and this one has no room.
        let long = format!("{}@old.com", "x".repeat(100));
        for name in ["受信@old.com", &long] {
            let counted = "Keep 1 old mailbox for now. The report names it under \"1 of 2 mailboxes needs a look\".";
            assert_eq!(last(&good_batch(&[name])).0, kept(counted));
            check_places(&good_batch(&[name]));
        }

        let mut limited = one;
        limited.job.include = vec![path("Inbox")];
        let part = "Only a part of the mail is covered. Check the rest yourself before you delete the old mailboxes.";
        let stays = "Keep 1 old mailbox for now: b@old.com.";
        assert_eq!(last(&limited).0, [good, part, stays]);
        assert_eq!(bold(&pages(&limited)[0])[0], part);
        assert!(!all(&limited).contains("covers only this part"));

        // Not good: how many mailboxes the list on the first page has.
        let (bold, shown) = last(&many_mailboxes());
        assert_eq!(bold[1..], ["Keep the old mailboxes for now."]);
        let from = shown.iter().position(|text| *text == bold[1]).unwrap();
        assert_eq!(shown[from + 1], "13 of 13 mailboxes need a look.");

        let mut signed = partial();
        let read = |job: &RunResult| {
            let shown = last(job).1;
            let read = shown.iter().find(|text| text.starts_with("I have read"));
            read.unwrap().clone()
        };
        signed.mailboxes = vec![mailbox(1, "a@old.com", "a@new.com")];
        assert_eq!(
            read(&signed),
            "I have read this report on the move from a@old.com to a@new.com and its result."
        );
        let batch = "I have read this report on 13 mailboxes and its result.";
        assert_eq!(read(&many_mailboxes()), batch);
    }

    #[test]
    fn the_other_mailboxes_are_named_below_the_table() {
        let mut job = many_mailboxes();
        for id in 14..=80 {
            let mut more = mailbox(id, &format!("m{id}@old.com"), "b@new.com");
            more.started_at = None;
            more.status = MailboxStatus::Failed;
            job.mailboxes.push(more);
        }
        let shown: Vec<_> = pages(&job).iter().flat_map(|page| texts(page)).collect();
        let at = |text: &str| shown.iter().position(|shown| shown == text).unwrap();
        let head = "More mailboxes that need a look";
        assert!(at("TOTAL") < at(head) && at(head) < at("What the columns mean"));
        assert_eq!(shown[at(head) + 1], "m12@old.com: not started in this run");
        for id in 2..=80 {
            let line = format!("m{id}@old.com: not started in this run");
            assert_eq!(shown.iter().filter(|text| **text == line).count(), 1);
        }
        check_places(&job);
        // The head stands with the first name, wherever the table ends.
        for (count, failed) in (0..=40).flat_map(|count| [(count, 0), (count, 1)]) {
            let folders = (0..count).map(|n| row(&format!("F{n}"), [1, 0, 0], None));
            job.results.folders = folders.collect();
            job.results.counts.failed = failed; // a note more
            for page in pages(&job) {
                let shown = texts(&page);
                let has = |text: &str| shown.iter().any(|shown| shown == text);
                assert_eq!(has(head), has("m12@old.com: not started in this run"));
            }
        }
        job.mailboxes.truncate(10);
        assert!(!all(&job).contains(head));
    }

    /// One name with many levels must not hold up the reports of everybody else.
    #[test]
    fn the_work_for_one_name_has_an_end() {
        let measured = |levels: usize, name: &str| {
            let mut pen = Pen::new().unwrap();
            pen.cell(&FolderPath(vec![name.to_owned(); levels]), 20.0);
            pen.measured
        };
        for name in ["Level", "a", "", "\u{200B}", "漢字漢字漢字"] {
            let most = measured(100, name);
            assert_eq!(measured(200, name), most, "{name:?}");
            assert!(most < 30_000, "{name:?}: {most}");
        }
    }

    /// Black is what holds the sheet together on paper: the frame, the head, the totals and the lines to sign on.
    #[test]
    fn only_the_lines_between_rows_are_grey() {
        let live = Some([1, 1, 0]);
        let folders = ["A", "B", "C"].map(|name| row(name, [1, 0, 0], live));
        let job = run(JobStatus::Completed, Some(true), folders.into());
        let pages = pages(&job);
        let bars = |is_black: bool, height: f32| {
            let lines = pages.iter().flatten();
            let bars = lines.filter(|line| line.text.is_empty() && line.is_bold == is_black);
            bars.filter(|line| (line.size - height).abs() < 0.01)
                .count()
        };
        // Head and totals, and four to sign on.
        assert_eq!((bars(true, 0.75), bars(false, 0.75)), (6, 0));
        // Two groups of columns, and no line below the last row, because the one of the totals follows.
        assert_eq!((bars(true, 0.5), bars(false, 0.5)), (0, 4));
    }

    #[test]
    fn what_belongs_together_stands_together() {
        // Each height of what stands above the steps.
        for count in 0..=40 {
            let folders = (0..count).map(|n| row(&format!("F{n}"), [1, 0, 0], Some([1, 1, 0])));
            let mut job = run(JobStatus::Completed, Some(true), folders.collect());
            job.job.since = Some(datetime!(2020-01-01 00:00 UTC));
            for page in pages(&job) {
                let shown = texts(&page);
                let has = |text: &str| shown.iter().any(|shown| shown.starts_with(text));
                for part in [
                    ["What the columns mean", "Missing at destination"],
                    [
                        "How to check these numbers yourself",
                        "Your count can be higher",
                    ],
                ] {
                    let first = shown.iter().any(|text| text == part[0]);
                    let last = shown.iter().filter(|text| text.starts_with(part[1]));
                    // The head of the table is in two lines, so it is not counted.
                    assert_eq!(first, last.count() == 1, "{count}: {part:?}");
                }
                assert_eq!(has("1. Old mailbox"), has("2. New mailbox"), "{count}");
            }
        }
        // The same below the frame, whatever its height is.
        for (refusals, named, long) in
            (0..3).flat_map(|a| (8..11).flat_map(move |b| (0..11).map(move |c| (a, b, c))))
        {
            let mut job = many_mailboxes();
            for n in 0..refusals {
                job.results
                    .folders
                    .push(refused(&format!("{n}{}", "Shared folder".repeat(6))));
            }
            job.mailboxes.truncate(1 + named);
            for (id, long) in (1..).zip(&mut job.mailboxes).take(long) {
                let address = format!("{}@old.com", "M".repeat(150));
                *long = Mailbox {
                    started_at: None,
                    status: MailboxStatus::Failed,
                    ..mailbox(id, &address, &address)
                };
            }
            for page in pages(&job) {
                let shown = texts(&page);
                let has = |start: &str| shown.iter().any(|text| text.starts_with(start));
                assert_eq!(
                    has("What this migration covers"),
                    has("Dates: "),
                    "{refusals} {named} {long}"
                );
            }
        }
        let pages = pages(&partial());
        let find = |start: &str| {
            let mut lines = pages.iter().flatten();
            lines.find(|line| line.text.starts_with(start)).unwrap()
        };
        assert!((find("Get-EXO").x - find("Administrators").x - 12.0).abs() < 0.1);
        // What to do stands apart from the reasons.
        let after = find("The failed messages are").y - find("The results page in the program").y;
        assert!((after - BODY * LINE - SPACE).abs() < 0.1, "{after}");
        // The meanings use the whole width.
        let meaning = find("messages of this migration");
        assert!((meaning.x + meaning.width - RIGHT).abs() < 0.1);
    }

    /// A run with everything that needs much room.
    fn crowded() -> RunResult {
        let long = |n: usize| NAMES.map(|name| name.repeat(n)).join("/");
        let refusals = (1..9).map(|n| refused(&long(n))).collect();
        let mut job = run(JobStatus::Cancelled, None, refusals);
        let most = i32::MAX;
        job.results.folders.extend((1..20).map(|n| {
            let mut row = row(&long(n), [0; 3], Some([most; 3]));
            (row.counts.migrated, row.counts.skipped, row.counts.failed) = (most, most, most);
            row
        }));
        job.results.counts.migrated = i32::MAX;
        let lists = (1..=1000).map(|n| path(&format!("{n}{}", "漢".repeat(200))));
        job.job.include = lists.clone().collect();
        job.job.exclude = lists.collect();
        job.job.since = Some(datetime!(2026-01-01 00:00 UTC));
        job.job.before = Some(datetime!(2026-02-01 00:00 UTC));
        let address = |domain: &str| format!("{}@{domain}", "a.long.name".repeat(9));
        job.mailboxes = vec![mailbox(1, &address("old.com"), &address("new.com"))];
        job.mailboxes[0].status = MailboxStatus::Failed;
        job.mailboxes[0].error_code = Some(ErrorCode::new("engine:source-changed"));
        job.job.run_no = 2;
        job.results.counts.failed = 3;
        for id in 2..14 {
            let address = format!("{}{id}@old.com", "漢".repeat(60));
            let mut waiting = mailbox(id, &address, "b@example.com");
            waiting.started_at = None;
            job.mailboxes.push(waiting);
        }
        job
    }

    #[test]
    fn no_text_runs_over_another_or_off_the_page() {
        check_places(&partial());
        check_places(&many_mailboxes());
        let job = crowded();
        assert!(check_places(&job) > 1);
        let shown = all(&job);
        assert!(shown.contains("and 990 more (each with all subfolders), see the CSV report"));
        // The signature stands below the result.
        let last = pages(&job).pop().unwrap();
        let last = texts(&last);
        for text in [
            "Result: not complete. 8 folders could not be read at the source, 3 messages",
            "Keep the old mailboxes for now.",
            "13 of 13 mailboxes need a look.",
            "Signature",
        ] {
            assert!(
                last.iter().any(|shown| shown.starts_with(text)),
                "{text}: {last:?}"
            );
        }
        assert_eq!(verification_pdf(&job, WAY).unwrap()[..5], *b"%PDF-");
        // Names that nobody would choose.
        let odd = [
            "",
            " ",
            "\0",
            "\u{FFFF}",
            "\u{10FFFF}",
            "\u{FDFD}",
            "🏳️‍🌈",
            "\u{200D}",
            "क्\u{200D}",
            "\u{301}",
        ];
        let odd = odd.map(|name| row(name, [0; 3], Some([0; 3])));
        let odd = run(JobStatus::Completed, Some(true), odd.into());
        check_places(&odd);
        assert_eq!(verification_pdf(&odd, WAY).unwrap()[..5], *b"%PDF-");
    }
}
