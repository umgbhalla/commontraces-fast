//! A change to a file as lines: numbers, signs, and the words that changed.

use std::ops::Range;

use ct_trace::{FileChange, Hunk};
use similar::{Algorithm, DiffOp, capture_diff_slices};

use super::Line;
use super::code::{colours, paint};
use super::numbers::many;
use super::page::{Page, WIDE};
use crate::viewer::text::{Style, Text};

/// Longer lines aren't compared word by word.
const LONG: usize = 1000;

/// A line of a hunk, with its numbers in the file before and after.
struct Row<'a> {
    sign: char,
    line: &'a str,
    old: Option<usize>,
    new: Option<usize>,
    marks: Vec<Range<usize>>,
    /// Beside a change, or one itself.
    near: bool,
}

/// The change, and at most so many lines of it. Without a number: all of it.
pub fn draw(page: &mut Page, file: &FileChange, most: Option<usize>) {
    let rows: Vec<Vec<Row>> = file.hunks.iter().map(rows).collect();
    let all: Vec<Option<&Row>> = rows
        .iter()
        .enumerate()
        .flat_map(|(i, h)| (i > 0).then_some(None).into_iter().chain(h.iter().map(Some)))
        .filter(|r| most.is_none() || r.is_none_or(|r| r.near))
        .collect();
    // one line more is no longer than saying that there is one
    let shown = most.map_or(all.len(), |n| if all.len() <= n + 1 { all.len() } else { n });
    let gutter = Gutter::of(&all, page.width);
    let what = file.moved.as_ref().unwrap_or(&file.path);
    let ink = colours(what, all[..shown].iter().map(|r| r.map_or(('@', ""), |r| (r.sign, r.line))));
    for (i, row) in all[..shown].iter().enumerate() {
        if page.full() {
            page.leave(shown - i);
            return;
        }
        let Some(row) = row else {
            page.note(WIDE + gutter.width.saturating_sub(1), "⋯");
            continue;
        };
        let (base, word, sign) = match row.sign {
            '+' => (Style::ADDED, Style::ADDED_WORD, Style::GOOD.and(Style::BOLD).and(Style::ADDED)),
            '-' => (Style::REMOVED, Style::REMOVED_WORD, Style::BAD.and(Style::BOLD).and(Style::REMOVED)),
            _ => (Style::PLAIN, Style::PLAIN, Style::PLAIN),
        };
        let code = paint(row.line, ink.as_ref().and_then(|c| c.get(i)), base, &row.marks, word);
        let room = page.width.saturating_sub(WIDE + gutter.width + 2).max(2);
        let parts = if most.is_some() { vec![code.cut(room)] } else { code.split(room) };
        for (n, part) in parts.iter().enumerate() {
            let mut t = Text::of(Style::PLAIN, &" ".repeat(WIDE));
            t.add(Style::DIM, &if n == 0 { gutter.say(row) } else { " ".repeat(gutter.width) });
            let mark = if n == 0 { row.sign } else { ' ' };
            t.add(sign, &format!("{mark} ")).append(part);
            if row.sign != ' ' {
                t.pad(base, page.edge());
            }
            page.push(Line { text: t, waits: ink.is_none() });
        }
    }
    if shown < all.len() {
        let left = all[shown..].iter().flatten().filter(|r| r.sign != ' ').count();
        page.note(WIDE + gutter.width, &format!("… {}", many(left, "more changed line")));
    }
    if file.cut {
        page.note(WIDE + gutter.width, "… there is more of this change than was kept here");
    }
}

fn rows(h: &Hunk) -> Vec<Row<'_>> {
    let (mut old, mut new) = (h.old, h.new);
    let mut marks = words(&h.lines);
    let changed = |i: usize| h.lines.get(i).is_some_and(|l| l.0 != ' ');
    let mut out = Vec::with_capacity(h.lines.len());
    for (i, (sign, line)) in h.lines.iter().enumerate() {
        let near = changed(i) || changed(i + 1) || i > 0 && changed(i - 1);
        let numbers = (old.filter(|_| *sign != '+'), new.filter(|_| *sign != '-'));
        out.push(Row { sign: *sign, line, old: numbers.0, new: numbers.1, marks: std::mem::take(&mut marks[i]), near });
        old = old.map(|n| n.saturating_add(usize::from(*sign != '+')));
        new = new.map(|n| n.saturating_add(usize::from(*sign != '-')));
    }
    out
}

/// The numbers beside a diff: both where there is room and both are of use.
struct Gutter {
    digits: usize,
    both: bool,
    width: usize,
}

impl Gutter {
    fn of(rows: &[Option<&Row>], width: usize) -> Gutter {
        let rows = || rows.iter().flatten();
        let Some(most) = rows().flat_map(|r| [r.old, r.new]).flatten().max() else {
            return Gutter { digits: 0, both: false, width: 0 };
        };
        let digits = most.to_string().len().max(3);
        let both = width >= 80 && rows().any(|r| r.sign != '+') && rows().any(|r| r.sign != '-');
        Gutter { digits, both, width: if both { 2 * digits + 3 } else { digits + 2 } }
    }

    fn say(&self, row: &Row) -> String {
        let n = self.digits;
        let said = |v: Option<usize>| v.map_or_else(String::new, |v| v.to_string());
        match (n, self.both) {
            (0, _) => String::new(),
            (_, true) => format!("{:>n$} {:>n$}  ", said(row.old), said(row.new)),
            _ => format!("{:>n$}  ", said(row.new.or(row.old))),
        }
    }
}

/// For each line the places that aren't in the line it was or became.
fn words(lines: &[(char, String)]) -> Vec<Vec<Range<usize>>> {
    let mut out = vec![vec![]; lines.len()];
    let run = |from: usize, sign| from + lines[from..].iter().take_while(|l| l.0 == sign).count();
    let mut i = 0;
    while i < lines.len() {
        let (a, b) = (run(i, '-'), run(run(i, '-'), '+'));
        for (old, new) in (i..a).zip(a..b) {
            (out[old], out[new]) = changed(&lines[old].1, &lines[new].1);
        }
        i = b.max(i + 1);
    }
    out
}

/// Names and numbers, spaces, and every other character by itself.
fn pieces(line: &str) -> Vec<&str> {
    let kind = |c: char| if c.is_alphanumeric() || c == '_' { 1 } else { 2 * u8::from(c.is_whitespace()) };
    let mut out = vec![];
    let (mut from, mut last) = (0, 0);
    for (i, c) in line.char_indices() {
        let k = kind(c);
        if i > 0 && (k == 0 || k != last) {
            out.push(&line[from..i]);
            from = i;
        }
        last = k;
    }
    out.push(&line[from..]);
    out
}

/// What differs in each of two lines. Nothing when they have too little in common to be the same line.
fn changed(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    if old.len().max(new.len()) > LONG {
        return Default::default();
    }
    let (a, b) = (pieces(old), pieces(new));
    let ops = capture_diff_slices(Algorithm::Myers, &a, &b);
    let ink = |p: &[&str]| p.iter().map(|w| w.trim().len()).sum::<usize>();
    let same: usize = ops.iter().filter(|o| matches!(o, DiffOp::Equal { .. })).map(|o| ink(&a[o.old_range()])).sum();
    if 5 * same < 2 * ink(&a).max(ink(&b)) {
        return Default::default();
    }
    let places = |line: &str, words: &[&str], of: &dyn Fn(&DiffOp) -> Range<usize>| {
        let at = |n: usize| words[..n].iter().map(|w| w.len()).sum::<usize>();
        let mut out: Vec<Range<usize>> = vec![];
        for op in ops.iter().filter(|o| !matches!(o, DiffOp::Equal { .. })) {
            let (start, end) = (at(of(op).start), at(of(op).end));
            // the space before a word didn't change
            let said = &line[start..end];
            let r = end - said.trim_start().len()..end;
            match out.last_mut() {
                // two words with only a space between them are one change
                Some(last) if line[last.end..r.start].trim().is_empty() => last.end = r.end,
                _ if r.is_empty() => {}
                _ => out.push(r),
            }
        }
        out
    };
    (places(old, &a, &DiffOp::old_range), places(new, &b, &DiffOp::new_range))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_that_changed() {
        let (old, new) = ("    if lease.age() > MAX {", "    if lease.expired(now) {");
        let (a, b) = changed(old, new);
        let said = |s: &str, r: &[Range<usize>]| r.iter().map(|r| s[r.clone()].to_owned()).collect::<Vec<_>>();
        assert_eq!(said(old, &a), ["age", "> MAX"]);
        assert_eq!(said(new, &b), ["expired", "now"]);
        assert_eq!(changed("one thing", "of a wholly other kind"), (vec![], vec![]));
        assert_eq!(changed("", ""), (vec![], vec![]));
    }
}
