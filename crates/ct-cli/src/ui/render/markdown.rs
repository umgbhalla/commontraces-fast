//! Markdown as lines. What the writer wrote is what is shown: line breaks stay, blank lines stay, HTML is only text.

use std::ops::Range;

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::code::{colours, paint};
use super::page::{PROSE, Page};
use super::{Line, Look};
use crate::viewer::text::{Style, Text, lines};

/// A column of a table isn't made narrower than this. When it would have to be, each row is written as a list.
const NARROW: usize = 10;

/// What stands before the rows of a list item or a quote.
struct Before {
    first: Option<Text>,
    rest: Text,
}

#[derive(Default)]
struct Table {
    sides: Vec<Alignment>,
    rows: Vec<Vec<Text>>,
}

struct Draw<'a> {
    page: &'a Page<'a>,
    source: &'a str,
    width: usize,
    out: Vec<Line>,
    before: Vec<Before>,
    /// The next number of each list that is open; None has no numbers.
    lists: Vec<Option<u64>>,
    /// The line that is being written.
    now: Text,
    styles: Vec<Style>,
    /// The texts around the link that is being written, and where that goes.
    links: Vec<(Text, String)>,
    table: Option<Table>,
    /// The language of the code block that is being read, and its text.
    code: Option<(String, String)>,
    /// The writer left a line blank here, inside so many of what is in before.
    blank: Option<usize>,
}

/// The rows of it, none wider than this. most is how many there may be; what comes after is said in a number of lines.
pub fn draw(look: &Look, source: &str, width: usize, most: usize) -> (Vec<Line>, usize) {
    let page = Page::new(look);
    let mut p = Draw {
        page: &page,
        source,
        width,
        out: vec![],
        before: vec![],
        lists: vec![],
        now: Text::new(),
        styles: vec![],
        links: vec![],
        table: None,
        code: None,
        blank: None,
    };
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    for (event, at) in Parser::new_ext(source, options).into_offset_iter() {
        if p.out.len() >= most {
            return (p.out, source[at.start..].lines().count().max(1));
        }
        p.event(event, at);
    }
    p.flush();
    (p.out, 0)
}

impl Draw<'_> {
    fn event(&mut self, event: Event, at: Range<usize>) {
        match event {
            Event::Start(tag) => self.start(tag, at.start),
            Event::End(tag) => self.end(tag),
            Event::Text(s) => match &mut self.code {
                Some((_, code)) => code.push_str(&s),
                None => self.say(Style::PLAIN, &s),
            },
            Event::Code(s) => self.say(Style::CODE, &s),
            Event::SoftBreak | Event::HardBreak if self.table.is_some() || !self.links.is_empty() => {
                self.say(Style::PLAIN, " ");
            }
            Event::SoftBreak | Event::HardBreak => self.row_of_words(),
            Event::Rule => {
                self.block(at.start);
                let n = self.room().min(PROSE);
                self.row(Text::of(Style::DIM, &"─".repeat(n)));
            }
            Event::TaskListMarker(done) => {
                if let Some(b) = self.before.last_mut().filter(|b| b.first.is_some()) {
                    b.first = Some(Text::of(if done { Style::GOOD } else { Style::PLAIN }, tick(done)));
                    b.rest = Text::of(Style::PLAIN, "    ");
                }
            }
            Event::Html(s) | Event::InlineHtml(s) => {
                for (i, l) in s.trim_end_matches('\n').split('\n').enumerate() {
                    if i > 0 {
                        self.row_of_words();
                    }
                    self.say(Style::DIM, l);
                }
                if s.ends_with('\n') {
                    self.row_of_words();
                }
            }
            Event::InlineMath(s) | Event::DisplayMath(s) | Event::FootnoteReference(s) => self.say(Style::CODE, &s),
        }
    }

    fn start(&mut self, tag: Tag, at: usize) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.block(at),
            Tag::Heading { level, .. } => {
                self.block(at);
                // a heading stands apart also when it was written close to what is above it
                if self.before.is_empty() {
                    self.blank = Some(0);
                }
                self.styles.push(match level {
                    HeadingLevel::H1 => Style::BOLD.and(Style::UNDER),
                    HeadingLevel::H2 => Style::BOLD,
                    _ => Style::BOLD.and(Style::ITALIC),
                });
            }
            Tag::BlockQuote(_) => {
                self.block(at);
                let bar = Text::of(Style::DIM, "│ ");
                self.before.push(Before { first: None, rest: bar });
                self.styles.push(Style::DIM);
            }
            Tag::CodeBlock(kind) => {
                self.block(at);
                let what = match &kind {
                    CodeBlockKind::Fenced(s) => s.split([' ', ',', '{', ':']).next().unwrap_or(""),
                    CodeBlockKind::Indented => "",
                };
                self.code = Some((what.into(), String::new()));
            }
            Tag::List(first) => {
                self.block(at);
                self.lists.push(first);
            }
            Tag::Item => {
                self.block(at);
                let deep = self.lists.iter().filter(|l| l.is_none()).count();
                let bullet = if deep % 2 == 1 { "• " } else { "◦ " };
                let mark = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}. ", *n - 1)
                    }
                    _ => bullet.into(),
                };
                let mut first = Text::of(Style::DIM, &mark);
                let rest = Text::of(Style::PLAIN, &" ".repeat(first.width()));
                self.before.push(Before { first: Some(first), rest });
            }
            Tag::Table(sides) => {
                self.block(at);
                self.table = Some(Table { sides, rows: vec![] });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(t) = &mut self.table {
                    t.rows.push(vec![]);
                }
            }
            Tag::Emphasis => self.styles.push(Style::ITALIC),
            Tag::Strong => self.styles.push(Style::BOLD),
            Tag::Strikethrough => self.styles.push(Style::STRUCK),
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.links.push((std::mem::take(&mut self.now), dest_url.into_string()));
            }
            // not turned on, or without a look of their own
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.styles.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.before.pop();
                self.styles.pop();
            }
            TagEnd::CodeBlock => self.code_block(),
            TagEnd::List(_) => {
                self.lists.pop();
            }
            TagEnd::Item => {
                self.flush();
                // nothing in it: its mark is there all the same
                if self.before.last().is_some_and(|b| b.first.is_some()) {
                    self.row(Text::new());
                }
                self.before.pop();
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.now);
                if let Some(row) = self.table.as_mut().and_then(|t| t.rows.last_mut()) {
                    row.push(cell);
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.draw_table(t);
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link => self.link(false),
            TagEnd::Image => self.link(true),
            _ => {}
        }
    }

    fn say(&mut self, style: Style, s: &str) {
        let style = self.styles.iter().fold(Style::PLAIN, |a, b| a.and(*b)).and(style);
        self.now.add(style, s);
    }

    /// The text of a link, and its address when the text doesn't say it. Files are said from the session's folder.
    fn link(&mut self, picture: bool) {
        let Some((around, url)) = self.links.pop() else { return };
        let mut label = std::mem::replace(&mut self.now, around);
        let place = self.page.short(url.strip_prefix("file://").unwrap_or(&url)).into_owned();
        let said = label.as_str().trim();
        if picture {
            self.say(Style::DIM, "[picture] ");
        }
        if said.is_empty() || names(&place, said) && !url.contains("://") {
            self.say(Style::UNDER, &place);
            return;
        }
        let same = said == url || url.strip_prefix("mailto:") == Some(said);
        label.restyle(Style::UNDER);
        self.now.append(&label);
        if !same {
            self.say(Style::DIM, &format!(" ({place})"));
        }
    }

    /// Something new starts here: finish what was before it, and keep the blank line that the writer left.
    fn block(&mut self, at: usize) {
        self.flush();
        let above = self.source[..at].bytes().rev();
        let breaks = above.take_while(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'>')).filter(|b| *b == b'\n');
        if breaks.count() > 1 {
            self.blank.get_or_insert(self.before.len());
        }
    }

    fn room(&self) -> usize {
        let used: usize = self.before.iter().map(|b| b.rest.clone().width()).sum();
        self.width.saturating_sub(used).max(8)
    }

    fn row(&mut self, text: Text) {
        self.line(text.into());
    }

    fn line(&mut self, line: Line) {
        if let Some(deep) = self.blank.take().filter(|_| !self.out.is_empty()) {
            let mut t = Text::new();
            for b in self.before.iter().take(deep) {
                t.append(&b.rest);
            }
            self.out.push(t.into());
        }
        let mut t = Text::new();
        for b in &mut self.before {
            t.append(&b.first.take().unwrap_or_else(|| b.rest.clone()));
        }
        t.append(&line.text);
        self.out.push(Line { text: t, ..line });
    }

    /// The line that was being written, on as many rows as it needs.
    fn row_of_words(&mut self) {
        let text = std::mem::take(&mut self.now);
        for t in text.split(self.room().min(PROSE)) {
            self.row(t);
        }
    }

    fn flush(&mut self) {
        if !self.now.is_empty() {
            self.row_of_words();
        }
    }

    fn code_block(&mut self) {
        let Some((what, code)) = self.code.take() else { return };
        let all: Vec<&str> = lines(code.strip_suffix('\n').unwrap_or(&code)).map(|l| l.0).collect();
        let ink = (!what.is_empty()).then(|| colours(&what, all.iter().map(|l| (' ', *l))));
        let waits = matches!(ink, Some(None));
        for (i, l) in all.iter().enumerate() {
            let runs = ink.as_ref().and_then(Option::as_ref).and_then(|c| c.get(i));
            for t in paint(l, runs, Style::PLAIN, &[], Style::PLAIN).split(self.room() - 2) {
                let mut text = Text::of(Style::PLAIN, "  ");
                text.append(&t);
                self.line(Line { text, waits });
            }
        }
    }

    fn draw_table(&mut self, mut t: Table) {
        let n = t.rows.iter().map(Vec::len).max().unwrap_or(0);
        if n == 0 {
            return;
        }
        t.rows.iter_mut().for_each(|r| r.resize_with(n, Text::new));
        if let Some(head) = t.rows.first_mut() {
            head.iter_mut().for_each(|c| c.restyle(Style::BOLD));
        }
        let mut widths = vec![1; n];
        for row in &mut t.rows {
            for (w, cell) in widths.iter_mut().zip(row) {
                *w = cell.width().max(*w);
            }
        }
        let room = self.room();
        let Some(widths) = fit(widths, room.saturating_sub(2 * (n - 1))) else { return self.as_lists(t.rows) };
        let rule = |c: &str| {
            let each: Vec<String> = widths.iter().map(|w| c.repeat(*w)).collect();
            Text::of(Style::DIM, &each.join("  "))
        };
        let rows: Vec<Vec<Vec<Text>>> =
            t.rows.into_iter().map(|r| r.into_iter().zip(&widths).map(|(c, w)| c.split(*w)).collect()).collect();
        // where cells have more than one row, a line says where the next one starts
        let tall = rows.iter().skip(1).any(|r: &Vec<Vec<Text>>| r.iter().any(|c| c.len() > 1));
        for (i, row) in rows.iter().enumerate() {
            for y in 0..row.iter().map(Vec::len).max().unwrap_or(1) {
                self.row(across(row, y, &widths, &t.sides));
            }
            if i == 0 {
                self.row(rule("─"));
            } else if tall && i + 1 < rows.len() {
                self.row(rule("┄"));
            }
        }
    }

    /// A table that is too wide for columns: each row as a list of what is in it.
    fn as_lists(&mut self, rows: Vec<Vec<Text>>) {
        let mut rows = rows.into_iter();
        let head = rows.next().unwrap_or_default();
        for (i, row) in rows.enumerate() {
            if i > 0 {
                self.blank = Some(self.before.len());
            }
            for (y, (name, cell)) in head.iter().zip(row).enumerate() {
                let mut t = name.clone();
                t.add(Style::DIM, if name.is_empty() { "" } else { ": " }).append(&cell);
                let mark = |s| Text::of(Style::DIM, s);
                self.before.push(Before { first: (y == 0).then(|| mark("• ")), rest: mark("  ") });
                for r in t.split(self.room()) {
                    self.row(r);
                }
                self.before.pop();
            }
        }
        if self.out.is_empty() {
            head.into_iter().for_each(|h| self.row(h));
        }
    }
}

/// Whether a file is called this, with or without the line in it.
fn names(place: &str, said: &str) -> bool {
    place.ends_with(said) || place.split(':').next().is_some_and(|file| file.ends_with(said))
}

pub fn tick(done: bool) -> &'static str {
    if done { "[x] " } else { "[ ] " }
}

/// One row of the screen of one row of a table.
fn across(row: &[Vec<Text>], y: usize, widths: &[usize], sides: &[Alignment]) -> Text {
    let (mut t, mut at) = (Text::new(), 0);
    for (x, (cell, w)) in row.iter().zip(widths).enumerate() {
        if let Some(part) = cell.get(y) {
            let free = w.saturating_sub(part.clone().width());
            let before = match sides.get(x) {
                Some(Alignment::Right) => free,
                Some(Alignment::Center) => free / 2,
                _ => 0,
            };
            t.pad(Style::PLAIN, at + before).append(part);
        }
        at += w + 2;
    }
    t
}

/// Widths that fit, taken from the widest first. None when some would be too narrow to read.
fn fit(widths: Vec<usize>, room: usize) -> Option<Vec<usize>> {
    let all = |most: usize| widths.iter().map(|w| (*w).min(most)).sum::<usize>();
    let widest = widths.iter().copied().max()?;
    if all(widest) <= room {
        return Some(widths);
    }
    let most = (NARROW..widest).rev().find(|m| all(*m) <= room)?;
    let mut spare = room - all(most);
    let mut give = |w: usize| {
        let more = usize::from(w > most && spare > 0);
        spare -= more;
        w.min(most) + more
    };
    Some(widths.iter().map(|w| give(*w)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(source: &str, width: usize) -> Vec<String> {
        let look = Look { width, open: false, folder: "/w", home: "/h", now: 0.0 };
        draw(&look, source, width, 100).0.iter().map(|l| l.text.as_str().trim_end().to_owned()).collect()
    }

    #[test]
    fn a_table_too_wide_for_columns_is_a_list() {
        let table = "| Name | Size | Where | Why |\n|--|--|--|--|\n| a long name | very large | far away | who knows |\n| b | | | |\n";
        let want =
            ["• Name: a long name", "  Size: very large", "  Where: far away", "  Why: who knows", "", "• Name: b"];
        assert_eq!(rows(table, 30)[..6], want);
        assert!(rows(table, 60)[1].starts_with("───"));
    }

    #[test]
    fn nothing_that_was_written_is_lost() {
        assert_eq!(
            rows("a <b>c</b>\n<x>\nd [e](/w/f.rs:3) ![h.png](h.png) [f.rs](/w/f.rs:3)", 60),
            ["a <b>c</b>", "<x>", "d e (f.rs:3) [picture] h.png f.rs:3"]
        );
        assert_eq!(rows("1. a\n\n   b\n2. \n\n> c\n>\n> - d", 60), ["1. a", "", "   b", "2.", "", "│ c", "│", "│ • d"]);
    }
}
