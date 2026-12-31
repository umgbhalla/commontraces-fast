//! Many changes to one file as the one change they come to.
//!
//! The file itself isn't needed: what is known of it is what the changes say. Lines that no change showed are only
//! counted. When a change doesn't fit on what the ones before it left (something else changed the file between them),
//! a new part begins, and the file has a diff for each part.

use std::collections::BTreeMap;

use crate::{ChangeKind, FileChange, Hunk};

/// Lines around a change.
const AROUND: usize = 3;

/// The file as it is after some of the changes.
#[derive(Clone)]
enum Piece {
    /// Lines of the file before the first change: the first one, from 0, and how many.
    Old(usize, usize),
    New(String),
}

#[derive(Clone)]
struct Part {
    pieces: Vec<Piece>,
    /// What is known of the lines before the first change.
    known: BTreeMap<usize, String>,
}

impl Part {
    fn new(empty: bool) -> Part {
        let pieces = if empty { vec![] } else { vec![Piece::Old(0, usize::MAX / 2)] };
        Part { pieces, known: BTreeMap::new() }
    }

    /// None when the hunk doesn't fit.
    fn apply(&mut self, hunk: &Hunk) -> Option<()> {
        let has_old = hunk.lines.iter().any(|l| l.0 != '+');
        // a hunk that only adds names the line it comes after
        let at = if has_old { hunk.old?.checked_sub(1)? } else { hunk.old.unwrap_or(0) };
        let mut rest = std::mem::take(&mut self.pieces).into_iter();
        let (mut before, mut skip, mut next) = (vec![], at, None);
        while skip > 0 {
            match rest.next()? {
                Piece::Old(from, n) if n > skip => {
                    before.push(Piece::Old(from, skip));
                    next = Some(Piece::Old(from + skip, n - skip));
                    skip = 0;
                }
                Piece::Old(from, n) => {
                    before.push(Piece::Old(from, n));
                    skip -= n;
                }
                new @ Piece::New(_) => {
                    before.push(new);
                    skip -= 1;
                }
            }
        }
        for (sign, text) in &hunk.lines {
            if *sign == '+' {
                before.push(Piece::New(text.clone()));
                continue;
            }
            match next.take().or_else(|| rest.next())? {
                Piece::Old(from, n) => {
                    if self.known.entry(from).or_insert_with(|| text.clone()) != text {
                        return None;
                    }
                    next = (n > 1).then_some(Piece::Old(from + 1, n - 1));
                    if *sign == ' ' {
                        before.push(Piece::Old(from, 1));
                    }
                }
                Piece::New(has) if has == *text => {
                    if *sign == ' ' {
                        before.push(Piece::New(has));
                    }
                }
                Piece::New(_) => return None,
            }
        }
        before.extend(next);
        before.extend(rest);
        self.pieces = before;
        Some(())
    }

    fn change(&self, c: &FileChange) -> Option<Part> {
        let mut after = self.clone();
        // from the end, so that the numbers of the others still hold
        let mut hunks: Vec<&Hunk> = c.hunks.iter().collect();
        hunks.sort_by_key(|h| std::cmp::Reverse(h.old));
        hunks.into_iter().try_for_each(|h| after.apply(h))?;
        Some(after)
    }

    fn hunks(&self) -> Vec<Hunk> {
        let mut rows: Vec<Row> = vec![];
        let (mut old, mut new) = (0, 0);
        // lines that were taken out and put in at one place: what is the same on both ends is no change
        let mut added: Vec<String> = vec![];
        let settle = |rows: &mut Vec<Row>, added: &mut Vec<String>, from: usize, to: usize, new: usize| {
            let out: Vec<&String> = (from..to).map_while(|i| self.known.get(&i)).collect();
            let start = new - added.len();
            let same = out.iter().zip(added.iter()).take_while(|(a, b)| **a == *b).count();
            let most = out.len().min(added.len()) - same;
            let after = out.iter().rev().zip(added.iter().rev()).take(most).take_while(|(a, b)| **a == *b).count();
            let (outs, adds) = (out.len() - after, added.len() - after);
            rows.extend((0..same).map(|i| (' ', out[i].clone(), from + i, start + i)));
            rows.extend((same..outs).map(|i| ('-', out[i].clone(), from + i, start + same)));
            rows.extend((same..adds).map(|i| ('+', added[i].clone(), from + outs, start + i)));
            rows.extend((0..after).map(|i| (' ', out[outs + i].clone(), from + outs + i, start + adds + i)));
            added.clear();
        };
        for p in &self.pieces {
            match p {
                Piece::New(text) => {
                    added.push(text.clone());
                    new += 1;
                }
                Piece::Old(from, n) => {
                    settle(&mut rows, &mut added, old, *from, new);
                    for (i, text) in self.known.range(*from..from + n) {
                        rows.push((' ', text.clone(), *i, new + i - from));
                    }
                    (old, new) = (from + n, new + n);
                }
            }
        }
        let end = self.known.keys().next_back().map_or(0, |k| k + 1);
        settle(&mut rows, &mut added, old, end.max(old), new);
        in_hunks(rows)
    }
}

/// ' ', '-' or '+', the line, and its place in the file before and after.
type Row = (char, String, usize, usize);

/// Only what changed, with a few lines around it.
fn in_hunks(rows: Vec<Row>) -> Vec<Hunk> {
    let changed: Vec<usize> = rows.iter().enumerate().filter(|(_, r)| r.0 != ' ').map(|(i, _)| i).collect();
    let near = |i: usize| {
        let at = changed.partition_point(|c| *c < i);
        let close = |c: Option<&usize>| {
            // rows that lie together, and not only follow each other in what is known
            c.is_some_and(|c| c.abs_diff(i) <= AROUND && rows[*c].2.abs_diff(rows[i].2) <= AROUND + c.abs_diff(i))
        };
        close(changed.get(at)) || close(at.checked_sub(1).and_then(|a| changed.get(a)))
    };
    let keep: Vec<bool> = (0..rows.len()).map(near).collect();
    let mut out: Vec<Hunk> = vec![];
    let mut expected = None;
    for ((sign, text, old, new), keep) in rows.into_iter().zip(keep) {
        if !keep {
            expected = None;
            continue;
        }
        let fits = expected.is_some_and(|(o, n)| (sign == '+' || o == old) && (sign == '-' || n == new));
        if !fits {
            out.push(Hunk { old: Some(old + 1), new: Some(new + 1), lines: vec![] });
        }
        let last = expected.filter(|_| fits).unwrap_or((old, new));
        expected = Some((last.0 + usize::from(sign != '+'), last.1 + usize::from(sign != '-')));
        if let Some(h) = out.last_mut() {
            h.lines.push((sign, text));
        }
    }
    out
}

/// What some changes to one file come to, in the order they were made. None when they come to nothing.
#[must_use]
pub fn combine(changes: &[&FileChange]) -> Option<FileChange> {
    let (first, last) = (changes.first()?, changes.last()?);
    let created = first.kind == ChangeKind::Added;
    if created && last.kind == ChangeKind::Deleted && changes.len() > 1 {
        return None;
    }
    let mut hunks = vec![];
    let mut part: Option<Part> = None;
    let mut cut = false;
    for c in changes {
        cut |= c.cut;
        if c.hunks.is_empty() {
            continue;
        }
        let new_file = c.kind == ChangeKind::Added;
        if new_file && created {
            // made again: what it was before is gone
            hunks.clear();
            part = None;
        }
        if let Some(next) = part.as_ref().filter(|_| !new_file).and_then(|p| p.change(c)) {
            part = Some(next);
            continue;
        }
        hunks.extend(part.take().map(|p| p.hunks()).unwrap_or_default());
        part = Part::new(new_file).change(c);
        if part.is_none() {
            // without numbers it stands by itself
            hunks.extend(c.hunks.iter().cloned());
        }
    }
    hunks.extend(part.map(|p| p.hunks()).unwrap_or_default());
    let count = |sign: char| hunks.iter().flat_map(|h| &h.lines).filter(|l| l.0 == sign).count();
    let (mut added, mut removed) = (count('+'), count('-'));
    let kind = match last.kind {
        ChangeKind::Deleted => ChangeKind::Deleted,
        _ if created => ChangeKind::Added,
        _ => ChangeKind::Changed,
    };
    let moved = changes.iter().rev().find_map(|c| c.moved.clone()).filter(|m| *m != first.path);
    if hunks.is_empty() {
        // nothing but the counts, or nothing at all
        added = changes.iter().map(|c| if c.hunks.is_empty() { c.added } else { 0 }).sum();
        removed = changes.iter().map(|c| if c.hunks.is_empty() { c.removed } else { 0 }).sum();
        let empty = kind == ChangeKind::Changed && moved.is_none() && added + removed == 0 && !cut;
        if empty && changes.iter().any(|c| !c.hunks.is_empty()) {
            return None;
        }
    }
    Some(FileChange { path: first.path.clone(), moved, kind, hunks, added, removed, cut })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::hunks;

    fn change(diff: &str) -> FileChange {
        FileChange { path: "a".into(), hunks: hunks(diff), ..FileChange::default() }
    }

    fn shown(c: &FileChange) -> String {
        let hunk = |h: &Hunk| {
            let lines: String = h.lines.iter().map(|(s, t)| format!("{s}{t}\n")).collect();
            format!("@@ -{} +{} @@\n{lines}", h.old.unwrap(), h.new.unwrap())
        };
        c.hunks.iter().map(hunk).collect()
    }

    #[test]
    fn two_changes_are_one() {
        let a = change("@@ -10,3 +10,4 @@\n a\n-b\n+B\n+C\n d\n");
        // over what the first one put in, and before it
        let b = change("@@ -2,2 +2,1 @@\n x\n-y\n@@ -11,2 +10,2 @@\n B\n-C\n+c\n");
        let c = combine(&[&a, &b]).unwrap();
        assert_eq!(shown(&c), "@@ -2 +2 @@\n x\n-y\n@@ -10 +9 @@\n a\n-b\n+B\n+c\n d\n");
        assert_eq!((c.added, c.removed, c.kind), (2, 2, ChangeKind::Changed));
    }

    #[test]
    fn what_was_put_back_is_no_change() {
        let a = change("@@ -5 +5 @@\n-one\n+two\n");
        let b = change("@@ -5 +5 @@\n-two\n+one\n");
        assert_eq!(combine(&[&a, &b]), None);
        let mut created = change("@@ -0,0 +1,2 @@\n+x\n+y\n");
        created.kind = ChangeKind::Added;
        let more = change("@@ -2 +2,2 @@\n-y\n+z\n+w\n");
        let c = combine(&[&created, &more]).unwrap();
        assert_eq!((shown(&c).as_str(), c.kind), ("@@ -1 +1 @@\n+x\n+z\n+w\n", ChangeKind::Added));
        let gone = FileChange { kind: ChangeKind::Deleted, ..change("") };
        assert_eq!(combine(&[&created, &gone]), None);
        let again = FileChange { kind: ChangeKind::Added, ..change("@@ -0,0 +1 @@\n+q\n") };
        assert_eq!(shown(&combine(&[&created, &more, &again]).unwrap()), "@@ -1 +1 @@\n+q\n");
    }

    #[test]
    fn a_change_that_does_not_fit_begins_a_new_part() {
        let a = change("@@ -5,2 +5,2 @@\n k\n-one\n+two\n");
        let b = change("@@ -5,2 +5,2 @@\n other\n-two\n+three\n");
        let c = combine(&[&a, &b]).unwrap();
        assert_eq!(shown(&c), "@@ -5 +5 @@\n k\n-one\n+two\n@@ -5 +5 @@\n other\n-two\n+three\n");
        let bare = FileChange { hunks: vec![Hunk { lines: vec![('+', "q".into())], ..Hunk::default() }], ..a.clone() };
        assert_eq!(combine(&[&bare, &a]).unwrap().added, 2);
    }

    /// Random changes to a random file: what they come to turns the first file into the last.
    #[test]
    fn it_turns_the_first_file_into_the_last() {
        let mut seed = 7u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize % n
        };
        for _ in 0..300 {
            let first: Vec<String> = (0..next(30) + 1).map(|_| next(5).to_string()).collect();
            let mut file = first.clone();
            let mut changes = vec![];
            for _ in 0..next(6) + 1 {
                let at = next(file.len() + 1);
                let n = next(4).min(file.len() - at);
                let put: Vec<String> = (0..next(4)).map(|_| next(5).to_string()).collect();
                let (a, b) = (at.saturating_sub(2), (at + n + 2).min(file.len()));
                let line = |s: char| move |t: &String| (s, t.clone());
                let mut lines: Vec<_> = file[a..at].iter().map(line(' ')).collect();
                lines.extend(file[at..at + n].iter().map(line('-')));
                lines.extend(put.iter().map(line('+')));
                lines.extend(file[at + n..b].iter().map(line(' ')));
                let old = if lines.iter().any(|l| l.0 != '+') { a + 1 } else { a };
                file.splice(at..at + n, put);
                if lines.iter().any(|l| l.0 != ' ') {
                    let hunk = Hunk { old: Some(old), new: Some(old), lines };
                    changes.push(FileChange { hunks: vec![hunk], ..FileChange::default() });
                }
            }
            let Some(all) = combine(&changes.iter().collect::<Vec<_>>()) else {
                assert_eq!(first, file);
                continue;
            };
            let (mut made, mut at) = (vec![], 0);
            for h in &all.hunks {
                let start = h.old.unwrap() - 1;
                made.extend_from_slice(&first[at..start]);
                assert_eq!(made.len() + 1, h.new.unwrap(), "{all:?}");
                at = start;
                for (sign, text) in &h.lines {
                    if *sign != '+' {
                        assert_eq!(first[at], *text);
                        at += 1;
                    }
                    if *sign != '-' {
                        made.push(text.clone());
                    }
                }
            }
            made.extend_from_slice(&first[at..]);
            assert_eq!(made, file, "{first:?} {all:?}");
        }
    }
}
