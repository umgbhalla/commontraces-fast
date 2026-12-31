//! Finds words in a session. The raw bytes are swept for a part of the words that JSON can only write in one way,
//! and a place that is found counts only if the text there, decoded, has all of the words in one string.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Mutex, PoisonError};

use ct_core::scan::Raw;
use ct_core::view::{Event, Format, Kind};
use ct_sys::{Matters, matters};
use memchr::memmem::{self, Finder};
use memchr::{memchr, memrchr};

use super::session::{LONGEST_ROW, line_end, line_start, read, read_at};
use super::work::Thing;

const CHUNK: u64 = 1024 * 1024;
const THREADS: u64 = 4;
/// All of a text.
const WHOLE: usize = usize::MAX / 4;

/// What is looked for. Without a capital letter in it, capitals don't matter.
#[derive(Clone, Debug)]
pub struct Query {
    words: String,
    folds: bool,
    /// The longest part of it that is in the raw bytes as it is. Empty when there is none.
    raw: Finder<'static>,
}

/// In small letters. What isn't ASCII stays so, or the sweep of the raw bytes would miss it.
fn fold_char(c: char) -> impl Iterator<Item = char> {
    let keeps = !c.is_ascii() && c.to_lowercase().any(|l| l.is_ascii());
    let small = c.to_lowercase().take(if keeps { 0 } else { 3 });
    keeps.then_some(c).into_iter().chain(small)
}

fn fold(s: &str) -> String {
    if s.is_ascii() { s.to_ascii_lowercase() } else { s.chars().flat_map(fold_char).collect() }
}

/// Whether JSON writes it as itself, whoever writes it.
fn plain(b: u8) -> bool {
    matches!(b, b' '..=b'~') && !b"\"\\/<>&".contains(&b)
}

impl Query {
    /// None when there is nothing to look for.
    #[must_use]
    pub fn new(words: &str) -> Option<Query> {
        if words.trim().is_empty() {
            return None;
        }
        let folds = !words.chars().any(char::is_uppercase);
        let words = if folds { fold(words) } else { words.to_owned() };
        let raw = words.as_bytes().split(|b| !plain(*b)).max_by_key(|r| r.len()).unwrap_or_default();
        Some(Query { raw: Finder::new(raw).into_owned(), folds, words })
    }

    fn fits(&self, s: &str) -> bool {
        let s: Cow<str> = if self.folds { fold(s).into() } else { s.into() };
        memmem::find(s.as_bytes(), self.words.as_bytes()).is_some()
    }

    /// Where it is in a string.
    #[must_use]
    pub fn places(&self, s: &str) -> Vec<Range<usize>> {
        let n = self.words.len();
        if !self.folds || s.is_ascii() {
            let s: Cow<str> = if self.folds { fold(s).into() } else { s.into() };
            return memmem::find_iter(s.as_bytes(), &self.words).map(|i| i..i + n).collect();
        }
        // where each byte of the small letters came from
        let (mut small, mut from) = (String::new(), Vec::new());
        for (i, c) in s.char_indices() {
            for l in fold_char(c) {
                small.push(l);
                from.resize(small.len(), i..i + c.len_utf8());
            }
        }
        memmem::find_iter(small.as_bytes(), &self.words).map(|i| from[i].start..from[i + n - 1].end).collect()
    }

    /// Whether it is in what an event says, as it is shown.
    #[must_use]
    pub fn in_event(&self, e: &Event) -> bool {
        if e.kind != Kind::Call {
            return self.fits(&e.text);
        }
        let input = Raw::of(e.text.as_bytes()).filter(|v| v.is_dict());
        self.fits(&e.tool)
            || input.map_or_else(
                || self.fits(&e.text),
                |v| {
                    v.entries().any(|(key, v)| {
                        self.fits(&key)
                            || if v.is_str() {
                                self.fits(&v.string())
                            } else {
                                self.fits(&String::from_utf8_lossy(v.source()))
                            }
                    })
                },
            )
    }

    /// Whether a row may have it. False is certain.
    #[must_use]
    pub fn may_be_in(&self, raw: &[u8]) -> bool {
        let find = |b: &[u8]| self.raw.find(b).is_some();
        self.raw.needle().is_empty() || if self.folds { find(&raw.to_ascii_lowercase()) } else { find(raw) }
    }

    /// The events of a row that have it.
    pub fn in_row(&self, format: Format, role: &str, raw: &[u8], start: u64, hits: &mut Vec<Thing>) {
        let events = format.events(raw, role, WHOLE);
        hits.extend(events.iter().enumerate().filter(|(_, e)| self.in_event(e)).map(|(n, _)| (start, n)));
    }

    /// Look through a file from its end, up to size. give gets what was found in one part after the other, and how
    /// many bytes are left. The parts are in order, though a row can be longer than one.
    pub fn in_file(
        &self,
        file: &File,
        format: Format,
        rows: Range<u64>,
        stop: &(impl Fn() -> bool + Sync),
        mut give: impl FnMut(Vec<Thing>, u64),
    ) -> std::io::Result<()> {
        let all = rows.end.saturating_sub(rows.start);
        let parts = all.div_ceil(CHUNK);
        let (next, looked) = (AtomicU64::new(0), Mutex::new(HashSet::new()));
        let work = |to: std::sync::mpsc::Sender<_>| {
            let mut buffers = Buffers::default();
            loop {
                let n = next.fetch_add(1, Ordering::Relaxed);
                if n >= parts || stop() {
                    return;
                }
                let hi = rows.end - n * CHUNK;
                let lo = hi.saturating_sub(CHUNK).max(rows.start);
                let part = Part { file, format, rows: &rows, lo, hi, looked: &looked };
                if to.send((n, self.in_part(&part, &mut buffers))).is_err() {
                    return;
                }
            }
        };
        std::thread::scope(|scope| {
            let (to, from) = channel();
            for _ in 0..THREADS.min(parts) {
                let (to, work) = (to.clone(), &work);
                scope.spawn(move || {
                    matters(Matters::Later);
                    work(to);
                });
            }
            drop(to);
            let (mut waiting, mut due) = (BTreeMap::new(), 0);
            for (n, found) in from {
                waiting.insert(n, found?);
                while let Some(hits) = waiting.remove(&due) {
                    due += 1;
                    give(hits, all.saturating_sub(due * CHUNK));
                }
            }
            Ok(())
        })
    }

    /// Whether it is anywhere in some rows of a file. They are looked through on this thread, from the end, until it is.
    pub(super) fn is_in(
        &self,
        file: &File,
        format: Format,
        rows: Range<u64>,
        buffers: &mut Buffers,
        stop: &(impl Fn() -> bool + Sync),
    ) -> std::io::Result<bool> {
        let (looked, mut hi) = (Mutex::new(HashSet::new()), rows.end);
        while hi > rows.start && !stop() {
            let lo = hi.saturating_sub(CHUNK).max(rows.start);
            let part = Part { file, format, rows: &rows, lo, hi, looked: &looked };
            if !self.in_part(&part, buffers)?.is_empty() {
                return Ok(true);
            }
            hi = lo;
        }
        Ok(false)
    }

    /// Whether it is in some whole lines.
    pub(super) fn is_in_lines(&self, format: Format, lines: &[u8], buffers: &mut Buffers) -> bool {
        let mut hits = Vec::new();
        let mut has = |line: &[u8]| {
            self.in_row(format, "", line, 0, &mut hits);
            !hits.is_empty()
        };
        if self.raw.needle().is_empty() {
            return lines.split_inclusive(|b| *b == b'\n').any(has);
        }
        let small = &mut buffers.small;
        if self.folds {
            small.clear();
            small.extend_from_slice(lines);
            small.make_ascii_lowercase();
        }
        let swept: &[u8] = if self.folds { small } else { lines };
        let mut at = 0;
        while let Some(i) = self.raw.find(&swept[at..]).map(|i| at + i) {
            let start = memrchr(b'\n', &lines[..i]).map_or(0, |n| n + 1);
            let end = memchr(b'\n', &lines[i..]).map_or(lines.len(), |n| i + n + 1);
            if has(&lines[start..end]) {
                return true;
            }
            at = end;
        }
        false
    }

    fn in_part(&self, p: &Part, buffers: &mut Buffers) -> std::io::Result<Vec<Thing>> {
        let mut hits = Vec::new();
        let raw = self.raw.needle().len();
        // enough of what comes next for a match that starts in this part
        let end = p.rows.end.min(p.hi + raw.max(1) as u64 - 1);
        let b = &mut buffers.read;
        b.resize((end - p.lo) as usize, 0);
        let mut n = 0;
        while n < b.len() {
            match read_at(p.file, &mut b[n..], p.lo + n as u64) {
                Ok(0) => break,
                Ok(more) => n += more,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        b.truncate(n);
        let mut look = |b: &[u8], start: u64, end: u64| -> std::io::Result<()> {
            // a long row is in many parts, and is looked into once
            if !p.looked.lock().unwrap_or_else(PoisonError::into_inner).insert(start) {
                return Ok(());
            }
            let inside = start >= p.lo && end <= p.lo + b.len() as u64;
            let row = if inside {
                Cow::Borrowed(&b[(start - p.lo) as usize..(end - p.lo) as usize])
            } else {
                read(p.file, start, end.min(start + LONGEST_ROW))?.into()
            };
            self.in_row(p.format, "", &row, start, &mut hits);
            Ok(())
        };
        let ends = |b: &[u8], at: usize| match memchr(b'\n', &b[at..]) {
            Some(i) => Ok(p.lo + (at + i) as u64 + 1),
            None => line_end(p.file, p.lo + at as u64, p.rows.end),
        };
        if raw == 0 {
            // every row that starts in this part
            let mut start = if p.lo == p.rows.start { p.lo } else { line_end(p.file, p.lo - 1, p.rows.end)? };
            while start < p.hi {
                let end = ends(b, (start - p.lo) as usize)?;
                look(b, start, end)?;
                start = end;
            }
            return Ok(hits);
        }
        let small = &mut buffers.small;
        if self.folds {
            small.clear();
            small.extend_from_slice(b);
            small.make_ascii_lowercase();
        }
        let swept: &[u8] = if self.folds { small } else { b };
        let mut at = 0;
        while let Some(i) = self.raw.find(&swept[at..]).map(|i| at + i).filter(|i| p.lo + (*i as u64) < p.hi) {
            let start = match memrchr(b'\n', &b[..i]) {
                Some(n) => p.lo + n as u64 + 1,
                None if p.lo == p.rows.start => p.lo,
                None => line_start(p.file, p.lo + i as u64 + 1)?,
            };
            let end = ends(b, i)?;
            look(b, start, end)?;
            at = (end - p.lo) as usize;
            if at >= swept.len() {
                break;
            }
        }
        Ok(hits)
    }
}

#[derive(Default)]
pub(super) struct Buffers {
    read: Vec<u8>,
    small: Vec<u8>,
}

struct Part<'a> {
    file: &'a File,
    format: Format,
    rows: &'a Range<u64>,
    lo: u64,
    hi: u64,
    /// The rows that some thread has looked into.
    looked: &'a Mutex<HashSet<u64>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn places(q: &str, s: &str) -> Vec<String> {
        Query::new(q).unwrap().places(s).into_iter().map(|r| s[r].to_owned()).collect()
    }

    #[test]
    fn capitals_matter_when_there_is_one() {
        assert_eq!(places("größe", "GRÖßE größe Größe"), ["GRÖßE", "größe", "Größe"]);
        assert_eq!(places("Größe", "GRÖßE größe Größe"), ["Größe"]);
        assert_eq!(places("k", "\u{212A}k İK"), ["k", "K"]);
        assert_eq!(places("aa", "aaaa"), ["aa", "aa"]);
        assert!(Query::new("  ").is_none());
    }

    /// The sweep of the raw bytes finds what a search through all decoded text finds, in every part of the file, for
    /// words with characters that JSON writes in more than one way.
    #[test]
    fn finds_what_a_search_of_the_decoded_text_finds() {
        let mut n = 3_u64;
        let mut next = |most: usize| {
            n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (n >> 33) as usize % most
        };
        let words = [
            "alpha",
            "Beta",
            "say \"hi\"",
            "a/b/c",
            "x < y && z",
            "größe",
            "中文 text",
            "tab\there",
            "C:\\dir",
            "\u{1F600}",
            "nested \\n two",
            "\u{212A}elvin",
            "line\nbreak",
            "tool_use",
            "zz",
        ];
        let (mut text, mut rows) = (String::new(), vec![]);
        for i in 0..700 {
            let mut said = String::new();
            for _ in 0..next(12) + 1 {
                said += words[next(words.len())];
                said += [" ", "", "\n"][next(3)];
            }
            if i % 200 == 7 {
                said += &"long filler ".repeat(90_000 + next(60_000));
                said += "needle at the end";
            }
            let mut quoted = ct_core::json::dumps(
                &said.as_str().into(),
                ct_core::json::Style { ascii: next(2) == 0, ..ct_core::json::Style::PLAIN },
            );
            if next(2) == 0 {
                quoted = quoted.replace('/', "\\/").replace('<', "\\u003c").replace('&', "\\u0026");
            }
            let block = match next(4) {
                0 => format!(
                    "{{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"Bash\",\"input\":{{\"command\":{quoted}}}}}"
                ),
                1 => format!("{{\"type\":\"tool_result\",\"tool_use_id\":\"t\",\"content\":{quoted}}}"),
                _ => format!("{{\"type\":\"text\",\"text\":{quoted}}}"),
            };
            let row = format!(
                "{{\"type\":\"user\",\"uuid\":\"alpha\",\"message\":{{\"role\":\"user\",\"content\":[{block},{{\"type\":\"text\",\"text\":\"zz\"}}]}}}}\n"
            );
            rows.push((text.len() as u64, row.len()));
            text += &row;
        }
        assert!(text.len() as u64 > 3 * CHUNK);
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(text.as_bytes()).unwrap();
        let mut most = 0;
        for q in [
            "alpha",
            "beta",
            "Beta",
            "say \"hi\"",
            "\"",
            "a/b/c",
            "/",
            "y && z",
            "größe",
            "GRÖSSE",
            "中文",
            "tab\there",
            "c:\\dir",
            "\u{1F600}",
            "\\n two",
            "kelvin",
            "\u{212A}",
            "needle at the end",
            "filler needle",
            "zz",
            "bash",
            "tool_use",
            "uuid",
            "none of it",
        ] {
            let query = Query::new(q).unwrap();
            let mut want = vec![];
            for (start, len) in &rows {
                let raw = &text.as_bytes()[*start as usize..*start as usize + len];
                query.in_row(Format::ClaudeCode, "", raw, *start, &mut want);
            }
            let (mut found, mut lefts) = (vec![], vec![]);
            let give = |hits: Vec<Thing>, left| {
                found.extend(hits);
                lefts.push(left);
            };
            query.in_file(&f, Format::ClaudeCode, 0..text.len() as u64, &|| false, give).unwrap();
            assert!(lefts.is_sorted_by(|a, b| a > b) && lefts.last() == Some(&0));
            found.sort_unstable();
            assert_eq!(found, want, "{q}");
            most = most.max(want.len());
            // from the middle on
            let from = rows[350].0;
            let mut found = vec![];
            query.in_file(&f, Format::ClaudeCode, from..text.len() as u64, &|| false, |h, _| found.extend(h)).unwrap();
            found.sort_unstable();
            want.retain(|h| h.0 >= from);
            assert_eq!(found, want, "{q}");
        }
        assert!(most >= 700);
    }
}
