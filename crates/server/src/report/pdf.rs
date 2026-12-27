//! The verification report as pages to print and to sign.
//!
//! `layout` places the texts without a font, `Pen` draws them. Names of folders come from strangers: nothing in them may
//! turn the text beside them around, leave its column or stop the report.

use std::{collections::HashMap, ops::Range, sync::LazyLock};

use emaigrator_core::FolderPath;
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

use super::{dates, grouped, left_out, missing_note, new_address, run_name, status, without_a_row};
use crate::routes::results::{KEEP, RunResult, moment};

/// A4, landscape, in points.
const PAGE: (f32, f32) = (841.89, 595.28);
const MARGIN: f32 = 40.0;
const RIGHT: f32 = PAGE.0 - MARGIN;
const BOTTOM: f32 = PAGE.1 - MARGIN;
const WIDTH: f32 = RIGHT - MARGIN;

const BIG: f32 = 11.0;
const BODY: f32 = 9.0;
const SMALL: f32 = 8.0;
/// From one line to the next, in font sizes.
const LINE: f32 = 1.4;
const ROW: f32 = 14.0;

/// Row, mailbox and both folders. The six numbers share the rest.
const NAMES: [f32; 4] = [30.0, 144.0, 144.0, 143.89];
const NUMBER: f32 = 50.0;
/// Between two columns.
const GAP: f32 = 4.0;

/// So many names of folders stand in the lines above the table, and each is cut there after so many letters.
const MOST_NAMES: usize = 10;
const MOST_LETTERS: usize = 60;
/// A longer text is cut before anybody measures it.
const MOST_MEASURED: usize = 400;
/// So many letters of a name are read. No column and no line has room for more.
const MOST_READ: usize = 150;
/// More marks than this on one letter would grow into the lines above and below.
const MOST_MARKS: usize = 3;

/// Begins and ends a piece whose direction is its own: no name moves what stands beside it.
const ISOLATE: char = '\u{2068}';
const END_ISOLATE: char = '\u{2069}';

/// In the order in which they are tried. The last one draws an empty box for what it does not have.
const FONTS: [(&str, &[u8]); 7] = [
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

/// One text at its place. Without text it is a rule.
struct Line {
    x: f32,
    /// Of the feet of the letters.
    y: f32,
    /// A longer text is cut.
    width: f32,
    size: f32,
    /// Ends at `x + width` in place of beginning at `x`.
    is_right: bool,
    text: String,
}

struct Paper {
    pages: Vec<Vec<Line>>,
    /// Where the next line begins.
    y: f32,
}

impl Paper {
    fn new() -> Self {
        Self {
            pages: vec![vec![]],
            y: MARGIN,
        }
    }

    fn line(&mut self, line: Line) {
        if let Some(page) = self.pages.last_mut() {
            page.push(line);
        }
    }

    fn rule(&mut self, x: f32, width: f32) {
        let (y, size, text) = (self.y, 0.0, String::new());
        self.line(Line {
            x,
            y,
            width,
            size,
            is_right: false,
            text,
        });
    }

    /// The text of one column in the present line.
    fn put(&mut self, x: f32, width: f32, size: f32, is_right: bool, text: String) {
        if !text.is_empty() {
            let y = self.y + size * 1.1;
            self.line(Line {
                x,
                y,
                width,
                size,
                is_right,
                text,
            });
        }
    }

    /// Over the whole page, in as many lines as it needs.
    fn paragraph(&mut self, size: f32, text: &str) {
        for line in wrap(text, WIDTH / size) {
            if self.y + size * LINE > BOTTOM {
                self.pages.push(vec![]);
                self.y = MARGIN;
            }
            self.put(MARGIN, WIDTH, size, false, line);
            self.y += size * LINE;
        }
    }

    /// Six numbers, or what stands in place of the last three.
    fn numbers(&mut self, counts: [i64; 3], live: Result<[i64; 3], &str>) {
        let mut x = RIGHT - 6.0 * NUMBER;
        for count in counts.into_iter().chain(live.into_iter().flatten()) {
            let text = grouped(count);
            // A number is never cut: a long one is written smaller.
            let needs: f32 = text.chars().map(widest).sum();
            self.line(Line {
                x: x + GAP,
                y: self.y + SMALL * 1.1,
                width: NUMBER - GAP,
                size: SMALL.min((NUMBER - GAP) / needs),
                is_right: true,
                text,
            });
            x += NUMBER;
        }
        if let Err(text) = live {
            self.put(x + GAP, 3.0 * NUMBER - GAP, SMALL, true, text.to_owned());
        }
    }

    fn table_head(&mut self) {
        let mut x = MARGIN;
        let top = self.y;
        let names = ["Row", "Mailbox", "Folder", "Destination folder"];
        for (text, width) in names.into_iter().zip(NAMES) {
            self.y = top + SMALL * LINE;
            self.put(x, width - GAP, SMALL, false, text.to_owned());
            x += width;
        }
        for text in [
            ["", "Copied"],
            ["Already", "there"],
            ["", "Failed"],
            ["In source", "now"],
            ["Found at", "destination"],
            ["Missing at", "destination"],
        ] {
            self.y = top;
            for part in text {
                self.put(x + GAP, NUMBER - GAP, SMALL, true, part.to_owned());
                self.y += SMALL * LINE;
            }
            x += NUMBER;
        }
        self.y += 3.0;
        self.rule(MARGIN, WIDTH);
        self.y += 1.0;
    }

    fn new_page(&mut self) {
        self.pages.push(vec![]);
        self.y = MARGIN;
        self.table_head();
    }

    /// The first sentence is the answer. Each of the others has a line of its own.
    fn verdict(&mut self, before: &str, said: &[String]) {
        for (at, text) in said.iter().enumerate() {
            if at == 0 {
                self.paragraph(BIG, &format!("{before}{text}"));
            } else {
                self.paragraph(BODY, text);
            }
        }
    }
}

/// An upper bound for the width of a letter in font sizes, so that a paragraph can be cut into lines without a font.
fn widest(letter: char) -> f32 {
    match letter {
        ISOLATE | END_ISOLATE => 0.0,
        ' ' | '!' | '\'' | '(' | ')' | ',' | '.' | ':' | ';' | 'i' | 'j' | 'l' | '`' => 0.35,
        '%' | '@' | 'M' | 'W' | 'm' => 0.95,
        'A'..='Z' | 'w' | '&' => 0.8,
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

/// A name of somebody else, for the middle of a text of ours.
fn isolated(name: &str) -> String {
    let mut marks = 0;
    let clean = name.chars().filter_map(|letter| {
        let is_mark = bidi_class(letter) == BidiClass::NSM;
        marks = if is_mark { marks + 1 } else { 0 };
        let turns_text = matches!(letter,
            '\u{61C}' | '\u{200E}' | '\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
        let shown = if letter.is_control() || turns_text {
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
    format!("{ISOLATE}{clean}{END_ISOLATE}")
}

fn folder(path: &FolderPath) -> String {
    let names: Vec<_> = path.segments().iter().map(|name| isolated(name)).collect();
    names.join(" › ")
}

/// For the lines above the table. The table and the CSV have more of it.
fn short_folder(path: &FolderPath) -> String {
    let names = path.segments();
    let is_short = |names: &[String]| names.join(" › ").chars().count() <= MOST_LETTERS;
    // The last levels tell two folders apart.
    match (0..names.len()).find(|&from| is_short(&names[from..])) {
        Some(0) => folder(path),
        Some(from) => format!("… › {}", folder(&FolderPath(names[from..].to_vec()))),
        None => {
            let last = names.last().into_iter().flat_map(|name| name.chars());
            isolated(&(last.take(MOST_LETTERS).collect::<String>() + "…"))
        }
    }
}

/// Gives the verdict back, for the last page.
fn above_the_table(paper: &mut Paper, run: &RunResult, [from, to]: [&str; 2]) -> Vec<String> {
    let job = &run.job;
    paper.paragraph(16.0, "EMaigrator verification report");
    paper.y += 4.0;
    let when = |at: Option<_>| at.map_or_else(|| "unknown".to_owned(), moment);
    for text in [
        format!("From {from} to {to}"),
        format!(
            "Status: {}.  Run: {}.  Started: {}.  Finished: {}.",
            status(job),
            run_name(job),
            when(job.started_at),
            when(job.finished_at)
        ),
    ] {
        paper.paragraph(BODY, &text);
    }
    paper.y += 5.0;
    let said = run.verdict(short_folder);
    paper.verdict("", &said);
    paper.y += 5.0;
    paper.paragraph(BODY, &format!("Dates: {}", dates(job, moment)));
    let left_out = left_out(job, MOST_NAMES, short_folder);
    paper.paragraph(BODY, &format!("Folders left out: {left_out}"));
    if let Some(text) = without_a_row(run, MOST_NAMES, isolated) {
        paper.paragraph(BODY, &format!("Mailboxes without a row below: {text}"));
    }
    paper.y += 8.0;
    said
}

/// Pages of placed text. No font is needed to read them.
fn layout(run: &RunResult, way: [&str; 2]) -> Vec<Vec<Line>> {
    let mut paper = Paper::new();
    let said = above_the_table(&mut paper, run, way);
    // The head does not stand alone at the end of a page.
    if paper.y + 60.0 > BOTTOM {
        paper.new_page();
    } else {
        paper.table_head();
    }
    let [row_width, mailbox_width, source_width, dest_width] = NAMES;
    let mailboxes: HashMap<_, _> = run.mailboxes.iter().map(|row| (row.id, row)).collect();
    for (number, row) in (1..).zip(&run.results.folders) {
        let mailbox = mailboxes.get(&row.mailbox);
        let new_address = mailbox.and_then(|mailbox| new_address(mailbox));
        let height = if new_address.is_some() {
            ROW + 10.0
        } else {
            ROW
        };
        if paper.y + height > BOTTOM {
            paper.new_page();
        }
        let top = paper.y;
        let mut x = MARGIN;
        let width = row_width - 2.0 * GAP;
        paper.put(x, width, SMALL, true, format!("{number}"));
        x += row_width;
        let source = mailbox.map_or_else(String::new, |mailbox| isolated(mailbox.source.as_str()));
        paper.put(x, mailbox_width - GAP, SMALL, false, source);
        if let Some(dest) = new_address {
            paper.y = top + 10.0;
            let text = format!("to {}", isolated(dest));
            paper.put(x, mailbox_width - GAP, SMALL, false, text);
            paper.y = top;
        }
        x += mailbox_width;
        paper.put(x, source_width - GAP, SMALL, false, folder(&row.source));
        x += source_width;
        paper.put(x, dest_width - GAP, SMALL, false, folder(&row.dest));
        let unknown = if row.error.is_some() {
            "could not be read"
        } else {
            "not checked"
        };
        let live = all_three(row.source_count, row.dest_found, row.dest_missing).ok_or(unknown);
        let counts = [row.counts.migrated, row.counts.skipped, row.counts.failed];
        paper.numbers(counts.map(i64::from), live.map(|live| live.map(i64::from)));
        paper.y = top + height;
        paper.rule(MARGIN, WIDTH);
    }

    below_the_table(&mut paper, run, said);

    let count = paper.pages.len();
    for number in 1..=count {
        let half = WIDTH / 2.0;
        let id = format!("Migration {}", run.job.id);
        let page = format!("Page {number} of {count}");
        for (x, is_right, text) in [(MARGIN, false, id), (MARGIN + half, true, page)] {
            paper.pages[number - 1].push(Line {
                x,
                y: PAGE.1 - 24.0,
                width: half,
                size: SMALL,
                is_right,
                text,
            });
        }
    }
    paper.pages
}

/// They stay together: nobody signs a sheet without numbers. A sheet that is not the first also says the result.
fn below_the_table(paper: &mut Paper, run: &RunResult, mut said: Vec<String>) {
    let end = |paper: &mut Paper, said: &[String]| {
        totals(paper, run);
        paper.verdict("Result: ", said);
        if !said.is_empty() {
            paper.y += 10.0;
        }
        closing(paper);
    };
    let fits = |y: f32, said: &[String]| {
        let pages = vec![vec![]];
        let mut trial = Paper { pages, y };
        end(&mut trial, said);
        trial.pages.len() == 1 && trial.y <= BOTTOM
    };
    if paper.pages.len() == 1 && fits(paper.y, &[]) {
        end(paper, &[]);
    } else {
        let mut empty = Paper::new();
        empty.table_head();
        if !fits(empty.y, &said) {
            let first = said.remove(0);
            said.retain(|text| text.starts_with(KEEP));
            said.insert(0, first);
        }
        if !fits(paper.y, &said) {
            paper.new_page();
        }
        end(paper, &said);
    }
}

fn all_three<T>(at_source: Option<T>, found: Option<T>, missing: Option<T>) -> Option<[T; 3]> {
    Some([at_source?, found?, missing?])
}

fn totals(paper: &mut Paper, run: &RunResult) {
    paper.y += 2.0;
    paper.rule(MARGIN, WIDTH);
    let [row_width, mailbox_width, ..] = NAMES;
    let text = "TOTAL".to_owned();
    paper.put(MARGIN + row_width, mailbox_width, SMALL, false, text);
    let live = all_three(
        run.total(|row| row.source_count),
        run.total(|row| row.dest_found),
        run.total(|row| row.dest_missing),
    );
    let counts = run.results.counts;
    let counts = [counts.migrated, counts.skipped, counts.failed];
    paper.numbers(counts.map(i64::from), live.ok_or("no total"));
    paper.y += ROW;
    if let Some(note) = missing_note(run) {
        paper.paragraph(BODY, &note);
    }
    paper.y += 10.0;
}

/// What the reader has to know, and where to sign.
fn closing(paper: &mut Paper) {
    paper.paragraph(BIG, "How to check these numbers yourself");
    paper.y += 2.0;
    for text in [
        "In source now: the messages in the old folder when it was checked. Count the folder in your old mail program, \
         with the same dates.",
        "Found at destination: how many messages of this migration were in the new mailbox when it was checked. It can be \
         more than In source now: mail that was deleted from the old mailbox after it was copied counts too.",
        "In Microsoft 365 an administrator can list the folder sizes. Sign in with Connect-ExchangeOnline, then run",
        "Get-EXOMailboxFolderStatistics -Identity <address> | Format-Table FolderPath,ItemsInFolder",
        "That number can be higher: it also counts mail that was there before, mail that came later, and hidden items. \
         It can be lower: somebody can have moved mail to another folder, or deleted it.",
        "Missing at destination: messages that were copied and are not there any more. Messages that could not be copied \
         are under Failed.",
        "A name with … is cut. The CSV report has the whole name in the same row.",
    ] {
        paper.paragraph(BODY, text);
    }
    paper.y += 6.0;
    let text =
        "This report covers mail only. Contacts, calendars and mail rules are not part of it.";
    paper.paragraph(BODY, text);
    paper.y += 36.0;
    let width = (WIDTH - 40.0) / 3.0;
    let mut x = MARGIN;
    for text in ["Name", "Date", "Signature"] {
        paper.rule(x, width);
        paper.put(x, width, SMALL, false, text.to_owned());
        x += width + 20.0;
    }
    paper.y += SMALL * LINE;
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
}

impl Pen {
    fn new() -> Option<Self> {
        let faces = FACES.as_ref()?.iter();
        Some(Self {
            faces: faces
                .map(|face| (ShaperFont::new(&face.shapes), face))
                .collect(),
            plans: HashMap::new(),
            buffer: Buffer::new(),
        })
    }

    /// The glyphs of a text without line breaks, in the order in which they are seen.
    fn shape(&mut self, text: &str) -> Vec<Run> {
        let bidi = ParagraphBidiInfo::new(text, Some(Level::ltr()));
        let (levels, pieces) = bidi.visual_runs(0..text.len());
        let mut runs = Vec::new();
        for piece in pieces {
            let is_rtl = levels[piece.start].is_rtl();
            self.piece(text, piece, is_rtl, 0, &mut runs);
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
                (glyphs, is_whole || is_last)
            })
            .collect();
        for part in clusters.chunk_by(|a, b| a.1 == b.1) {
            let ranges = part.iter().map(|(glyphs, _)| &glyphs[0].text_range);
            if part[0].1 {
                let glyphs = part.iter().flat_map(|(glyphs, _)| glyphs.iter().cloned());
                runs.push(Run {
                    face,
                    glyphs: glyphs.collect(),
                });
            } else {
                let start = ranges.clone().map(|range| range.start).min();
                let end = ranges.map(|range| range.end).max();
                let missing = start.unwrap_or(piece.start)..end.unwrap_or(piece.end);
                self.piece(text, missing, is_rtl, face + 1, runs);
            }
        }
    }

    /// The text as it is drawn, with its glyphs: cut with `…` when it is wider than `room` font sizes.
    fn fit(&mut self, text: &str, room: f32) -> (String, Vec<Run>) {
        let most = text.char_indices().nth(MOST_MEASURED);
        let start = most.map_or(text, |(end, _)| &text[..end]);
        let runs = self.shape(start);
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
            let runs = self.shape(&cut);
            if end == 0 || width(&runs) <= room {
                return (cut, runs);
            }
        }
    }

    fn draw(&mut self, line: &Line, surface: &mut Surface<'_>) -> Result<(), PdfError> {
        if line.text.is_empty() {
            let rule = Rect::from_xywh(line.x, line.y, line.width, 0.5).ok_or(PdfError::Size)?;
            let mut path = PathBuilder::new();
            path.push_rect(rule);
            surface.set_fill(Some(Fill {
                paint: luma::Color::new(170).into(),
                ..Fill::default()
            }));
            surface.draw_path(&path.finish().ok_or(PdfError::Size)?);
            surface.set_fill(None);
            return Ok(());
        }
        let (text, runs) = self.fit(&line.text, line.width / line.size);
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
    for lines in layout(run, way) {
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

    fn texts(page: &[Line]) -> Vec<&str> {
        page.iter().map(|line| line.text.as_str()).collect()
    }

    /// The pieces of a text as they are seen from left to right.
    fn seen(text: &str) -> Vec<String> {
        let runs = Pen::new().unwrap().shape(text);
        let piece = |run: &Run| {
            let ranges = || run.glyphs.iter().map(|glyph| glyph.text_range.clone());
            let start = ranges().map(|range| range.start).min().unwrap();
            let end = ranges().map(|range| range.end).max().unwrap();
            let isolates = [ISOLATE, END_ISOLATE];
            text[start..end].replace(isolates, "")
        };
        runs.iter().map(piece).collect()
    }

    /// Everything is on the paper, in its column, and beside its neighbours.
    fn check_places(run: &RunResult) -> usize {
        let mut pen = Pen::new().unwrap();
        let pages = layout(run, WAY);
        for page in &pages {
            let lines: Vec<_> = page.iter().filter(|line| !line.text.is_empty()).collect();
            for line in &lines {
                assert!(line.x >= MARGIN && line.x + line.width <= RIGHT + 0.1);
                assert!(line.y > MARGIN && line.y <= PAGE.1 - 24.0, "{}", line.text);
                let (_, runs) = pen.fit(&line.text, line.width / line.size);
                assert!(width(&runs) * line.size <= line.width, "{}", line.text);
            }
            for (at, a) in lines.iter().enumerate() {
                for b in &lines[at + 1..] {
                    let is_beside = a.x + a.width <= b.x || b.x + b.width <= a.x;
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
            let glyphs = ids(&pen.shape(&isolated(name)));
            assert!(!glyphs.is_empty() && !glyphs.contains(&0), "{name}");
        }
        // No font has the first one. It is an empty box.
        for name in ["📁", "\u{7}", "\u{202E}", "a\u{0}b"] {
            assert!(!pen.shape(&isolated(name)).is_empty(), "{name:?}");
        }
        assert_eq!(ids(&pen.shape("📁")), [0]);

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
            let (cut, runs) = pen.fit(&name, 15.0);
            assert!(cut.ends_with('…') && name.starts_with(cut.trim_end_matches('…')));
            let used = width(&runs);
            assert!(used <= 15.0 && used > 12.0, "{cut}: {used}");
            let kept = pen.fit(&name, 200.0).0;
            assert_eq!(kept, name);
        }
        // It is read from the right, so its end stands at the left.
        let (cut, _) = pen.fit(&isolated(&"אבגד ".repeat(9)), 15.0);
        assert!(seen(&cut)[0].starts_with('…'), "{:?}", seen(&cut));
        // A text without any width.
        let nothing = "\u{200B}".repeat(100_000);
        assert_eq!(pen.fit(&nothing, 15.0).0.chars().last(), Some('…'));
        assert_eq!(pen.fit("W", 0.5).0, "…");
        // Nobody waits for the end of a very long name.
        assert!(isolated(&"x".repeat(1000)).chars().count() < 160);
    }

    #[test]
    fn a_line_of_a_paragraph_is_never_wider_than_the_page() {
        let mut pen = Pen::new().unwrap();
        for letter in ' '..='~' {
            let real = width(&pen.shape(&letter.to_string()));
            assert!(real <= widest(letter), "{letter}: {real}");
        }
        let text = format!("{} {} end", "word ".repeat(30), "W".repeat(30));
        let lines = wrap(&text, 20.0);
        assert_eq!(lines.concat(), text);
        for line in &lines {
            assert!(width(&pen.shape(line.trim_end())) <= 20.0, "{line}");
        }
        assert_eq!(wrap("a b", 20.0), ["a b"]);
    }

    #[test]
    fn f2_report_shows_both_live_counts() {
        let job = partial();
        let pages = layout(&job, WAY);
        assert_eq!(pages.len(), 1);
        let shown = texts(&pages[0]);
        for text in [
            "2,195",
            "2,192",
            "3,201",
            "3,198",
            // Each sentence of the result has its own line.
            "The two mailboxes do not match yet.",
            "3 messages could not be copied.",
            "Keep the old mailbox for now.",
            "Checked on 27 December 2026 at 05:05 UTC. Mail that reached the old mailbox later is not in this result.",
            "From IMAP to Microsoft 365",
            "Status: Needs your decision.  Run: Copy (run 1).  Started: 27 December 2026 at 04:53 UTC.  \
             Finished: 27 December 2026 at 05:06 UTC.",
            "Dates: all",
            "Folders left out: none",
            "Migration 0193e7a0-0000-7000-8000-000000000001",
            "Page 1 of 1",
        ] {
            assert!(shown.contains(&text), "{text}: {shown:?}");
        }
        let all = shown.join("");
        for text in [
            "In source now: the messages in the old folder when it was checked. Count the folder in your old mail program, with the same dates.",
            "Found at destination: how many messages of this migration were in the new mailbox when it was checked. It can be more \
             than In source now: mail that was deleted from the old mailbox after it was copied counts too.",
            "In Microsoft 365 an administrator can list the folder sizes. Sign in with Connect-ExchangeOnline, then run",
            "That number can be higher: it also counts mail that was there before, mail that came later, and hidden items. \
             It can be lower: somebody can have moved mail to another folder, or deleted it.",
            "A name with … is cut. The CSV report has the whole name in the same row.",
            "Get-EXOMailboxFolderStatistics -Identity <address> | Format-Table FolderPath,ItemsInFolder",
            "Missing at destination: messages that were copied and are not there any more. Messages that could not be copied are under Failed.",
            "This report covers mail only. Contacts, calendars and mail rules are not part of it.",
        ] {
            assert!(all.contains(text), "{text}: {all}");
        }
        for text in [
            "not checked",
            "no total",
            "Copied and Already there",
            "without a row",
            "Result:",
        ] {
            assert!(!all.contains(text), "{text}");
        }

        let mut job = partial();
        job.results.matched = None;
        job.results.folders.push(refused("Shared/Team"));
        job.results.folders.push(row("Sent", [0; 3], None));
        let pages = layout(&job, WAY);
        let shown = texts(&pages[0]);
        for text in ["could not be read", "not checked", "no total"] {
            let found = shown.iter().filter(|shown| **shown == text);
            assert_eq!(found.count(), 1, "{text}");
        }
        assert!(!shown.contains(&"3,201"));
        let verdict = shown.iter().find(|text| text.starts_with("Not complete"));
        let verdict = verdict.unwrap().replace([ISOLATE, END_ISOLATE], "");
        let sentence = "Not complete: the folder Shared › Team could not be read at the source.";
        assert_eq!(verdict, sentence);
    }

    /// Each number stands under its head, in the row of its folder.
    #[test]
    fn every_number_stands_under_its_head() {
        let mut one = row("A", [11, 22, 33], Some([44, 55, 66]));
        one.dest = path("B");
        let mut two = row("C", [101, 102, 1030], Some([104, 105, 106]));
        two.dest = path("D");
        two.mailbox = uuid::Uuid::from_u128(2);
        let mut job = run(JobStatus::Partial, Some(false), vec![one, two]);
        job.mailboxes = vec![
            mailbox(1, "a@old.com", "a@new.com"),
            mailbox(2, "b@old.com", "b@old.com"),
        ];
        let page = layout(&job, WAY).remove(0);
        // Every line as it is read, with the edge that each of its texts stands at.
        let read = |first: &str| {
            let y = page.iter().find(|line| line.text == first).unwrap().y;
            let line = page
                .iter()
                .filter(|line| (line.y - y).abs() < 0.1 && !line.text.is_empty());
            let line = line.map(|line| {
                let edge = if line.is_right { line.width } else { 0.0 };
                let text = line.text.replace([ISOLATE, END_ISOLATE], "");
                ((line.x + edge).round(), text)
            });
            line.unzip::<_, _, Vec<_>, Vec<_>>()
        };
        let (_, upper) = read("Already");
        assert_eq!(upper, ["Already", "In source", "Found at", "Missing at"]);
        let (heads, names) = read("Row");
        assert_eq!(
            names[..4],
            ["Row", "Mailbox", "Folder", "Destination folder"]
        );
        let below = [
            "Copied",
            "there",
            "Failed",
            "now",
            "destination",
            "destination",
        ];
        assert_eq!(names[4..], below);
        let (edges, first) = read("1");
        let numbers = ["11", "22", "33", "44", "55", "66"];
        assert_eq!(first[..4], ["1", "a@old.com", "A", "B"]);
        assert_eq!(first[4..], numbers);
        assert_eq!(edges[1..], heads[1..]);
        let (_, second) = read("2");
        assert_eq!(second[..4], ["2", "b@old.com", "C", "D"]);
        assert_eq!(second[4..], ["101", "102", "1,030", "104", "105", "106"]);
        let (edges, totals) = read("TOTAL");
        let numbers = ["TOTAL", "112", "124", "1,063", "148", "160", "172"];
        assert_eq!(totals, numbers);
        assert_eq!(edges[1..], heads[4..]);
        let shown = texts(&page);
        let to = format!("to {}", isolated("a@new.com"));
        assert_eq!(
            shown
                .iter()
                .filter(|text| text.starts_with("to "))
                .collect::<Vec<_>>(),
            [&to]
        );
        let note = "Copied and Already there also count the 172 messages that were missing at the destination when it was checked.";
        assert!(shown.contains(&note), "{shown:?}");

        let file = verification_pdf(&job, WAY).unwrap();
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
    fn a_folder_above_the_table_keeps_its_last_levels() {
        let short = |text: &str| short_folder(&path(text)).replace([ISOLATE, END_ISOLATE], "");
        assert_eq!(short("Projects/2026"), "Projects › 2026");
        let deep =
            "Projects/Customers/Germany/Berlin/Year 2024/Quarter 3/Invoices and other papers";
        let end = "… › Berlin › Year 2024 › Quarter 3 › Invoices and other papers";
        assert_eq!(short(deep), end);
        let long = format!("A/{}", "b".repeat(61));
        assert_eq!(short(&long), format!("{}…", "b".repeat(60)));
        assert_eq!(
            short(&format!("A/{}", "b".repeat(60))),
            format!("… › {}", "b".repeat(60))
        );
    }

    #[test]
    fn a_number_is_never_cut() {
        let mut pen = Pen::new().unwrap();
        for number in [0, 9_999_999, i64::from(i32::MAX), i64::MAX] {
            let mut paper = Paper::new();
            paper.numbers([number; 3], Ok([number; 3]));
            for line in &paper.pages[0] {
                let (text, _) = pen.fit(&line.text, line.width / line.size);
                assert_eq!(text.replace(',', ""), number.to_string());
                assert_eq!(line.size == SMALL, number < 10_000_000, "{text}");
            }
        }
    }

    #[test]
    fn f2_long_reports_repeat_the_table_head() {
        let many = |count: usize| {
            let live = Some([10, 10, 0]);
            let folders = (0..count).map(|n| row(&format!("Folder {n}"), [10, 0, 0], live));
            run(JobStatus::Completed, Some(true), folders.collect())
        };
        // Each number of rows, so that every way to end a page is among them.
        for count in 0..=60 {
            let job = many(count);
            let pages = layout(&job, WAY);
            let mut rows = 0;
            for (number, page) in (1..).zip(&pages) {
                let shown = texts(page);
                for text in [
                    "Row",
                    "Mailbox",
                    "Copied",
                    "Failed",
                    "In source",
                    "Found at",
                ] {
                    let found = shown.iter().filter(|shown| **shown == text);
                    assert_eq!(found.count(), 1, "{count}: {text} on page {number}");
                }
                let name = format!("Page {number} of {}", pages.len());
                assert!(shown.contains(&name.as_str()), "{count}: {name}");
                let is_last = number == pages.len();
                // The sheet that somebody signs says what is signed.
                let result =
                    "Result: Every message that this migration covers is at the destination.";
                assert_eq!(shown.contains(&result), is_last && number > 1, "{count}");
                for text in ["TOTAL", "Name", "Date", "Signature"] {
                    assert_eq!(shown.contains(&text), is_last, "{count}: {text}");
                }
                rows += shown.iter().filter(|text| text.contains("Folder ")).count();
            }
            // The source and the destination.
            assert_eq!(rows, 2 * count);
            assert_eq!(check_places(&job), pages.len());
        }
        assert!(layout(&many(60), WAY).len() > 1);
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
        for id in 2..5 {
            let address = format!("{}{id}@old.com", "漢".repeat(60));
            let mut waiting = mailbox(id, &address, "b@example.com");
            waiting.started_at = None;
            job.mailboxes.push(waiting);
        }
        job
    }

    #[test]
    fn no_text_runs_over_another_or_off_the_page() {
        let job = crowded();
        assert!(check_places(&job) > 1);
        let pages = layout(&job, WAY);
        // What stands above the table needs more than one page.
        let above = pages.iter().take(2).flat_map(|page| texts(page));
        let all = above.collect::<String>();
        assert!(
            all.contains("and 990 more (and all folders below), see the CSV report"),
            "{all}"
        );
        assert!(all.contains("3 mailboxes were not started in this run."));
        assert!(all.contains("Mailboxes without a row below: "));
        // The signature stands below the whole result.
        let last = texts(pages.last().unwrap());
        assert!(
            last.iter()
                .any(|text| text.starts_with("Result: Not complete: these"))
        );
        assert!(last.contains(&"3 mailboxes were not started in this run."));
        assert!(last.contains(&"Keep the old mailboxes for now."));
        assert!(last.contains(&"Signature"));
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

    #[test]
    fn a_result_that_is_too_long_for_the_last_page_is_shortened() {
        let mut said = vec!["Reason.".to_owned(); 60];
        said.push("Keep the old mailbox for now.".to_owned());
        let mut paper = Paper::new();
        paper.new_page();
        below_the_table(&mut paper, &crowded(), said);
        let last = texts(paper.pages.last().unwrap());
        assert!(last.contains(&"Result: Reason."));
        assert!(!last.contains(&"Reason."));
        assert!(last.contains(&"Keep the old mailbox for now."));
        assert!(last.contains(&"Signature"));
    }
}
