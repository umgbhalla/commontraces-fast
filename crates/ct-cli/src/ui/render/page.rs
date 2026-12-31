//! The lines of one step as they are put together: the first line in its columns, what is under it, and the caps.

use std::borrow::Cow;

use ct_trace::{Body, Status, Step};

use super::numbers::{many, size, took};
use super::{Line, Look};
use crate::viewer::text::{Style, Text, lines};

/// Where what happened starts, after the mark and the verb. What belongs under it starts there too.
pub const WHAT: usize = 12;
/// Where code, diffs and all of an output start: they need the room.
pub const WIDE: usize = 4;
/// The most lines that one step gives.
const MOST: usize = 3000;
/// The right edge isn't further out than this: the eye has to find its way there.
const RIGHT: usize = 140;
/// Prose isn't wider than this.
pub const PROSE: usize = 100;

pub struct Page<'a> {
    pub look: &'a Look<'a>,
    pub width: usize,
    out: Vec<Line>,
    /// Lines there was no place for.
    left: usize,
}

/// Something at the right edge. What matters least gives way first; what must stay is never left out.
pub struct Right {
    text: Text,
    matters: u8,
}

impl Right {
    pub fn is(&self, s: &str) -> bool {
        self.text.as_str() == s
    }

    pub fn is_time(&self) -> bool {
        self.matters == TIME
    }
}

impl From<Text> for Right {
    /// Something that matters nearly as much as what must stay.
    fn from(text: Text) -> Right {
        Right { text, matters: 8 }
    }
}

const TIME: u8 = 6;
pub const MUST: u8 = 9;

pub fn right(style: Style, text: impl AsRef<str>, matters: u8) -> Right {
    Right { text: Text::of(style, text.as_ref()), matters }
}

/// Columns that some things at the right edge take, with the space before each.
pub fn columns(right: &[Right]) -> usize {
    right.iter().map(|r| r.text.clone().width() + 3).sum()
}

impl<'a> Page<'a> {
    pub fn new(look: &'a Look<'a>) -> Page<'a> {
        Page { look, width: look.width.max(24), out: vec![], left: 0 }
    }

    pub fn full(&self) -> bool {
        self.out.len() >= MOST
    }

    /// There are this many more lines that nobody will see here.
    pub fn leave(&mut self, n: usize) {
        self.left += n;
    }

    /// The last line has code without colours.
    pub fn waits(&mut self, waits: bool) {
        if let Some(l) = self.out.last_mut() {
            l.waits |= waits;
        }
    }

    pub fn push(&mut self, line: impl Into<Line>) {
        if self.full() {
            self.left += 1;
        } else {
            self.out.push(line.into());
        }
    }

    pub fn finish(mut self) -> Vec<Line> {
        if self.left > 0 {
            let n = many(self.left, "more line");
            self.out.push(Text::of(Style::DIM, &format!("    … {n}, too many to show here")).into());
        }
        let width = self.look.width;
        for l in &mut self.out {
            if l.text.width() > width {
                l.text = std::mem::take(&mut l.text).cut(width);
            }
        }
        self.out
    }

    /// A text on one row, cut where the place ends.
    pub fn row(&mut self, indent: usize, text: Text) {
        let mut t = Text::of(Style::PLAIN, &" ".repeat(indent));
        t.append(&text.cut(self.width.saturating_sub(indent)));
        self.push(t);
    }

    pub fn note(&mut self, indent: usize, s: &str) {
        self.row(indent, Text::of(Style::DIM, s));
    }

    /// A text on as many rows as it needs.
    pub fn wrapped(&mut self, indent: usize, text: Text) {
        for t in text.split(self.width.saturating_sub(indent)) {
            self.row(indent, t);
        }
    }

    /// A text on as many rows as it needs, no wider than prose should be.
    pub fn prose(&mut self, indent: usize, text: Text) {
        for t in text.split(self.width.min(PROSE + indent).saturating_sub(indent)) {
            self.row(indent, t);
        }
    }

    /// All of a string, line by line.
    pub fn text(&mut self, indent: usize, style: Style, s: &str) {
        let s = s.strip_suffix('\n').unwrap_or(s);
        if s.is_empty() {
            return;
        }
        let mut at = 0;
        for (piece, _) in lines(s) {
            if self.full() {
                self.leave(1 + memchr::memchr_iter(b'\n', &s.as_bytes()[at.min(s.len())..]).count());
                return;
            }
            // where this piece is in s, and what comes after it
            at = piece.as_ptr() as usize - s.as_ptr() as usize + piece.len();
            self.wrapped(indent, Text::of(style, &super::output::clean(piece)));
        }
    }

    /// Say how much is missing in the middle of a body.
    pub fn gap(&mut self, indent: usize, b: &Body) {
        if b.cut > 0 {
            self.note(indent, &missing(b));
        }
    }

    /// The first words of a text, on up to so many rows.
    pub fn first_words(&mut self, indent: usize, style: Style, b: &Body, rows: usize) {
        let mut all = b.head.lines().map(super::output::clean).filter(|l| !l.trim().is_empty());
        for l in all.by_ref().take(rows) {
            self.row(indent, Text::of(style, &l));
        }
        let more = all.count() + b.cut_lines + b.tail.lines().count();
        if more > 0 {
            self.note(indent, &format!("… {}", many(more, "more line")));
        }
    }

    /// Write this before the first line that draw gives, where that line leaves the place for it, else above it.
    pub fn beside(&mut self, before: Text, draw: impl FnOnce(&mut Page<'a>)) {
        let at = self.out.len();
        draw(self);
        let blank = " ".repeat(WHAT);
        match self.out.get_mut(at) {
            Some(l) if l.text.as_str().starts_with(&blank) => {
                let mut t = before;
                t.pad(Style::PLAIN, WHAT).append(&l.text.after(WHAT));
                l.text = t;
            }
            _ => self.out.insert(at, before.into()),
        }
    }

    /// A part of what is known of a step, with a word before it that says what it is.
    pub fn part(&mut self, name: &str, draw: impl FnOnce(&mut Page<'a>)) {
        self.beside(Text::of(Style::DIM, &format!("    {name}")), draw);
    }

    pub fn edge(&self) -> usize {
        self.width.min(RIGHT)
    }

    /// How many columns there are for what happened, after the least important things at the right have gone.
    fn room(&self, wants: usize, right: &mut Vec<Right>) -> usize {
        let all = self.edge() - WHAT;
        let least = wants.min((all * 3 / 5).max(24));
        while all.saturating_sub(columns(right)) < least {
            let last = right.iter().enumerate().filter(|r| r.1.matters < MUST).min_by_key(|r| r.1.matters);
            let Some((i, _)) = last else { break };
            right.remove(i);
        }
        all.saturating_sub(columns(right))
    }

    /// The first line: a mark when something is out of the ordinary, the verb, what happened, what it came to.
    pub fn head(&mut self, step: &Step, verb: (Style, &str), mut what: Text, mut right: Vec<Right>) {
        let room = self.room(what.width(), &mut right);
        let mut t = start(step.status, step.aside, verb);
        t.append(&what.cut(room));
        if !right.is_empty() {
            let at = self.edge() - (columns(&right) - 3);
            t.pad(Style::PLAIN, at);
            for (i, r) in right.iter().enumerate() {
                t.add(Style::PLAIN, if i > 0 { "   " } else { "" }).append(&r.text);
            }
        }
        self.push(t);
    }

    /// A path as short as it can be said here, with its end kept when it doesn't fit beside these.
    pub fn path(&self, path: &str, right: &[Right]) -> String {
        let short = self.short(path);
        let room = (self.edge() - WHAT).saturating_sub(columns(right)).max(24);
        if Text::of(Style::PLAIN, &short).width() <= room {
            return short.into_owned();
        }
        let from = short.char_indices().rev().nth(room - 2).map_or(0, |(i, _)| i);
        let from = short[from..].find('/').map_or(from, |n| from + n);
        format!("…{}", &short[from..])
    }

    /// A path from the session's folder, or from home.
    pub fn short<'p>(&self, path: &'p str) -> Cow<'p, str> {
        let under = |base: &str| {
            let rest = path.strip_prefix(base.trim_end_matches('/')).filter(|_| base.len() > 1)?;
            if rest.is_empty() { Some(rest) } else { rest.strip_prefix('/') }
        };
        match (under(self.look.folder), under(self.look.home)) {
            (Some(""), _) => ".".into(),
            (Some(rest), _) => rest.into(),
            (_, Some("")) => "~".into(),
            (_, Some(rest)) => format!("~/{rest}").into(),
            _ => path.into(),
        }
    }
}

pub fn missing(b: &Body) -> String {
    match b.cut_lines {
        0 => format!("… {} left out here", size(b.cut as u64)),
        n => format!("… {} left out here, {}", many(n, "line"), size(b.cut as u64)),
    }
}

/// The columns before what happened.
pub fn start(status: Status, aside: bool, (style, verb): (Style, &str)) -> Text {
    let (mark, look) = match status {
        Status::Failed => ("✗ ", Style::BAD.and(Style::BOLD)),
        Status::Running => ("▸ ", Style::GOOD.and(Style::BOLD)),
        Status::Interrupted => ("⊘ ", Style::BAD),
        _ if aside => ("¦ ", Style::DIM),
        _ => ("  ", Style::PLAIN),
    };
    let mut t = Text::of(look, mark);
    t.add(if status == Status::Failed { look } else { style }, verb).pad(Style::PLAIN, WHAT);
    t
}

/// What every step can say at the right: how it stands when that isn't well, how long it took, who did it.
pub fn came_to(step: &Step, now: f64) -> Vec<Right> {
    let mut out = vec![];
    if !step.model.is_empty() {
        out.push(right(Style::DIM, &*step.model, 2));
    }
    match step.status {
        Status::Failed => out.push(right(Style::BAD.and(Style::BOLD), "failed", MUST)),
        Status::Interrupted => out.push(right(Style::BAD, "interrupted", MUST)),
        Status::Running => out.push(right(Style::GOOD, "running", MUST)),
        _ => {}
    }
    let since = step.started.filter(|_| step.status == Status::Running).map(|t| now - t);
    if let Some(s) = step.took.or(since).filter(|s| *s >= 1.0) {
        out.push(right(Style::DIM, took(s), TIME));
    }
    out
}
