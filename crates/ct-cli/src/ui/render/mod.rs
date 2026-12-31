//! A step as lines for the screen.
//!
//! The first line says what happened: a mark at the left edge when something is out of the ordinary, a verb, what it
//! was done to, and at the right edge what it came to. Closed, there is only what is needed to follow the session.

pub mod code;
mod diff;
mod json;
mod kinds;
mod markdown;
mod numbers;
mod output;
mod page;

use ct_trace::{Status, Step, Turn, What, Who};

pub use code::turn as colours_turn;
pub use numbers::{commas, many, money, size, tokens, took};

use crate::viewer::text::{Style, Text};

/// How a step is to be drawn.
#[derive(Clone, Copy, Debug)]
pub struct Look<'a> {
    /// How many columns there are.
    pub width: usize,
    /// Opened: all that is known of it is shown. Closed, a step is as short as it can be and still say what happened.
    pub open: bool,
    /// The folder the session ran in. Paths inside it are shown from there.
    pub folder: &'a str,
    pub home: &'a str,
    /// Which steps of the session are written with a time beside them is for the caller to say.
    pub now: f64,
}

/// One line. It never has more columns than were asked for.
#[derive(Clone, Debug, Default)]
pub struct Line {
    pub text: Text,
    /// It has code that has no colours yet. The step is worth drawing again when colours_turn() is another number.
    pub waits: bool,
}

impl From<Text> for Line {
    fn from(text: Text) -> Line {
        Line { text, waits: false }
    }
}

/// How long something took: 8.2s, 2m 04s, 1h 12m.
#[must_use]
pub fn took(seconds: f64) -> String {
    let s = seconds.max(0.0);
    if s < 1.0 {
        format!("{:.0}ms", s * 1000.0)
    } else if s < 60.0 {
        format!("{s:.1}s")
    } else if s < 3600.0 {
        format!("{}m {:02}s", s as u64 / 60, s as u64 % 60)
    } else if s < 86400.0 {
        format!("{}h {:02}m", s as u64 / 3600, s as u64 / 60 % 60)
    } else {
        format!("{}d {}h", s as u64 / 86400, s as u64 / 3600 % 24)
    }
}

/// 912, 12k, 1.2M
#[must_use]
pub fn count(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{}k", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// Never empty.
#[must_use]
pub fn step(step: &Step, look: &Look) -> Vec<Line> {
    kinds::draw(step, look)
}

/// Whether a blank line between two steps makes them easier to read: around what was said, and around whatever
/// has more than its first line. has_more is about the lines that were drawn for each.
#[must_use]
pub fn apart(above: &Step, has_more: bool, below: &Step, below_has_more: bool) -> bool {
    let said = |s: &Step| matches!(s.what, What::Said { .. });
    said(above) || said(below) || has_more || below_has_more
}

/// Whether the person said it: what one looks for first in a session.
#[must_use]
pub fn is_prompt(step: &Step) -> bool {
    matches!(step.what, What::Said { who: Who::Person, .. })
}

/// A turn on one line, for an outline: its number, what was asked, how it stands and how long it took.
#[must_use]
pub fn turn_line(turn: &Turn, number: usize, look: &Look) -> Line {
    let (mark, style) = match turn.status {
        Status::Failed => ("✗ ", Style::BAD),
        Status::Interrupted => ("⊘ ", Style::BAD),
        Status::Running => ("▸ ", Style::GOOD),
        _ => ("", Style::DIM),
    };
    let since = turn.started.filter(|_| turn.status == Status::Running).map(|t| look.now - t);
    let time = turn.took.or(since).filter(|s| *s >= 1.0).map(took).unwrap_or_default();
    let mut end = Text::of(style, mark);
    end.add(Style::DIM, &time);
    let mut t = Text::of(Style::DIM, &format!("{number:>3} "));
    let room = look.width.saturating_sub(4 + end.width() + 1);
    let asked = if turn.asked.is_empty() { (Style::DIM, "(nobody asked)") } else { (Style::PLAIN, &*turn.asked) };
    t.add_cell(asked.0, asked.1, room).add(Style::PLAIN, " ").append(&end);
    t.cut(look.width).into()
}
