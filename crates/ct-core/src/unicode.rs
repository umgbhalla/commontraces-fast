//! Python's idea of which characters are letters, digits and spaces.

use crate::tables;

fn within(table: &[(u32, u32)], c: char) -> bool {
    let c = c as u32;
    table
        .binary_search_by(|&(lo, hi)| {
            if hi < c {
                std::cmp::Ordering::Less
            } else if lo > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// `str.isalnum` for one character.
#[must_use]
pub fn is_alnum(c: char) -> bool {
    if c.is_ascii() { c.is_ascii_alphanumeric() } else { within(&tables::ALNUM, c) }
}

/// What `\w` matches in Python's `re`.
#[must_use]
pub fn is_word(c: char) -> bool {
    c == '_' || is_alnum(c)
}

/// `str.isalpha` for one character.
#[must_use]
pub fn is_alpha(c: char) -> bool {
    if c.is_ascii() { c.is_ascii_alphabetic() } else { within(&tables::ALPHA, c) }
}

/// `str.isdecimal` for one character: `\d` in Python's `re`.
#[must_use]
pub fn is_decimal(c: char) -> bool {
    if c.is_ascii() { c.is_ascii_digit() } else { within(&tables::DECIMAL, c) }
}

/// `str.isdigit` for one character.
#[must_use]
pub fn is_digit(c: char) -> bool {
    if c.is_ascii() { c.is_ascii_digit() } else { within(&tables::DIGIT, c) }
}

/// `int(c)` for a decimal character. Unicode keeps every script's digits together in runs of ten.
#[must_use]
pub fn decimal_value(c: char) -> Option<u32> {
    if let Some(d) = c.to_digit(10) {
        return Some(d);
    }
    let n = c as u32;
    tables::DECIMAL.iter().find(|&&(lo, hi)| lo <= n && n <= hi).map(|&(lo, _)| (n - lo) % 10)
}

/// `str.isprintable` for one character.
#[must_use]
pub fn is_printable(c: char) -> bool {
    if c.is_ascii() { (' '..='~').contains(&c) } else { within(&tables::PRINTABLE, c) }
}

/// `str.isspace` for one character: `\s` in Python's `re`, and what `strip()` takes off.
#[must_use]
pub fn is_space(c: char) -> bool {
    matches!(c, '\u{9}'..='\u{d}' | '\u{1c}'..='\u{20}' | '\u{85}' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
        | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}')
}

/// The inside of a character class for `\s`.
pub(crate) const SPACE_CLASS: &str =
    r"\x09-\x0D\x1C-\x20\x{85}\x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}";

fn class(table: &[(u32, u32)]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(table.len() * 18);
    for &(lo, hi) in table {
        let _ = write!(out, r"\x{{{lo:X}}}-\x{{{hi:X}}}");
    }
    out
}

/// The inside of a character class for `\d`.
pub(crate) fn decimal_class() -> String {
    class(&tables::DECIMAL)
}

/// The inside of a character class for `\w`.
pub(crate) fn word_class() -> String {
    class(&tables::ALNUM) + "_"
}

/// `str.strip()`.
#[must_use]
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `len(s)`: code points.
#[must_use]
pub fn len(s: &str) -> usize {
    s.chars().count()
}

/// `s[:n]`, in code points.
#[must_use]
pub fn head(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

/// `re.sub(r"\s+", " ", s)`.
#[must_use]
pub fn one_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut gap = false;
    for c in s.chars() {
        if is_space(c) {
            if !gap {
                out.push(' ');
            }
            gap = true;
        } else {
            out.push(c);
            gap = false;
        }
    }
    out
}

/// `s[:width].rsplit(" ", 1)[0].rstrip(" ,;:.-")`: cut at a word, not through one.
#[must_use]
pub fn cut_at_word(s: &str, width: usize) -> &str {
    let cut = head(s, width);
    let cut = cut.rfind(' ').map_or(cut, |i| &cut[..i]);
    cut.trim_end_matches([' ', ',', ';', ':', '.', '-'])
}
