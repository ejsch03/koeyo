//! What messages say, which is Markdown. Slint's own text can be bold, a link, and so on; but it
//! knows neither headings nor quotes, blocks of code nor tables. So what's said is made of blocks,
//! one below the other, and what each has of text is Slint's.

use crate::{
    Block, BlockKind, Span, TableCell, TableRow,
    ink::{self, Code, Ink, Part, Parts},
    links,
};
use i_slint_core::styled_text::parse_markdown;
use koeyo_common::proto::MessageId;
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Parser, Tag, TagEnd};
use slint::{ModelRc, StyledText, VecModel};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    ops::Range,
    rc::Rc,
};

/// How far in what's quoted is, and what's in a list, in logical pixels.
const QUOTE: f32 = 14.0;
const LIST: f32 = 22.0;
/// How much wider a list is for each digit that its numbers have, but for the first.
const DIGIT: f32 = 8.5;
/// How many quotes and lists in each other are told apart.
const DEEPEST: usize = 8;
/// Whoever writes more blocks than this, or cells of a table, gets to see them as they're typed.
const MOST_BLOCKS: usize = 250;
const MOST_CELLS: usize = 400;
/// How large text is, and headings are, from the first kind on.
const SIZE: f32 = 15.0;
const HEADINGS: [f32; 3] = [22.0, 19.0, 17.0];
/// What stands for a name or an address while the rest is read, so that nothing in it counts as
/// Markdown.
const HELD: char = '\u{e000}';
/// Where Slint puts texts into others.
const HERE: char = '\u{e541}';

/// How a part of a text looks.
#[derive(Clone, Debug, Default, PartialEq)]
struct Looks {
    bold: bool,
    italic: bool,
    struck: bool,
    underlined: bool,
    code: bool,
    /// Whether it mentions someone.
    name: bool,
    link: Option<Rc<str>>,
}

#[derive(Clone, Debug, PartialEq)]
struct Piece {
    text: String,
    looks: Looks,
}

/// Lines, of pieces that each look one way.
#[derive(Clone, Debug, Default)]
struct Text {
    lines: Vec<Vec<Piece>>,
}

#[derive(Debug)]
enum Kind {
    Text(Text),
    Code(Code),
    Table(Vec<Vec<Text>>, Vec<Alignment>),
    Line,
}

/// A block of what's said.
#[derive(Debug)]
struct Said {
    kind: Kind,
    /// Which kind of heading it is, from 1 on. 0 is none.
    heading: usize,
    /// What it's in, by number.
    place: Vec<usize>,
    /// Where the lines beside what's quoted are, and how many of them go on from the block above.
    bars: Vec<f32>,
    joined: usize,
    /// How far from the left it is, and from the block above.
    indent: f32,
    gap: f32,
    /// What's before what's first in a list's item, and where that ends.
    marker: Marker,
    edge: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum Marker {
    #[default]
    None,
    Text(String),
    /// A box, and whether it's ticked.
    Task(bool),
}

/// What a block is in.
#[derive(Debug)]
struct Within {
    number: usize,
    kind: Inside,
    /// How far from the left what's in it is.
    indent: f32,
}

#[derive(Debug)]
enum Inside {
    /// With the line beside it there.
    Quote(f32),
    /// The number that's next, if it has any.
    List(Option<u64>),
    /// What's before it, until something is.
    Item(Marker),
}

impl Text {
    fn push(&mut self, text: &str, looks: &Looks) {
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 || self.lines.is_empty() {
                self.lines.push(Vec::new());
            }
            let Some(line) = self.lines.last_mut().filter(|_| !part.is_empty()) else {
                continue;
            };
            match line.last_mut().filter(|last| last.looks == *looks) {
                Some(last) => last.text.push_str(part),
                None => line.push(Piece {
                    text: part.to_owned(),
                    looks: looks.clone(),
                }),
            }
        }
    }

    fn is_blank(&self) -> bool {
        let mut pieces = self.lines.iter().flatten();
        pieces.all(|piece| piece.text.trim().is_empty())
    }

    /// Without its looks, as Slint counts what's in it.
    fn bare(&self) -> String {
        let line = |line: &Vec<Piece>| line.iter().map(|piece| piece.text.as_str()).collect();
        self.lines
            .iter()
            .map(line)
            .collect::<Vec<String>>()
            .join("\n")
    }

    /// Where it mentions someone.
    fn names(&self) -> Vec<Span> {
        let (mut names, mut at) = (Vec::new(), 0);
        for line in &self.lines {
            for piece in line {
                let end = at + piece.text.len();
                if piece.looks.name {
                    names.push(Span {
                        from: at as i32,
                        to: end as i32,
                    });
                }
                at = end;
            }
            at += 1;
        }
        names
    }

    /// As Slint shows it, with names in this color, if there's one.
    fn styled(&self, accent: Option<&str>) -> StyledText {
        let (mut form, mut with) = (String::new(), Vec::new());
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                form.push('\n');
            }
            if line.is_empty() {
                form.push(HERE);
                with.push(StyledText::default());
            }
            for piece in line {
                form.push(HERE);
                with.push(piece.styled(accent));
            }
        }
        parse_markdown(&form, &with)
    }
}

impl Piece {
    fn styled(&self, accent: Option<&str>) -> StyledText {
        let looks = &self.looks;
        let mut text = StyledText::from_plain_text(&self.text);
        for (has, form) in [
            (looks.code, format!("`{HERE}`")),
            (looks.bold, format!("**{HERE}**")),
            (looks.italic, format!("*{HERE}*")),
            (looks.struck, format!("~~{HERE}~~")),
            (looks.underlined, format!("<u>{HERE}</u>")),
        ] {
            if has {
                text = parse_markdown(&form, &[text]);
            }
        }
        if let Some(accent) = accent.filter(|_| looks.name) {
            text = parse_markdown(&format!("<font color=\"{accent}\">{HERE}</font>"), &[text]);
        }
        if let Some(link) = &looks.link {
            let link = StyledText::from_plain_text(link);
            text = parse_markdown(&format!("[{HERE}](<{HERE}>)"), &[text, link]);
        }
        text
    }
}

/// Reads one text after another, as it's in Markdown.
struct Reader<'a> {
    /// What's read, and what's held back from it.
    source: &'a str,
    held: &'a BTreeMap<usize, Held<'a>>,
    said: Vec<Said>,
    within: Vec<Within>,
    /// How many quotes, lists and items there were.
    count: usize,
    /// The text that's being read, and where it started.
    now: Option<(usize, Text)>,
    /// Where the block before it ended.
    end: usize,
    /// In how many of each it is.
    bold: usize,
    italic: usize,
    struck: usize,
    underlined: usize,
    /// Where the link leads that it's in, and in how many (pictures are links, too).
    link: Option<Rc<str>>,
    links: usize,
}

/// A name, or an address.
struct Held<'a> {
    typed: &'a str,
    link: Option<Rc<str>>,
}

impl Reader<'_> {
    fn looks(&self) -> Looks {
        Looks {
            bold: self.bold > 0,
            italic: self.italic > 0,
            struck: self.struck > 0,
            underlined: self.underlined > 0,
            code: false,
            name: false,
            link: self.link.clone(),
        }
    }

    fn text(&mut self, at: usize) -> &mut Text {
        &mut self.now.get_or_insert_with(|| (at, Text::default())).1
    }

    /// Adds some that's there, with what was held back from it.
    fn push(&mut self, text: &str, at: Range<usize>, looks: &Looks) {
        let held = self.held;
        let mut held = held.range(at.clone()).map(|(_, held)| held);
        for (i, part) in text.split(HELD).enumerate() {
            if i > 0
                && let Some(held) = held.next()
            {
                let looks = Looks {
                    name: held.link.is_none() && !looks.code,
                    link: looks.link.clone().or_else(|| held.link.clone()),
                    ..looks.clone()
                };
                self.text(at.start).push(held.typed, &looks);
            }
            self.text(at.start).push(part, looks);
        }
    }

    fn place(&self) -> Vec<usize> {
        self.within.iter().map(|within| within.number).collect()
    }

    fn indent(&self) -> f32 {
        self.within.last().map_or(0.0, |within| within.indent)
    }

    fn enter(&mut self, kind: Inside, by: f32) {
        let by = if self.within.len() < DEEPEST { by } else { 0.0 };
        self.count += 1;
        self.within.push(Within {
            number: self.count,
            kind,
            indent: self.indent() + by,
        });
    }

    /// Whether the innermost item still has to show what's before it.
    fn is_marked(&self) -> bool {
        let mut inside = self.within.iter().rev().map(|within| &within.kind);
        inside
            .find_map(|kind| match kind {
                Inside::Item(marker) => Some(*marker != Marker::None),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// The text that's being read ends there, if there's one.
    fn close(&mut self, end: usize, heading: usize) {
        let Some((at, text)) = self.now.take() else {
            return;
        };
        if text.is_blank() && !self.is_marked() {
            return;
        }
        let place = self.place();
        if let Some(before) = self.said.last_mut()
            && let Kind::Text(before_it) = &mut before.kind
            && (before.heading, heading) == (0, 0)
            && before.place == place
        {
            // One text, so that more than a paragraph can be selected.
            before_it.lines.push(Vec::new());
            before_it.lines.extend(text.lines);
            self.end = end;
            return;
        }
        self.add(Kind::Text(text), heading, at..end);
    }

    fn add(&mut self, kind: Kind, heading: usize, at: Range<usize>) {
        let place = self.place();
        let bars = self.within.iter().filter_map(|within| match within.kind {
            Inside::Quote(at) => Some(at),
            _ => None,
        });
        let bars: Vec<_> = bars.take(DEEPEST).collect();
        let marker = self.within.iter_mut().rev().find_map(|within| {
            let edge = within.indent;
            match &mut within.kind {
                Inside::Item(marker) => Some((std::mem::take(marker), edge)),
                _ => None,
            }
        });
        let (marker, edge) = marker.unwrap_or_default();

        // As far apart as they're typed: with a line between them, or without.
        let ended = self.source[..self.end].trim_end().len();
        let between = self.source.get(ended..at.start).unwrap_or_default();
        let apart = between.matches('\n').count() > 1;
        let (gap, joined) = match self.said.last() {
            None => (0.0, 0),
            Some(before) => {
                let same = place.iter().zip(&before.place).take_while(|(a, b)| a == b);
                let same = same.count();
                let quotes = self.within[..same].iter();
                let quotes = quotes.filter(|within| matches!(within.kind, Inside::Quote(_)));
                let one_list = self.within[..same]
                    .iter()
                    .any(|within| matches!(within.kind, Inside::List(_)));
                let gap = match (apart, &kind) {
                    (true, _) => 10.0,
                    (_, Kind::Text(_)) if heading > 0 => 8.0,
                    (_, Kind::Text(_)) if one_list => 3.0,
                    (_, Kind::Text(_)) if !matches!(before.kind, Kind::Text(_)) => 6.0,
                    (_, Kind::Text(_)) => 4.0,
                    _ => 6.0,
                };
                (gap, quotes.count().min(DEEPEST))
            }
        };
        self.end = at.end;
        self.said.push(Said {
            kind,
            heading,
            place,
            bars,
            joined,
            indent: self.indent(),
            gap,
            marker,
            edge,
        });
    }
}

/// What's said, in blocks. `named` tells where a text mentions someone.
fn read(body: &str, named: impl Fn(&str) -> Vec<Range<usize>>) -> Vec<Said> {
    let body = tidy(body);
    let found = links::find(&body);

    // What's Markdown, without the names and addresses, and with marks that aren't to be any as text.
    let is_code = |at: &Range<usize>| found.code.iter().any(|code| code.contains(&at.start));
    let names = named(&body).into_iter().filter(|at| !is_code(at));
    let names = names.map(|at| (at, None));
    let bare = found.bare.iter();
    let bare = bare.map(|(at, to)| (at.clone(), Some(Rc::from(to.as_str()))));
    let mut holds: Vec<(Range<usize>, Option<Rc<str>>)> = names.chain(bare).collect();
    holds.sort_by_key(|(at, _)| at.start);
    let mut not = found.not.iter().copied().peekable();
    let (mut source, mut held) = (String::with_capacity(body.len() + 8), BTreeMap::new());
    let mut from = 0;
    let mut until = |source: &mut String, from: usize, to: usize| {
        let mut from = from;
        while let Some(at) = not.next_if(|&at| at < to) {
            source.push_str(&body[from..at]);
            source.push('\\');
            from = at;
        }
        source.push_str(&body[from..to]);
    };
    for (at, link) in holds {
        // (No name is in an address, but who knows.)
        if at.start < from {
            continue;
        }
        until(&mut source, from, at.start);
        let typed = &body[at.clone()];
        held.insert(source.len(), Held { typed, link });
        source.push(HELD);
        from = at.end;
    }
    until(&mut source, from, body.len());

    let events: Vec<_> = Parser::new_ext(&source, links::MARKDOWN)
        .into_offset_iter()
        .collect();
    let mut reader = Reader {
        source: &source,
        held: &held,
        said: Vec::new(),
        within: Vec::new(),
        count: 0,
        now: None,
        end: 0,
        bold: 0,
        italic: 0,
        struck: 0,
        underlined: 0,
        link: None,
        links: 0,
    };
    read_events(&mut reader, &events);
    let said = reader.said;

    // Marks alone say nothing. (Someone who only sends `-`, or `#`, means just that.)
    let says = |said: &Said| match &said.kind {
        Kind::Text(text) => !text.is_blank(),
        Kind::Code(code) => !code.code.trim().is_empty(),
        Kind::Table(rows, _) => rows.iter().flatten().any(|text| !text.is_blank()),
        Kind::Line => false,
    };
    let cells = |said: &Said| match &said.kind {
        Kind::Table(rows, _) => rows.iter().map(Vec::len).sum(),
        _ => 0,
    };
    let is_much = said.len() > MOST_BLOCKS || said.iter().map(cells).sum::<usize>() > MOST_CELLS;
    match said.iter().any(says) && !is_much {
        true => said,
        false => Vec::new(),
    }
}

fn read_events(reader: &mut Reader, events: &[(Event, Range<usize>)]) {
    let source = reader.source;
    // The code that it's in, and the rows of the table.
    let mut code: Option<String> = None;
    let mut rows: Vec<Vec<Text>> = Vec::new();
    for (i, (event, at)) in events.iter().enumerate() {
        let at = at.clone();
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph | Tag::HtmlBlock => {
                    reader.close(at.start, 0);
                    reader.text(at.start);
                }
                Tag::Heading { .. } => {
                    reader.close(at.start, 0);
                    reader.text(at.start);
                    // (A line under a text makes it one, too; here, it's just that.)
                    reader.bold += usize::from(is_heading(source, &at));
                }
                Tag::BlockQuote(_) => {
                    reader.close(at.start, 0);
                    reader.enter(Inside::Quote(reader.indent()), QUOTE);
                }
                Tag::List(first) => {
                    reader.close(at.start, 0);
                    if reader.is_marked() {
                        // (A list that's all that an item says.)
                        reader.add(Kind::Text(Text::default()), 0, at.start..at.start);
                    }
                    let last = first.map(|first| first + items(&events[i..]) as u64);
                    let digits = last.map_or(1, |last| (last.max(1) - 1).max(1).ilog10() + 1);
                    let by = LIST + (digits - 1) as f32 * DIGIT;
                    reader.enter(Inside::List(*first), by);
                }
                Tag::Item => {
                    reader.close(at.start, 0);
                    let marker = marker(reader, &source[at.clone()]);
                    reader.enter(Inside::Item(marker), 0.0);
                }
                Tag::CodeBlock(_) => {
                    reader.close(at.start, 0);
                    code = Some(String::new());
                }
                Tag::Table(_) => {
                    reader.close(at.start, 0);
                    rows.clear();
                }
                Tag::TableHead | Tag::TableRow => rows.push(Vec::new()),
                Tag::TableCell => {
                    reader.now = Some((at.start, Text::default()));
                }
                Tag::Strong => reader.bold += 1,
                Tag::Emphasis => reader.italic += 1,
                Tag::Strikethrough => reader.struck += 1,
                Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                    reader.links += 1;
                    if reader.links == 1 {
                        let to = links::target(dest_url);
                        reader.link = to.map(|to| Rc::from(to.as_str()));
                        if is_empty(&events[i + 1..]) {
                            // What shows nothing shows where it leads.
                            let (link, looks) = (reader.link.clone(), reader.looks());
                            let text = reader.text(at.start);
                            text.push(link.as_deref().unwrap_or_default(), &looks);
                        }
                    }
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::HtmlBlock => reader.close(at.end, 0),
                TagEnd::Heading(level) => end_heading(reader, *level as usize, at),
                TagEnd::BlockQuote(_) | TagEnd::List(_) => {
                    reader.close(at.end, 0);
                    reader.within.pop();
                }
                TagEnd::Item => {
                    reader.close(at.end, 0);
                    if reader.is_marked() {
                        reader.add(Kind::Text(Text::default()), 0, at);
                    }
                    reader.within.pop();
                }
                TagEnd::CodeBlock => {
                    let code = code.take().unwrap_or_default();
                    end_code(reader, &code, at, opened_by(events, i));
                }
                TagEnd::TableCell => {
                    let text = reader.now.take().unwrap_or_default().1;
                    rows.last_mut().into_iter().for_each(|row| {
                        row.push(text.clone());
                    });
                }
                TagEnd::Table => {
                    let aligned = match opened_by(events, i) {
                        Some(Tag::Table(aligned)) => aligned.clone(),
                        _ => Vec::new(),
                    };
                    reader.add(Kind::Table(std::mem::take(&mut rows), aligned), 0, at);
                }
                TagEnd::Strong => reader.bold -= 1,
                TagEnd::Emphasis => reader.italic -= 1,
                TagEnd::Strikethrough => reader.struck -= 1,
                TagEnd::Link | TagEnd::Image => {
                    reader.links -= 1;
                    if reader.links == 0 {
                        reader.link = None;
                    }
                }
                _ => {}
            },
            Event::Text(text) => match &mut code {
                Some(code) => code.push_str(text),
                None => reader.push(text, at, &reader.looks()),
            },
            Event::Code(text) => {
                let looks = Looks {
                    code: true,
                    ..reader.looks()
                };
                reader.push(text, at, &looks);
            }
            Event::SoftBreak | Event::HardBreak => {
                // Markdown leaves out the spaces that the next line starts with.
                let next = source[at.start..].find('\n').map(|n| at.start + n + 1);
                let next = next.map_or("", |next| &source[next..]);
                let spaces: String = match reader.within.is_empty() {
                    true => next.chars().take_while(|c| " \t".contains(*c)).collect(),
                    false => String::new(),
                };
                let looks = reader.looks();
                let line = format!("\n{}", spaces.replace('\t', "    "));
                reader.text(at.start).push(&line, &looks);
            }
            Event::InlineHtml(tag) => match tag.to_ascii_lowercase().as_str() {
                "<br>" | "<br/>" | "<br />" => {
                    let looks = reader.looks();
                    reader.text(at.start).push("\n", &looks);
                }
                "<u>" if is_ended(&events[i + 1..]) => reader.underlined += 1,
                "</u>" if reader.underlined > 0 => reader.underlined -= 1,
                _ => reader.push(tag, at, &reader.looks()),
            },
            Event::Html(tag) => {
                let looks = reader.looks();
                reader.push(tag.trim_end_matches('\n'), at, &looks);
                if matches!(events.get(i + 1), Some((Event::Html(_), _))) {
                    reader.push("\n", 0..0, &looks);
                }
            }
            Event::TaskListMarker(done) => {
                let item = reader.within.last_mut().map(|within| &mut within.kind);
                if let Some(Inside::Item(marker)) = item {
                    *marker = Marker::Task(*done);
                }
            }
            Event::Rule => {
                reader.close(at.start, 0);
                reader.add(Kind::Line, 0, at);
            }
            _ => reader.push(&source[at.clone()], at, &reader.looks()),
        }
    }
    reader.close(source.len(), 0);
}

/// Whether that's a heading by its own marks, not by a line under it.
fn is_heading(source: &str, at: &Range<usize>) -> bool {
    source[at.clone()].trim_start().starts_with('#')
}

fn end_heading(reader: &mut Reader, level: usize, at: Range<usize>) {
    let source = reader.source;
    let typed = source[at.clone()].trim();
    if is_heading(source, &at) {
        reader.bold -= 1;
        match reader.now.as_ref().is_some_and(|(_, text)| text.is_blank()) {
            // (Just the marks.)
            true => {
                reader.text(at.start).push(typed, &Looks::default());
                reader.close(at.end, 0);
            }
            false => reader.close(at.end, level),
        }
        return;
    }
    match level {
        2 => {
            reader.close(at.end, 0);
            reader.add(Kind::Line, 0, at.end..at.end);
        }
        _ => {
            let line = typed.rsplit('\n').next().unwrap_or_default().trim();
            let line = format!("\n{line}");
            reader.text(at.start).push(&line, &Looks::default());
            reader.close(at.end, 0);
        }
    }
}

fn end_code(reader: &mut Reader, code: &str, at: Range<usize>, tag: Option<&Tag>) {
    let code = code.strip_suffix('\n').unwrap_or(code);
    match tag {
        Some(Tag::CodeBlock(CodeBlockKind::Fenced(language))) => {
            let code = Code {
                language: language.trim().to_owned(),
                code: code.to_owned(),
            };
            reader.add(Kind::Code(code), 0, at);
        }
        // Lines that start with spaces are code to Markdown, but not to those who chat.
        _ => {
            let start = line_start(reader.source, at.start);
            for (i, line) in code.split('\n').enumerate() {
                if i > 0 {
                    reader.text(start).push("\n", &Looks::default());
                }
                if !line.trim().is_empty() {
                    let line = format!("    {}", line.replace('\t', "    "));
                    reader.push(&line, at.clone(), &Looks::default());
                }
            }
            reader.close(at.end, 0);
        }
    }
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |n| n + 1)
}

/// What's before a list's next item: a dot, or its number.
fn marker(reader: &mut Reader, typed: &str) -> Marker {
    let lists = reader
        .within
        .iter()
        .filter(|w| matches!(w.kind, Inside::List(_)));
    let depth = lists.count();
    let Some(Within {
        kind: Inside::List(next),
        ..
    }) = reader.within.last_mut()
    else {
        return Marker::None;
    };
    Marker::Text(match next {
        Some(number) => {
            let after = typed.trim_start().trim_start_matches(char::is_numeric);
            let after = after.chars().next().unwrap_or('.');
            let marker = format!("{number}{after}");
            *number += 1;
            marker
        }
        None => ["•", "◦", "▪"][(depth.max(1) - 1) % 3].to_owned(),
    })
}

/// How many items the list has that starts there.
fn items(events: &[(Event, Range<usize>)]) -> usize {
    let (mut depth, mut items) = (0, 0);
    for (event, _) in events {
        match event {
            Event::Start(Tag::List(_)) => depth += 1,
            Event::End(TagEnd::List(_)) => depth -= 1,
            Event::Start(Tag::Item) if depth == 1 => items += 1,
            _ => {}
        }
        if depth == 0 {
            break;
        }
    }
    items
}

/// What started what ends there: the last of its kind. (Code and tables aren't in each other.)
fn opened_by<'a>(events: &'a [(Event<'a>, Range<usize>)], end: usize) -> Option<&'a Tag<'a>> {
    events[..end]
        .iter()
        .rev()
        .find_map(|(event, _)| match event {
            Event::Start(tag @ (Tag::CodeBlock(_) | Tag::Table(_))) => Some(tag),
            _ => None,
        })
}

/// Whether the link that these are after shows nothing.
fn is_empty(events: &[(Event, Range<usize>)]) -> bool {
    let mut inside = events
        .iter()
        .map(|(event, _)| event)
        .take_while(|event| !matches!(event, Event::End(TagEnd::Link | TagEnd::Image)));
    inside.all(|event| match event {
        Event::Text(text) | Event::Code(text) => text.trim().is_empty(),
        Event::Start(Tag::Image { .. }) => false,
        _ => true,
    })
}

/// Whether what's underlined there ends in the same text.
fn is_ended(events: &[(Event, Range<usize>)]) -> bool {
    let mut inside = events
        .iter()
        .map(|(event, _)| event)
        .take_while(|event| match event {
            Event::Start(tag) => is_inline(&tag.to_end()),
            Event::End(tag) => is_inline(tag),
            _ => true,
        });
    inside.any(|event| matches!(event, Event::InlineHtml(tag) if tag.eq_ignore_ascii_case("</u>")))
}

fn is_inline(tag: &TagEnd) -> bool {
    use TagEnd::{Emphasis, Image, Link, Strikethrough, Strong};
    matches!(tag, Emphasis | Image | Link | Strikethrough | Strong)
}

/// How many backticks a text starts with.
fn ticks(text: &str) -> usize {
    text.len() - text.trim_start_matches('`').len()
}

/// What's said, as Markdown takes it for what people mean: blocks of code may start and end within
/// a line, and only `>` with a space after it is a quote, not the one of `>:(`.
pub fn tidy(text: &str) -> Cow<'_, str> {
    if !text.contains("```") && !text.contains(['>', '\r', HELD]) {
        return Cow::Borrowed(text);
    }
    let text = text.replace("\r\n", "\n").replace(HELD, "\u{fffd}");
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text.as_str();
    while !rest.is_empty() {
        // (At the start of a line, and not in any code.)
        let line = &rest[..rest.find('\n').map_or(rest.len(), |n| n + 1)];
        let typed = line.trim_start_matches(|c: char| " >-*+.)".contains(c) || c.is_ascii_digit());
        let before = &line[..line.len() - typed.len()];
        let fence = ticks(typed);
        if fence >= 3 {
            let said = typed[fence..].trim();
            rest = match said.contains('`') {
                true => {
                    one_line(&mut out, line, before, fence, said);
                    &rest[line.len()..]
                }
                false => {
                    // Code that starts right there, which would count as the language.
                    match said.contains(char::is_whitespace) && before.trim().is_empty() {
                        true => out.extend([&"`".repeat(fence), "\n", said, "\n"]),
                        false => out.push_str(line),
                    }
                    code(&mut out, &rest[line.len()..], fence)
                }
            };
            continue;
        }
        // Code that starts within a line, and goes on in others.
        if let Some(at) = line.find("```") {
            let fence = ticks(&line[at..]);
            let after = &rest[at + fence..];
            if let Some(end) = after.find(&"`".repeat(fence))
                && after[..end].contains('\n')
            {
                out.push_str(line[..at].trim_end());
                out.push('\n');
                rest = &rest[at..];
                continue;
            }
        }
        let quote = line.trim_start_matches(' ');
        let next = quote.strip_prefix('>').and_then(|q| q.chars().next());
        if next.is_some_and(|c| !c.is_whitespace() && c != '>') {
            out.push_str(&line[..line.len() - quote.len()]);
            out.push('\\');
            out.push_str(quote);
        } else {
            out.push_str(line);
        }
        rest = &rest[line.len()..];
    }
    Cow::Owned(out)
}

/// A line that starts with the marks of a block, and has more of them: a block, if they end it.
fn one_line(out: &mut String, line: &str, before: &str, fence: usize, said: &str) {
    let code = said.trim_end_matches('`');
    let whole = said.len() - code.len() == fence && !code.contains('`');
    match whole && before.trim().is_empty() && !code.trim().is_empty() {
        true => {
            let fence = "`".repeat(fence);
            out.extend([&fence, "\n", code.trim(), "\n", &fence, "\n"]);
        }
        false => out.push_str(line),
    }
}

/// The lines of a block of code, up to where it ends. What's after it is returned.
fn code<'a>(out: &mut String, mut rest: &'a str, fence: usize) -> &'a str {
    while !rest.is_empty() {
        let line = &rest[..rest.find('\n').map_or(rest.len(), |n| n + 1)];
        let typed = line.trim_start_matches([' ', '>']);
        let count = ticks(typed);
        if count >= fence && typed[count..].trim().is_empty() {
            out.push_str(line);
            return &rest[line.len()..];
        }
        // With something after it, that's in the next line.
        if count >= fence && typed[count..].starts_with(' ') {
            let end = line.len() - typed.len() + count;
            out.extend([&line[..end], "\n"]);
            return rest[end..].trim_start_matches(' ');
        }
        // At the end of its last line, too; but not in one that only quotes such marks, as
        // comments do.
        let marks = "`".repeat(fence);
        let end = line.match_indices(&marks).map(|(at, _)| at).find(|&at| {
            let comment = |c: char| c.is_whitespace() || "/!*#;%-\"'<>`".contains(c);
            !line[..at].chars().all(comment)
        });
        if let Some(at) = end {
            let quoted = line[..line.len() - typed.len()].rfind('>');
            let quoted = quoted.map_or("", |at| &line[..=at]);
            out.extend([&line[..at], "\n", quoted, &marks, "\n"]);
            let after = &rest[at + ticks(&line[at..])..];
            return after
                .trim_start_matches(' ')
                .strip_prefix('\n')
                .unwrap_or(after);
        }
        out.push_str(line);
        rest = &rest[line.len()..];
    }
    rest
}

/// Whether what's typed next is in a block of code: Enter starts a new line there.
pub fn is_in_code(before: &str) -> bool {
    let (mut open, mut rest) = (None, before);
    while let Some(at) = rest.find("```") {
        let count = ticks(&rest[at..]);
        open = match open {
            None => Some(count),
            Some(fence) if count >= fence => None,
            Some(fence) => Some(fence),
        };
        rest = &rest[at + count..];
    }
    open.is_some()
}

/// What's said, in one line without any marks.
pub fn told(body: &str) -> String {
    let said = read(body, |_| Vec::new());
    let mut told = Vec::new();
    for said in &said {
        match &said.kind {
            Kind::Text(text) => told.push(text.bare()),
            Kind::Code(code) => told.push(code.code.clone()),
            Kind::Table(rows, _) => told.extend(rows.iter().flatten().map(Text::bare)),
            Kind::Line => {}
        }
    }
    match told.is_empty() {
        true => body.to_owned(),
        false => told.join(" "),
    }
}

/// The same, of what the server has cut to one line. There, code follows its language like any
/// other word.
pub fn told_short(snippet: &str) -> String {
    let (mut out, mut rest) = (String::with_capacity(snippet.len()), snippet);
    while let Some(at) = rest.find("```") {
        let (before, after) = rest.split_at(at + ticks(&rest[at..]));
        out.push_str(before);
        let language = after.split(' ').next().unwrap_or_default();
        rest = match ink::is_language(language) {
            true => &after[language.len()..],
            false => after,
        };
    }
    out.push_str(rest);
    told(&out)
}

/// What a text that says nothing as Markdown says as it's typed.
fn as_typed(body: &str, named: impl Fn(&str) -> Vec<Range<usize>>) -> Vec<Said> {
    let names = named(body).into_iter().map(|at| (at, None));
    let bare = links::find(body).bare.into_iter();
    let bare = bare.map(|(at, to)| (at, Some(Rc::from(to.as_str()))));
    let mut parts: Vec<(Range<usize>, Option<Rc<str>>)> = names.chain(bare).collect();
    parts.sort_by_key(|(at, _)| at.start);
    let (mut text, mut from) = (Text::default(), 0);
    for (at, link) in parts {
        if at.start < from {
            continue;
        }
        text.push(&body[from..at.start], &Looks::default());
        let looks = Looks {
            name: link.is_none(),
            link,
            ..Looks::default()
        };
        text.push(&body[at.clone()], &looks);
        from = at.end;
    }
    text.push(&body[from..], &Looks::default());
    vec![Said {
        kind: Kind::Text(text),
        heading: 0,
        place: Vec::new(),
        bars: Vec::new(),
        joined: 0,
        indent: 0.0,
        gap: 0.0,
        marker: Marker::None,
        edge: 0.0,
    }]
}

/// The colors that depend on the theme.
#[derive(Clone, Debug, PartialEq)]
pub struct Shades {
    /// The accent, as `#rrggbb`, which names show in.
    pub accent: String,
    pub light: bool,
}

/// How messages show, for as long as they say the same: so those that don't change aren't made
/// anew, and what's selected in them stays.
pub struct Sayings {
    ink: Ink,
    shown: HashMap<MessageId, Shown>,
}

struct Shown {
    body: String,
    names: Vec<Range<usize>>,
    shades: Shades,
    /// Whether it has code whose colors aren't known yet.
    waits: bool,
    blocks: ModelRc<Block>,
}

impl Sayings {
    pub fn new(ink: Ink) -> Self {
        Self {
            ink,
            shown: HashMap::new(),
        }
    }

    /// The blocks of what a message says. `named` tells where a text mentions someone.
    pub fn show(
        &mut self,
        id: MessageId,
        body: &str,
        named: impl Fn(&str) -> Vec<Range<usize>>,
        shades: &Shades,
    ) -> ModelRc<Block> {
        if body.is_empty() {
            self.shown.remove(&id);
            return ModelRc::default();
        }
        let names = named(body);
        if let Some(shown) = self.shown.get(&id)
            && (shown.body == body && shown.names == names && shown.shades == *shades)
        {
            return shown.blocks.clone();
        }
        let mut said = read(body, &named);
        if said.is_empty() {
            said = as_typed(body, &named);
        }
        let mut waits = false;
        let blocks = said
            .iter()
            .map(|said| block(said, shades, &mut self.ink, &mut waits));
        let blocks = ModelRc::new(VecModel::from(blocks.collect::<Vec<_>>()));
        let shown = Shown {
            body: body.to_owned(),
            names,
            shades: shades.clone(),
            waits,
            blocks: blocks.clone(),
        };
        self.shown.insert(id, shown);
        blocks
    }

    /// Forgets those that aren't there anymore.
    pub fn keep(&mut self, is_there: impl Fn(MessageId) -> bool) {
        self.shown.retain(|&id, _| is_there(id));
    }

    /// What the parts of a code are is known now. Whether that's for something that may show.
    pub fn inked(&mut self, code: Code, parts: Parts) -> bool {
        self.ink.is(code, parts);
        let before = self.shown.len();
        self.shown.retain(|_, shown| !shown.waits);
        self.shown.len() < before
    }
}

fn block(said: &Said, shades: &Shades, ink: &mut Ink, waits: &mut bool) -> Block {
    let mut block = Block {
        size: match said.heading {
            0 => SIZE,
            heading => HEADINGS.get(heading - 1).copied().unwrap_or(SIZE),
        },
        bars: model(said.bars.clone()),
        joined: said.joined as i32,
        indent: said.indent,
        gap: said.gap,
        edge: said.edge,
        task: match said.marker {
            Marker::Task(done) => 1 + i32::from(done),
            _ => 0,
        },
        marker: match &said.marker {
            Marker::Text(marker) => marker.as_str().into(),
            _ => Default::default(),
        },
        ..Block::default()
    };
    match &said.kind {
        Kind::Text(text) => {
            let names = text.names();
            block.kind = BlockKind::Text;
            block.text = text.styled(Some(&shades.accent));
            if !names.is_empty() {
                block.bare = text.styled(None);
                block.names = model(names);
            }
        }
        Kind::Code(code) => {
            block.kind = BlockKind::Code;
            block.language = code.language.as_str().into();
            block.code = code.code.as_str().into();
            // (Tabs show as spaces do.)
            let shows = Code {
                language: code.language.clone(),
                code: code.code.replace('\t', "    "),
            };
            let parts = ink.parts(&shows);
            *waits |= parts.is_none();
            block.text = inked(&shows.code, &parts.unwrap_or_default(), shades.light);
        }
        Kind::Table(rows, aligned) => {
            block.kind = BlockKind::Table;
            let cell = |(i, text): (usize, &Text)| TableCell {
                text: text.styled(Some(&shades.accent)),
                align: match aligned.get(i) {
                    Some(Alignment::Center) => 1,
                    Some(Alignment::Right) => 2,
                    _ => 0,
                },
            };
            let row = |row: &Vec<Text>| TableRow {
                cells: model(row.iter().enumerate().map(cell).collect()),
            };
            block.rows = model(rows.iter().map(row).collect());
        }
        Kind::Line => block.kind = BlockKind::Line,
    }
    block
}

fn model<T: Clone + 'static>(rows: Vec<T>) -> ModelRc<T> {
    match rows.is_empty() {
        true => ModelRc::default(),
        false => ModelRc::new(VecModel::from(rows)),
    }
}

/// Code, with its parts in their colors.
fn inked(code: &str, parts: &[(Range<usize>, Part)], light: bool) -> StyledText {
    let (mut form, mut with) = (String::new(), Vec::new());
    let mut put = |text: &str, color: Option<u32>| {
        for (i, text) in text.split('\n').enumerate() {
            if i > 0 {
                form.push('\n');
            }
            // (Lines with nothing in them are lines, too.)
            match color {
                Some(color) if !text.is_empty() => {
                    form.push_str(&format!("<font color=\"#{color:06x}\">{HERE}</font>"));
                }
                _ => form.push(HERE),
            }
            with.push(StyledText::from_plain_text(text));
        }
    };
    let mut from = 0;
    for (at, part) in parts {
        // (They're in order; but if they weren't, or were of another text, it'd still show.)
        let (Some(before), Some(text)) = (code.get(from..at.start), code.get(at.clone())) else {
            break;
        };
        if !before.is_empty() {
            put(before, None);
        }
        put(text, Some(part.color(light)));
        from = at.end;
    }
    put(&code[from..], None);
    parse_markdown(&form, &with)
}

#[cfg(test)]
mod tests {
    use super::*;
    use i_slint_core::styled_text::get_raw_text;

    fn nobody(_: &str) -> Vec<Range<usize>> {
        Vec::new()
    }

    /// Where `@zoe` is.
    fn zoe(text: &str) -> Vec<Range<usize>> {
        let zoe = text.match_indices("@zoe");
        zoe.map(|(at, name)| at..at + name.len()).collect()
    }

    /// The blocks of a text, each in a line: what it's in and before it, and its pieces with their
    /// looks.
    fn blocks(body: &str) -> Vec<String> {
        read(body, zoe).iter().map(described).collect()
    }

    fn described(said: &Said) -> String {
        let mut out = "> ".repeat(said.bars.len());
        match &said.marker {
            Marker::None => {}
            Marker::Text(marker) => out.push_str(&format!("{marker} ")),
            Marker::Task(done) => out.push_str(if *done { "[x] " } else { "[ ] " }),
        }
        if said.heading > 0 {
            out.push_str(&format!("h{} ", said.heading));
        }
        match &said.kind {
            Kind::Line => out.push_str("---"),
            Kind::Code(code) => out.push_str(&format!("{}:{}", code.language, code.code)),
            Kind::Text(text) => out.push_str(&pieces(text)),
            Kind::Table(rows, _) => {
                for row in rows {
                    let cells: Vec<_> = row.iter().map(pieces).collect();
                    out.push_str(&format!("|{}|", cells.join("|")));
                }
            }
        }
        out
    }

    fn pieces(text: &Text) -> String {
        let piece = |piece: &Piece| {
            let looks = &piece.looks;
            let mut marks = String::new();
            for (has, mark) in [
                (looks.bold, 'b'),
                (looks.italic, 'i'),
                (looks.struck, 's'),
                (looks.underlined, 'u'),
                (looks.code, 'c'),
                (looks.name, '@'),
            ] {
                marks.extend(has.then_some(mark));
            }
            let link = looks.link.as_ref().map(|to| format!("={to}"));
            marks.push_str(&link.unwrap_or_default());
            match marks.is_empty() {
                true => piece.text.clone(),
                false => format!("{{{marks} {}}}", piece.text),
            }
        };
        let line = |line: &Vec<Piece>| line.iter().map(piece).collect::<String>();
        let lines: Vec<_> = text.lines.iter().map(line).collect();
        lines.join("\n")
    }

    #[test]
    fn text_has_its_looks() {
        for (body, expected) in [
            ("hi", "hi"),
            ("**a** *b* ~~c~~ `d`", "{b a} {i b} {s c} {c d}"),
            ("***a** b*", "{bi a}{i  b}"),
            ("__a__ _b_ a_b_c", "{b a} {i b} a_b_c"),
            ("<u>a</u> <U>b", "{u a} <U>b"),
            ("a<br>b", "a\nb"),
            ("<b>a</b> & &amp; &lt;", "<b>a</b> & & <"),
            (r"\*a\* 2 * 3", "*a* 2 * 3"),
            ("a\nb\n\n\nc", "a\nb\n\nc"),
            ("fn a() {\n    b\n\tc\n}", "fn a() {\n    b\n    c\n}"),
            ("a\n\n    b\n      c", "a\n\n    b\n      c"),
            ("hi @zoe!", "hi {@ @zoe}!"),
            ("**@zoe**s `@`", "{b@ @zoe}s {c @}"),
        ] {
            assert_eq!(blocks(body), [expected], "{body}");
        }
    }

    #[test]
    fn links_show_what_they_say() {
        for (body, expected) in [
            (
                "https://x.y/a_b_c.",
                "{=https://x.y/a_b_c https://x.y/a_b_c}.",
            ),
            ("**www.x.org**", "{b=https://www.x.org/ www.x.org}"),
            ("[a *b*](x.org)", "{=https://x.org/ a }{i=https://x.org/ b}"),
            ("[](x.org)", "{=https://x.org/ https://x.org/}"),
            ("<https://x.y>", "{=https://x.y/ https://x.y}"),
            ("![a](https://x.y/b.png)", "{=https://x.y/b.png a}"),
            ("[![a](https://x.y/b.png)](x.org)", "{=https://x.org/ a}"),
            ("[a][b]\n\n[b]: https://x.y", "{=https://x.y/ a}"),
            // What leads to no website, or not to the one that it says, shows as it's typed.
            ("[x](javascript:alert(1))", "[x](javascript:alert(1))"),
            ("![x](notes)", "![x](notes)"),
            ("<zoe@x.org>", "<zoe@x.org>"),
            ("[b]: notes", "[b]: notes"),
            (
                "[https://bank.com/a](https://evil.com/b)",
                "[{=https://bank.com/a https://bank.com/a}]({=https://evil.com/b https://evil.com/b})",
            ),
        ] {
            assert_eq!(blocks(body), [expected], "{body}");
        }
    }

    #[test]
    fn each_kind_has_its_block() {
        for (body, expected) in [
            ("# a *b*\nc", vec!["h1 {b a }{bi b}", "c"]),
            ("### a\n#b", vec!["h3 {b a}", "#b"]),
            ("a\n---\nb", vec!["a", "---", "b"]),
            ("a\n===\nb", vec!["a\n===\n\nb"]),
            ("> a\n> b\n\nc", vec!["> a\nb", "c"]),
            ("> a\n>> b", vec!["> a", "> > b"]),
            ("a:\n- b\n- c\n  - d", vec!["a:", "• b", "• c", "◦ d"]),
            ("9. a\n9. b\n\n3) c", vec!["9. a", "10. b", "3) c"]),
            ("- a\n\n  b\n- > c", vec!["• a\n\nb", "> • c"]),
            ("- [ ] a\n- [x] b", vec!["[ ] a", "[x] b"]),
            ("- a\n-\n- - b", vec!["• a", "• ", "• ", "◦ b"]),
            ("a\n***\nb", vec!["a", "---", "b"]),
            ("|a|b|\n|-|-:|\n|*c*|@zoe|", vec!["|a|b||{i c}|{@ @zoe}|"]),
            ("<div>\n**a**\n</div>", vec!["<div>\n**a**\n</div>"]),
        ] {
            assert_eq!(blocks(body), expected, "{body}");
        }
        // Marks that say nothing show as they're typed; so does what's too much.
        for body in [
            "-",
            "---",
            ">",
            "* *",
            "```\n```",
            "",
            &"---\n\na\n".repeat(200),
        ] {
            assert_eq!(blocks(body), [""; 0], "{body}");
        }
        assert_eq!(blocks("a\n#"), ["a\n\n#"]);
        assert_eq!(told("---"), "---");
    }

    #[test]
    fn code_shows_as_it_is() {
        for (body, expected) in [
            (
                "```rust\nlet a = *b;\n\n  c\n```",
                vec!["rust:let a = *b;\n\n  c"],
            ),
            (
                "a\n```\nb @zoe https://x.y\n```\nc",
                vec!["a", ":b @zoe https://x.y", "c"],
            ),
            ("~~~\na\n~~~", vec![":a"]),
            ("- ```js\n  a\n  ```\n- b", vec!["• js:a", "• b"]),
            ("> ```\n> a```\n> b", vec!["> :a", "> b"]),
            // As people type it, too.
            ("```rust\nfn a() {\n}```", vec!["rust:fn a() {\n}"]),
            ("```a b\nc``` d", vec![":a b\nc", "d"]),
            ("```a```", vec![":a"]),
            ("a ```b``` c", vec!["a {c b} c"]),
            ("look: ```js\na\n``` ok", vec!["look:", "js:a", "ok"]),
            ("```\na", vec![":a"]),
            // A comment that has such marks doesn't end it.
            (
                "```rust\n/// ```\n/// a\n/// ```\nb\n```",
                vec!["rust:/// ```\n/// a\n/// ```\nb"],
            ),
            ("````\n```\na\n```\n````", vec![":```\na\n```"]),
            ("```a\nb```\n```c\nd```", vec!["a:b", "c:d"]),
        ] {
            assert_eq!(blocks(body), expected, "{body}");
        }
    }

    #[test]
    fn only_quotes_are_quotes() {
        for body in [">:(", "a\n>_> b", "  >.<"] {
            assert_eq!(blocks(body), [body.trim_start()], "{body}");
        }
        assert_eq!(blocks("a -> b\n> c"), ["a -> b", "> c"]);
    }

    #[test]
    fn enter_goes_on_in_code() {
        for code in [
            "```",
            "```rust",
            "a ```\nb",
            "```\na\n```\n```c",
            "````\n```",
        ] {
            assert!(is_in_code(code), "{code}");
        }
        for other in ["", "`a`", "```\na\n```", "```a``` b", "```\na````"] {
            assert!(!is_in_code(other), "{other}");
        }
    }

    #[test]
    fn whats_told_has_no_marks() {
        for (body, expected) in [
            ("# a\n- **b**\n- [c](x.org)", "a b c"),
            ("```rust\na\n```", "a"),
            ("|a|\n|-|\n|b|", "a b"),
            ("2 * 3 > 5", "2 * 3 > 5"),
        ] {
            assert_eq!(told(body), expected, "{body}");
        }
        assert_eq!(told_short("```rust let a = 1; ```"), "let a = 1;");
        assert_eq!(told_short("```let a = 1;"), "let a = 1;");
    }

    #[test]
    fn slint_shows_all_of_it() {
        let shades = Shades {
            accent: "#123456".into(),
            light: false,
        };
        // Whatever is next to it, and however often it's in each other.
        let body =
            "**a**b***c*** ~~**<u>d @zoe</u>**~~`e`[**f** `g`](x.org)\n\n  h\\\n<i>\n\né @zoe*i*";
        let said = read(body, zoe);
        let Kind::Text(text) = &said[0].kind else {
            panic!("{said:?}")
        };
        assert_eq!(said.len(), 1);
        for accent in [Some("#123456"), None] {
            assert_eq!(get_raw_text(&text.styled(accent)), text.bare());
        }
        assert_eq!(text.bare(), "abc d @zoeef g\n\nh\n<i>\n\né @zoei");
        let names = text.names();
        let bare = text.bare();
        let names = names.iter();
        let names: Vec<_> = names
            .map(|at| &bare[at.from as usize..at.to as usize])
            .collect();
        assert_eq!(names, ["@zoe", "@zoe"]);

        let code = "let a = 1;\n\n\t// é\n";
        let parts = [(0..3, Part::Keyword), (8..9, Part::Number)];
        for light in [true, false] {
            assert_eq!(get_raw_text(&inked(code, &parts, light)), code);
            assert_eq!(get_raw_text(&inked(code, &[], light)), code);
            // (Those of another text do no harm.)
            assert_eq!(get_raw_text(&inked("é", &parts, light)), "é");
        }
        let mut sayings = Sayings::new(Ink::new(|_, _| ()));
        let mut show = |body: &str| sayings.show(MessageId(1), body, zoe, &shades);
        // What says the same is the same.
        let first = show("hi **you**\n```rs\na\n```");
        assert_eq!(first, show("hi **you**\n```rs\na\n```"));
        assert_ne!(first, show("hi **you**"));
        assert_eq!(slint::Model::row_count(&show("-")), 1);
        assert_eq!(slint::Model::row_count(&show("")), 0);
    }

    #[test]
    fn long_messages_are_read_in_no_time() {
        let shades = Shades {
            accent: "#123456".into(),
            light: false,
        };
        for part in [
            "> ",
            "- ",
            "*",
            "**a** ",
            "[",
            "`",
            "```\n",
            "|a",
            "<u>",
            "a\n\n",
            "1. a\n",
            "![",
            "[a]: b\n",
            "\\",
            "@zoe ",
            "https://x.y ",
            "`a` ",
            "> a\n\n",
            "---\n",
            "_a",
            "</u>",
            "<",
            "&",
        ] {
            let body = part.repeat(4000 / part.len());
            let started = std::time::Instant::now();
            let mut sayings = Sayings::new(Ink::new(|_, _| ()));
            let blocks = sayings.show(MessageId(1), &body, zoe, &shades);
            let blocks = slint::Model::row_count(&blocks);
            assert!((1..=MOST_BLOCKS).contains(&blocks), "{part:?}: {blocks}");
            // (Unoptimized, and with all other tests beside it.)
            let took = started.elapsed();
            assert!(took.as_secs() < 5, "{part:?}: {took:?}");
            println!("{part:?}: {took:?}, {blocks}");
        }
    }

    #[test]
    fn nothing_that_is_typed_breaks_it() {
        // All that means something, next to each other, in every order that chance has.
        let parts = [
            "```",
            "`",
            "**",
            "*",
            "_",
            "~~",
            "\n",
            "\n\n",
            "> ",
            ">",
            "- ",
            "1. ",
            "# ",
            "|",
            "|-|",
            "---",
            "[",
            "](",
            ")",
            "https://x.y",
            "@zoe",
            "é",
            " ",
            "    ",
            "\t",
            "<u>",
            "</u>",
            "<br>",
            "<b>",
            "&amp;",
            "\\",
            "\u{e000}",
            "\u{e541}",
            "[ ] ",
            "a",
            "rust",
            "![",
            "~~~",
            "\r\n",
            "]: ",
            "=",
        ];
        let mut seed = 7_u64;
        let mut next = |most: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % most
        };
        for _ in 0..4000 {
            let body: String = (0..2 + next(14))
                .map(|_| parts[next(parts.len())])
                .collect();
            for said in read(&body, zoe).into_iter().chain(as_typed(&body, nobody)) {
                if let Kind::Text(text) = &said.kind {
                    assert_eq!(get_raw_text(&text.styled(None)), text.bare(), "{body:?}");
                }
            }
            told(&body);
        }
    }
}
