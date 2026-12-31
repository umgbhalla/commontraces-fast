//! What a program wrote: without its colours and progress bars, and the lines of it that matter most.

use std::borrow::Cow;
use std::sync::OnceLock;

use ct_trace::Body;
use regex::Regex;

use super::numbers::many;
use super::page::{Page, WHAT, missing};
use crate::viewer::text::{Style, Text};

/// The last lines that are shown of what went well.
const LAST: usize = 5;
/// The lines that are shown of what failed: those that look like the reason, and the last ones.
const REASONS: usize = 8;
const LAST_FAILED: usize = 4;

/// One line as it looked in the end: colours and other escapes taken out, only what was last written over it, and
/// what was wiped with a backspace gone.
pub fn clean(line: &str) -> Cow<'_, str> {
    if !line.bytes().any(|b| matches!(b, 0x1B | b'\r' | 8 | 7 | 0xC2)) {
        return line.into();
    }
    let line = line.trim_end_matches('\r');
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        rest = match c {
            '\x1B' => after_escape(after),
            '\u{9B}' => after_csi(after),
            '\u{9D}' => after_string(after).unwrap_or(after),
            '\r' => {
                out.clear();
                after
            }
            '\x08' => {
                out.pop();
                after
            }
            '\x07' => after,
            _ => {
                out.push(c);
                after
            }
        };
    }
    out.into()
}

fn after_escape(s: &str) -> &str {
    let mut c = s.chars();
    match c.next() {
        Some('[') => after_csi(c.as_str()),
        // without its end nobody can say how far it goes: only its start is taken out
        Some(']' | 'P' | 'X' | '^' | '_') => after_string(c.as_str()).unwrap_or(c.as_str()),
        // which characters are used: one more says it
        Some('(' | ')' | '*' | '+' | '#' | ' ' | '%') => {
            c.next();
            c.as_str()
        }
        Some('0'..='~') => c.as_str(),
        _ => s,
    }
}

fn after_csi(s: &str) -> &str {
    let end = s.find(|c: char| !matches!(c, ' '..='?')).unwrap_or(s.len());
    match s[end..].chars().next() {
        Some('@'..='~') => &s[end + 1..],
        _ => &s[end..],
    }
}

/// After the end of a string for the terminal: BEL, or ESC \.
fn after_string(s: &str) -> Option<&str> {
    let at = s.find(['\x07', '\x1B', '\u{9C}'])?;
    let end = &s[at..];
    ["\x07", "\x1B\\", "\u{9C}"].iter().find_map(|e| end.strip_prefix(e))
}

fn says_why(line: &str) -> bool {
    static WORDS: OnceLock<Option<[Regex; 2]>> = OnceLock::new();
    let words = WORDS.get_or_init(|| {
        let why = r"(?i)\b(error|failed|failure|fail|fatal|panicked|exception|traceback|denied|not found|no such|cannot|can't|undefined|unresolved|assertion|invalid|refused|timed out|abort(ed|ing)?|killed)\b|\w(Error|Exception)\b|[✗✘]";
        let not = r"(?i)\b(0|no) (errors?|failed|failures?)\b";
        Some([Regex::new(why).ok()?, Regex::new(not).ok()?])
    });
    let Some([why, not]) = words else { return false };
    let line = line.char_indices().nth(400).map_or(line, |(i, _)| &line[..i]);
    why.is_match(line) && !(not.is_match(line) && why.find_iter(line).count() <= not.find_iter(line).count())
}

/// The lines that are there, without the empty ones, and how many there are with what was left out.
fn there(b: &Body) -> (Vec<&str>, usize) {
    let lines: Vec<&str> = b.head.lines().chain(b.tail.lines()).filter(|l| !l.trim().is_empty()).collect();
    let all = lines.len() + b.cut_lines;
    (lines, all)
}

/// The end of what went well.
pub fn end_of(page: &mut Page, b: &Body) {
    let (lines, all) = there(b);
    // one line more is no longer than saying that there is one
    let n = if all <= LAST + 1 { LAST + 1 } else { LAST };
    let from = lines.len().saturating_sub(n);
    if all > lines.len() - from {
        page.note(WHAT, &format!("… {}", many(all - (lines.len() - from), "line")));
    }
    for l in &lines[from..] {
        page.row(WHAT, Text::of(Style::DIM, &clean(l)));
    }
}

/// Why something failed, as far as its output says it, and how it ended.
pub fn why(page: &mut Page, output: &Body, errors: &Body) {
    let ((mut lines, a), (more, b)) = (there(output), there(errors));
    lines.extend(more);
    let lines: Vec<Cow<str>> = lines.into_iter().map(clean).filter(|l| !l.trim().is_empty()).collect();
    let mut show: Vec<usize> = vec![];
    let mut reasons: Vec<usize> = vec![];
    for (i, l) in lines.iter().enumerate() {
        if show.len() >= REASONS {
            break;
        }
        if says_why(l) {
            reasons.push(i);
            // the line after it often says where
            show.extend([i, i + 1].into_iter().filter(|n| *n < lines.len() && !show.contains(n)).collect::<Vec<_>>());
        }
    }
    let last = if reasons.is_empty() { REASONS + LAST_FAILED } else { LAST_FAILED };
    show.extend(lines.len().saturating_sub(last)..lines.len());
    show.sort_unstable();
    show.dedup();
    let left_out = (a + b).saturating_sub(lines.len());
    if left_out > 0 {
        page.note(WHAT, &format!("… {} in all", many(a + b, "line")));
    }
    let mut next = 0;
    for i in show {
        match i - next {
            0 => {}
            1 => page.row(WHAT, Text::of(Style::DIM, &lines[next])),
            n => page.note(WHAT, &format!("… {}", many(n, "line"))),
        }
        next = i + 1;
        let bad = reasons.is_empty() || reasons.contains(&i);
        page.row(WHAT, Text::of(if bad { Style::BAD } else { Style::DIM }, &lines[i]));
    }
}

/// All of an output, or the words that there was none.
pub fn all(page: &mut Page, indent: usize, style: Style, b: &Body) {
    page.text(indent, style, &b.head);
    if b.cut > 0 {
        page.row(indent, Text::of(Style::DIM, &missing(b)));
    }
    page.text(indent, style, &b.tail);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_as_it_looked_in_the_end() {
        assert_eq!(clean("\x1b[1;31merror\x1b[0m: \x1b]8;;http://a\x1b\\it\x1b]8;;\x07 \x1b(Bend"), "error: it end");
        assert_eq!(clean(" 10%\r 50%\r100% done\r"), "100% done");
        assert_eq!(clean("abc\x08\x08d\x1b"), "ad");
        assert_eq!(clean("\x1b]0;no end of it"), "0;no end of it");
        assert_eq!(clean("\x1b[31"), "");
        assert_eq!(clean("\u{9b}32mé ü"), "é ü");
    }

    #[test]
    fn lines_that_say_why() {
        assert!(
            says_why("error[E0308]: mismatched types") && says_why("ValueError: x") && says_why("test a ... FAILED")
        );
        assert!(!says_why("0 errors, 0 failed") && !says_why("test result: ok. 3 passed; 0 failed"));
        assert!(says_why("test result: FAILED. 3 passed; 1 failed"));
    }
}
