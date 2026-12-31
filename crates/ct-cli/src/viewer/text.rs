//! From a string off the disk to bytes for the terminal: sanitize, expand tabs, wrap, encode. Text::add is the
//! only way in, so nothing a session, a title or a folder name holds can reach the terminal as a control.

use std::fmt::Write;
use std::ops::Range;
use std::sync::Arc;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// How a piece of text looks: flags, a colour that means something, and what is behind it. Which bytes that is comes
/// last, from the terminal's Colours.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Style {
    flags: u8,
    ink: u8,
    back: u8,
}

/// The flags as SGR codes, in the order they are written.
const FLAGS: [(u8, &str); 6] = [(1, ";2"), (2, ";1"), (4 | 8, ";7"), (16, ";3"), (32, ";4"), (64, ";9")];

/// The terminal's own colours for each ink. They follow the person's theme. Comments are dim instead.
const INKS: [&str; 13] = ["", ";36", ";33", ";32", ";31", ";34", ";35", ";2", ";35", ";32", ";33", ";34", ";36"];
/// The first ink that is only for code, and how those look where there are more than 16 colours: on dark, on light.
const FIRST_CODE: u8 = 7;
const CODE_INKS: [[u32; 2]; 6] = [
    [0x7F_8C_98, 0x6A_73_7D],
    [0xC7_92_EA, 0x82_50_DF],
    [0xA8_CC_8C, 0x0A_66_40],
    [0xF0_A0_70, 0xB3_59_00],
    [0x82_AA_FF, 0x05_50_AE],
    [0x7F_DB_CA, 0x11_6A_7B],
];
/// What is behind the lines of a diff, and behind the words that changed: the colour, and the nearest that reads well
/// of the 256.
const BACKS: [[(u32, u8); 2]; 4] = [
    [(0x12_30_1A, 22), (0xDA_FB_E1, 194)],
    [(0x1F_5A_2E, 28), (0xAC_EE_BB, 157)],
    [(0x3A_16_18, 52), (0xFF_EB_E9, 224)],
    [(0x6B_23_28, 88), (0xFF_CE_CB, 217)],
];

impl Style {
    pub const PLAIN: Style = Style::flag(0);
    pub const DIM: Style = Style::flag(1);
    pub const BOLD: Style = Style::flag(2);
    pub const REVERSE: Style = Style::flag(4);
    /// What was looked for.
    pub const FOUND: Style = Style::flag(8);
    pub const ITALIC: Style = Style::flag(16);
    pub const UNDER: Style = Style::flag(32);
    pub const STRUCK: Style = Style::flag(64);
    /// The person's words, and what is picked.
    pub const ACCENT: Style = Style::ink(1);
    /// Code and names.
    pub const CODE: Style = Style::ink(2);
    pub const GOOD: Style = Style::ink(3);
    pub const BAD: Style = Style::ink(4);
    pub const BLUE: Style = Style::ink(5);
    pub const PURPLE: Style = Style::ink(6);
    /// The parts of a program.
    pub const COMMENT: Style = Style::ink(7);
    pub const KEYWORD: Style = Style::ink(8);
    pub const STRING: Style = Style::ink(9);
    pub const NUMBER: Style = Style::ink(10);
    pub const FUNCTION: Style = Style::ink(11);
    pub const TYPE: Style = Style::ink(12);
    /// Lines of a diff, and the words in them that changed.
    pub const ADDED: Style = Style::back(1);
    pub const ADDED_WORD: Style = Style::back(2);
    pub const REMOVED: Style = Style::back(3);
    pub const REMOVED_WORD: Style = Style::back(4);

    const fn flag(flags: u8) -> Style {
        Style { flags, ink: 0, back: 0 }
    }

    const fn ink(ink: u8) -> Style {
        Style { flags: 0, ink, back: 0 }
    }

    const fn back(back: u8) -> Style {
        Style { flags: 0, ink: 0, back }
    }

    /// Both. Where both have a colour, other's.
    #[must_use]
    pub const fn and(self, other: Style) -> Style {
        Style {
            flags: self.flags | other.flags,
            ink: if other.ink == 0 { self.ink } else { other.ink },
            back: if other.back == 0 { self.back } else { other.back },
        }
    }

    fn write(self, colours: Colours, out: &mut String) {
        // Colours of ct's own are only used when it is known what they are on. Else a diff's lines are in the
        // terminal's red and green, whole, and what changed is underlined.
        let ground = colours.dark.filter(|_| colours.depth >= Depth::Many).map(|dark| usize::from(!dark));
        let word = matches!(self.back, 2 | 4);
        let flags = self.flags | if word && ground.is_none() { 2 | 32 } else { 0 };
        out.push_str("\x1b[0");
        for (flag, code) in FLAGS {
            if flags & flag != 0 {
                out.push_str(code);
            }
        }
        if colours.depth > Depth::None {
            match ground {
                Some(g) => self.write_own(g, colours.depth, out),
                None if self.back > 0 => out.push_str(if self.back > 2 { ";31" } else { ";32" }),
                None => out.push_str(INKS[usize::from(self.ink)]),
            }
        }
        out.push('m');
    }

    fn write_own(self, ground: usize, depth: Depth, out: &mut String) {
        match self.ink.checked_sub(FIRST_CODE) {
            Some(i) => {
                let c = CODE_INKS[usize::from(i)][ground];
                write_colour(38, c, near(c), depth, out);
            }
            None => out.push_str(INKS[usize::from(self.ink)]),
        }
        if self.back > 0 {
            let (c, of_256) = BACKS[usize::from(self.back) - 1][ground];
            write_colour(48, c, of_256, depth, out);
        }
    }
}

fn write_colour(what: u8, c: u32, of_256: u8, depth: Depth, out: &mut String) {
    let _ = match depth {
        Depth::All => write!(out, ";{what};2;{};{};{}", c >> 16, c >> 8 & 0xFF, c & 0xFF),
        _ => write!(out, ";{what};5;{of_256}"),
    };
}

/// The nearest in the 6 by 6 by 6 cube of the 256 colours.
fn near(c: u32) -> u8 {
    let level = |v: u32| if v < 48 { 0 } else { (v.saturating_sub(35) / 40) as u8 };
    16 + 36 * level(c >> 16) + 6 * level(c >> 8 & 0xFF) + level(c & 0xFF)
}

/// How many colours a terminal has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Depth {
    None,
    /// Its own 16, which follow the person's theme.
    #[default]
    Sixteen,
    /// 256.
    Many,
    All,
}

/// What a terminal can show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Colours {
    pub depth: Depth,
    /// Whether its background is dark, when that is known. Without it only the terminal's own 16 colours are used,
    /// because nothing else is sure to be readable.
    pub dark: Option<bool>,
}

impl Colours {
    /// What the environment says: NO_COLOR, COLORTERM, TERM and COLORFGBG.
    #[must_use]
    pub fn of<'a>(var: impl Fn(&str) -> Option<&'a str>) -> Colours {
        let depth = match (var("COLORTERM"), var("TERM")) {
            _ if var("NO_COLOR").is_some() => Depth::None,
            (Some("truecolor" | "24bit"), _) => Depth::All,
            (_, Some(t)) if t.contains("256color") => Depth::Many,
            _ => Depth::Sixteen,
        };
        // "15;0": the text's colour and the background's, by their places among the 16
        let ground = var("COLORFGBG").and_then(|v| v.rsplit(';').next()?.parse::<u8>().ok());
        Colours { depth, dark: ground.map(|n| !matches!(n, 7 | 9..)) }
    }
}

/// Whether there are any colours: the terminal's own 16.
impl From<bool> for Colours {
    fn from(any: bool) -> Colours {
        Colours { depth: if any { Depth::Sixteen } else { Depth::None }, dark: None }
    }
}

/// Characters that would move the cursor, change the terminal, or change the order text is read in.
fn hostile(c: char) -> bool {
    matches!(c, '\0'..='\x1F' | '\x7F'..='\u{9F}' | '\u{61C}' | '\u{200E}' | '\u{200F}' | '\u{2028}'..='\u{202E}'
        | '\u{2066}'..='\u{2069}' | '\u{FFF9}'..='\u{FFFB}')
}

const TAB: usize = 4;
/// The most of one line that is wrapped in one go.
pub const LONGEST: usize = 64 * 1024;

/// One line of text, safe to show.
#[derive(Clone, Debug, Default)]
pub struct Text {
    s: String,
    /// Where each run of one style ends.
    runs: Vec<(usize, Style)>,
    /// Up to where the width is known, and how wide it is up to there.
    measured: (usize, usize),
}

/// One cluster: where it is, how many columns it takes, and whether terminals disagree about that.
struct Cluster {
    at: Range<usize>,
    width: usize,
    unsure: bool,
}

fn clusters(s: &str) -> impl Iterator<Item = Cluster> + '_ {
    // The fast way: in ASCII without controls every byte is a cluster of one column.
    let ascii = s.is_ascii();
    let fast = (0..if ascii { s.len() } else { 0 }).map(|i| Cluster { at: i..i + 1, width: 1, unsure: false });
    fast.chain(by_grapheme(if ascii { "" } else { s }))
}

fn by_grapheme(s: &str) -> impl Iterator<Item = Cluster> + '_ {
    s.grapheme_indices(true).map(|(i, g)| {
        let at = i..i + g.len();
        if g.len() == 1 {
            return Cluster { at, width: 1, unsure: false };
        }
        let width = g.width();
        let one = g.chars().nth(1).is_none();
        let unsure = !one || width == 0 || width != g.width_cjk() || g >= "\u{1F000}";
        Cluster { at, width, unsure }
    })
}

impl Text {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn of(style: Style, s: &str) -> Self {
        let mut t = Self::new();
        t.add(style, s);
        t
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.s.is_empty()
    }

    /// What will be shown, without its styles.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.s
    }

    /// How many columns it takes.
    pub fn width(&mut self) -> usize {
        let (at, before) = self.measured;
        // from the start of a cluster: what is added may join the last one
        let more: usize = clusters(&self.s[at..]).map(|c| c.width).sum();
        if self.s.is_ascii() {
            self.measured = (self.s.len(), before + more);
        }
        before + more
    }

    fn put(&mut self, style: Style, s: &str) {
        if s.is_empty() {
            return;
        }
        self.s.push_str(s);
        match self.runs.last_mut() {
            Some((end, last)) if *last == style => *end = self.s.len(),
            _ => self.runs.push((self.s.len(), style)),
        }
    }

    /// Add a string from anywhere. Controls are shown as dim escapes, and tabs become spaces.
    pub fn add(&mut self, style: Style, s: &str) -> &mut Self {
        if s.bytes().all(|b| (0x20..0x7F).contains(&b)) {
            self.put(style, s);
            return self;
        }
        let mut from = 0;
        for (i, c) in s.char_indices().filter(|(_, c)| hostile(*c)) {
            self.put(style, &s[from..i]);
            from = i + c.len_utf8();
            if c == '\t' {
                let n = TAB - self.width() % TAB;
                self.put(style, &"    "[..n]);
            } else {
                let mut shown = String::new();
                let _ = match c {
                    '\0'..='\x1F' => write!(shown, "^{}", char::from(c as u8 + 0x40)),
                    '\x7F' => write!(shown, "^?"),
                    _ => write!(shown, "<{:02X}>", c as u32),
                };
                self.put(style.and(Style::DIM), &shown);
            }
        }
        self.put(style, &s[from..]);
        self
    }

    /// Add a string cut to a number of columns, and spaces up to that number.
    pub fn add_cell(&mut self, style: Style, s: &str, width: usize) -> &mut Self {
        // no more of it than could fit: a title can be long
        let end = s.char_indices().nth(width.saturating_mul(8).saturating_add(64)).map_or(s.len(), |(i, _)| i);
        let cell = Text::of(style, &s[..end]).cut(width);
        let used: usize = clusters(&cell.s).map(|c| c.width).sum();
        let mut from = 0;
        for (end, style) in &cell.runs {
            self.put(*style, &cell.s[from..*end]);
            from = *end;
        }
        self.put(style, &" ".repeat(width.saturating_sub(used)));
        self
    }

    /// The same text in a number of columns, with … where it was cut.
    #[must_use]
    pub fn cut(mut self, width: usize) -> Text {
        let (mut col, mut fits) = (0, 0);
        for c in clusters(&self.s) {
            col += c.width;
            if col > width {
                break;
            }
            if col < width {
                fits = c.at.end;
            }
        }
        if col <= width {
            return self;
        }
        let style = self.runs.iter().find(|(end, _)| *end >= fits).map_or(Style::PLAIN, |r| r.1);
        let whole = self.runs.iter().take_while(|(end, _)| *end < fits).count();
        self.s.truncate(fits);
        self.runs.truncate(whole);
        if fits > 0 {
            self.runs.push((fits, style));
        }
        self.measured = (0, 0);
        if width > 0 {
            self.put(style, "…");
        }
        self
    }

    /// Add what is in a part of another text, as it looks there.
    fn add_part(&mut self, other: &Text, at: Range<usize>) {
        let mut from = 0;
        for &(end, style) in &other.runs {
            let (a, b) = (from.max(at.start), end.min(at.end));
            from = end;
            if a < b {
                self.put(style, &other.s[a..b]);
            }
            if end >= at.end {
                break;
            }
        }
    }

    /// What comes after this many bytes.
    #[must_use]
    pub fn after(&self, at: usize) -> Text {
        let mut t = Text::new();
        t.add_part(self, at..self.s.len());
        t
    }

    /// Add another text, as it looks.
    pub fn append(&mut self, other: &Text) -> &mut Self {
        self.add_part(other, 0..other.s.len());
        self
    }

    /// Add spaces up to this many columns.
    pub fn pad(&mut self, style: Style, to: usize) -> &mut Self {
        let n = to.saturating_sub(self.width());
        self.put(style, &" ".repeat(n));
        self
    }

    /// Put a style over all of it.
    pub fn restyle(&mut self, over: Style) {
        for r in &mut self.runs {
            r.1 = r.1.and(over);
        }
    }

    /// Its rows at a width, each a text of its own. An empty one is one empty row.
    #[must_use]
    pub fn split(self, width: usize) -> Vec<Text> {
        if self.s.is_ascii() && self.s.len() <= width {
            return vec![self];
        }
        let part = |at| {
            let mut t = Text::new();
            t.add_part(&self, at);
            t
        };
        self.rows(width).into_iter().map(part).collect()
    }

    /// Mark places in it as found.
    pub fn mark(&mut self, places: &[Range<usize>]) {
        if places.is_empty() {
            return;
        }
        let mut runs: Vec<(usize, Style)> = Vec::with_capacity(self.runs.len() + 2 * places.len());
        let mut places = places.iter().peekable();
        let mut at = 0;
        for &(end, style) in &self.runs {
            while at < end {
                while places.next_if(|p| p.end <= at).is_some() {}
                let (next, style) = match places.peek() {
                    Some(p) if p.start <= at => (p.end.min(end), style.and(Style::FOUND)),
                    Some(p) => (p.start.min(end), style),
                    None => (end, style),
                };
                match runs.last_mut() {
                    Some((last, s)) if *s == style => *last = next,
                    _ => runs.push((next, style)),
                }
                at = next;
            }
        }
        self.runs = runs;
    }

    /// Whether a part of it has something marked.
    fn has_mark(&self, at: &Range<usize>) -> bool {
        let mut from = 0;
        self.runs.iter().any(|&(end, style)| {
            let start = std::mem::replace(&mut from, end);
            style.flags & Style::FOUND.flags != 0 && start < at.end && end > at.start
        })
    }

    /// Whether anything in it is marked.
    #[must_use]
    pub fn is_marked(&self) -> bool {
        self.has_mark(&(0..self.s.len()))
    }

    /// Where it breaks into rows of a width: after a space where there is one, else between clusters.
    fn rows(&self, width: usize) -> Vec<Range<usize>> {
        wrap(clusters(&self.s), &self.s, width.max(2))
    }

    /// The bytes that show it on one row. column is where the row starts on the screen, from 0.
    #[must_use]
    pub fn line(&self, column: usize, colours: impl Into<Colours>) -> Arc<str> {
        self.encode(0..self.s.len(), column, None, colours.into()).into()
    }

    /// The bytes for each row of it at a width, and whether something in the row is marked. An empty line is one
    /// empty row.
    #[must_use]
    pub fn wrapped(&self, width: usize, column: usize, colours: impl Into<Colours>) -> Vec<(Arc<str>, bool)> {
        let colours = colours.into();
        self.rows(width)
            .into_iter()
            .map(|r| (self.encode(r.clone(), column, Some(column + width), colours).into(), self.has_mark(&r)))
            .collect()
    }

    /// right is where the place for it ends, when nothing else is drawn before that.
    fn encode(&self, at: Range<usize>, column: usize, right: Option<usize>, colours: Colours) -> String {
        let mut out = String::with_capacity(at.len() + 16);
        let (mut from, mut col, mut styled) = (0, column, false);
        for &(end, style) in &self.runs {
            let (a, b) = (from.max(at.start), end.min(at.end));
            from = end;
            if a >= b {
                continue;
            }
            if style != Style::PLAIN || styled {
                style.write(colours, &mut out);
                styled = style != Style::PLAIN;
            }
            let said = &self.s[a..b];
            if said.is_ascii() {
                out.push_str(said);
                col += said.len();
                continue;
            }
            // After what terminals may show in another width, say which column comes next.
            // It may have been drawn wider than it is: what comes after it is made blank first.
            let (mut off, mut wider) = (false, 0);
            let anchor = |out: &mut String, col: usize, wider: usize| {
                let _ = write!(out, "\x1b[{}G", col + 1);
                let blank = right.map_or(0, |r| r.saturating_sub(col).min(wider));
                if blank > 0 {
                    let _ = write!(out, "\x1b[{blank}X");
                }
            };
            for c in clusters(said) {
                if off && !c.unsure {
                    anchor(&mut out, col, std::mem::take(&mut wider));
                }
                if c.unsure {
                    wider += (2 * said[c.at.clone()].chars().count()).saturating_sub(c.width);
                }
                out.push_str(&said[c.at]);
                col += c.width;
                off = c.unsure;
            }
            if off {
                anchor(&mut out, col, wider);
            }
        }
        if styled {
            out.push_str("\x1b[0m");
        }
        out
    }
}

fn wrap(clusters: impl Iterator<Item = Cluster>, s: &str, width: usize) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut col) = (0, 0);
    // the last place after a space in this row, and the column there
    let mut space: Option<(usize, usize)> = None;
    for c in clusters {
        let blank = &s[c.at.clone()] == " ";
        if col + c.width > width && col > 0 {
            if blank {
                // the space that doesn't fit is the break
                out.push(start..c.at.start);
                (start, col, space) = (c.at.end, 0, None);
                continue;
            }
            if let Some((at, before)) = space.take().filter(|(at, _)| *at > start) {
                out.push(start..at);
                (start, col) = (at, col - before);
            } else {
                out.push(start..c.at.start);
                (start, col) = (c.at.start, 0);
            }
        }
        col += c.width;
        if blank {
            space = Some((c.at.end, col));
        }
    }
    if start < s.len() || out.is_empty() {
        out.push(start..s.len());
    }
    out
}

/// A string in lines, without their line ends. A line that is too long to wrap in one go is given in pieces, and
/// says so: (the piece, whether the line goes on).
pub fn lines(s: &str) -> impl Iterator<Item = (&str, bool)> {
    s.split('\n').flat_map(|line| {
        let mut rest = Some(line.strip_suffix('\r').unwrap_or(line));
        std::iter::from_fn(move || {
            let line = rest.take()?;
            if line.len() <= LONGEST {
                return Some((line, false));
            }
            let mut at = LONGEST;
            while !line.is_char_boundary(at) {
                at -= 1;
            }
            // back to where a cluster ends; one that is longer than this window is cut
            let mut near = at.saturating_sub(256);
            while !line.is_char_boundary(near) {
                near -= 1;
            }
            let last = line[near..at].grapheme_indices(true).next_back().map_or(0, |(i, _)| i);
            let cut = if last > 0 { near + last } else { at };
            rest = Some(&line[cut..]);
            Some((&line[..cut], true))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(s: &str) -> String {
        Text::of(Style::PLAIN, s).s
    }

    #[test]
    fn controls_are_shown_not_sent() {
        assert_eq!(shown("a\x1b]0;own\x07b\x7f\u{9b}2J\u{202e}x\u{2028}"), "a^[]0;own^Gb^?<9B>2J<202E>x<2028>");
        assert_eq!(shown("a\tb\r\0"), "a   b^M^@");
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            let s = shown(&format!("x{c}y"));
            assert!(!s.chars().any(|c| c.is_control() || hostile(c)), "{:x}", c as u32);
        }
    }

    #[test]
    fn wraps_at_spaces_and_never_past_the_width() {
        let rows = |s: &str, w| -> Vec<String> {
            let t = Text::of(Style::PLAIN, s);
            t.rows(w).into_iter().map(|r| t.s[r].to_owned()).collect()
        };
        assert_eq!(rows("the parser reads", 10), ["the parser", "reads"]);
        assert_eq!(rows("the parsers read", 10), ["the ", "parsers ", "read"]);
        assert_eq!(rows("abcdefghijkl", 5), ["abcde", "fghij", "kl"]);
        assert_eq!(rows("", 5), [""]);
        assert_eq!(rows("中文字符", 5), ["中文", "字符"]);
        assert_eq!(rows("👨‍👩‍👧‍👦👨‍👩‍👧‍👦", 3), ["👨‍👩‍👧‍👦", "👨‍👩‍👧‍👦"]);
    }

    #[test]
    fn cut_to_a_width() {
        let cut = |s: &str, w| Text::of(Style::PLAIN, s).cut(w).s;
        assert_eq!(
            (cut("abcdef", 6), cut("abcdef", 5), cut("abc", 0)),
            ("abcdef".into(), "abcd…".into(), String::new())
        );
        assert_eq!(cut("中文字", 4), "中…");
        let mut t = Text::new();
        t.add_cell(Style::PLAIN, "中文字", 4).add_cell(Style::BOLD, "x", 3);
        assert_eq!((t.width(), t.s.as_str()), (7, "中… x  "));
    }

    #[test]
    fn styles_and_columns() {
        let mut t = Text::new();
        t.add(Style::PLAIN, "a").add(Style::BOLD.and(Style::GOOD), "b").add(Style::PLAIN, "c");
        assert_eq!(&*t.line(0, true), "a\x1b[0;1;32mb\x1b[0mc");
        assert_eq!(&*t.line(0, false), "a\x1b[0;1mb\x1b[0mc");
        // an emoji's width isn't trusted: the column after it is said
        assert_eq!(&*Text::of(Style::PLAIN, "🎉x").line(10, true), "🎉\x1b[13Gx");
    }

    #[test]
    fn code_and_diffs_by_what_the_terminal_can_show() {
        let shown = |style: Style, vars: &[(&str, &'static str)]| {
            let c = Colours::of(|name| vars.iter().find(|v| v.0 == name).map(|v| v.1));
            Text::of(style, "x").line(0, c).to_string()
        };
        let word = Style::KEYWORD.and(Style::ADDED_WORD);
        assert_eq!(shown(word, &[("NO_COLOR", "1"), ("COLORTERM", "truecolor")]), "\x1b[0;1;4mx\x1b[0m");
        // nobody says whether it is dark: the terminal's own green
        assert_eq!(shown(word, &[("COLORTERM", "truecolor")]), "\x1b[0;1;4;32mx\x1b[0m");
        let dark = ("COLORFGBG", "15;0");
        assert_eq!(shown(word, &[("TERM", "xterm-256color"), dark]), "\x1b[0;38;5;176;48;5;28mx\x1b[0m");
        let all = shown(word, &[("COLORTERM", "truecolor"), ("COLORFGBG", "0;15")]);
        assert_eq!(all, "\x1b[0;38;2;130;80;223;48;2;172;238;187mx\x1b[0m");
        assert_eq!(shown(Style::BAD, &[("COLORTERM", "truecolor"), dark]), "\x1b[0;31mx\x1b[0m");
    }

    #[test]
    fn rows_keep_their_styles() {
        let mut t = Text::of(Style::BOLD, "ab ");
        t.append(&Text::of(Style::GOOD, "cd 中文")).pad(Style::DIM, 12);
        let rows: Vec<String> = t.split(6).iter().map(|r| r.line(0, true).to_string()).collect();
        assert_eq!(rows, ["\x1b[0;1mab \x1b[0;32mcd \x1b[0m", "\x1b[0;32m中文\x1b[0;2m  \x1b[0m"]);
    }

    /// The fast way for ASCII gives what the way by clusters gives.
    #[test]
    fn ascii_is_the_same_both_ways() {
        let mut n = 7_u32;
        let mut next = |most: u32| {
            n = n.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (n >> 16) % most
        };
        for _ in 0..4000 {
            let raw: String = (0..next(60))
                .map(|_| match next(12) {
                    0..3 => ' ',
                    3 => '\t',
                    4 => '\r',
                    5 => char::from(next(32) as u8),
                    _ => char::from(33 + next(94) as u8),
                })
                .collect();
            let t = Text::of(Style::PLAIN, &raw);
            let width = 2 + next(20) as usize;
            assert_eq!(wrap(clusters(&t.s), &t.s, width), wrap(by_grapheme(&t.s), &t.s, width), "{raw:?}");
        }
    }

    #[test]
    fn long_lines_come_in_pieces() {
        assert_eq!(lines("a\r\nb\n").collect::<Vec<_>>(), [("a", false), ("b", false), ("", false)]);
        let long = "é👨‍👩‍👧‍👦".repeat(8000);
        let parts: Vec<_> = lines(&long).collect();
        assert!(parts.len() > 2 && parts.iter().rev().skip(1).all(|p| p.1 && p.0.len() <= LONGEST));
        assert_eq!(parts.iter().map(|p| p.0).collect::<String>(), long);
        for (p, _) in &parts {
            assert!(p.starts_with(['é', '👨']), "cut inside a cluster");
        }
    }
}
