//! One open session, read by rows from any place in it. A file is read with pread into buffers of our own, from its
//! end backwards, and only as much as is asked for. In a database the keys of its rows are read, and then the rows
//! that are asked for. A session that is one JSON document is read whole.

use std::borrow::Cow;
use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use ct_core::scan::Raw;
use ct_core::view::{Event, Format, Kind};
use memchr::{memchr, memchr_iter, memrchr};

use super::catalog::Stamp;
use super::search::Query;
use super::work::Thing;
use crate::guard::trip;
use crate::sqlite;

/// What is read at once.
const CHUNK: u64 = 256 * 1024;
/// How much of a file is looked at for its format.
pub(super) const FORMAT_HEAD: usize = CHUNK as usize;
const BIG_CHUNK: u64 = 1024 * 1024;
/// The most of one row that is read. The rest of a longer one isn't shown.
pub(super) const LONGEST_ROW: u64 = 64 * 1024 * 1024;
/// How much of each text is read at first.
pub const FIRST: usize = 16 * 1024;
/// How many things to show are read in one go, and how many rows are looked through for them.
const ENOUGH: usize = 80;
const MOST_ROWS: usize = 4000;

/// One row of a session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    /// Where it starts: a byte offset in a file, or its number.
    pub start: u64,
    pub end: u64,
    pub events: Vec<Event>,
    /// Why there are no events, when something is wrong with it.
    pub trouble: Option<Trouble>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    NotJson,
    /// The end of the file, without a line end. It is whole JSON, so it is shown.
    Unterminated,
}

/// Rows that stand together, and the place they cover.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Window {
    pub rows: Vec<Row>,
    pub start: u64,
    pub end: u64,
}

enum Body {
    File { file: File, format: Format },
    Rows(Arc<Vec<sqlite::DbRow>>),
    Paged(Box<sqlite::Paged>),
}

pub struct Session {
    body: Body,
    /// Where its last whole row ends.
    pub size: u64,
    /// The file as it was when it was last looked at. None for a database.
    pub stamp: Option<Stamp>,
    name: String,
    /// The database and its log as they were when it was read.
    database: Option<(Option<Stamp>, Option<Stamp>)>,
    /// Whether the database was written to just now. What was written may not be visible yet: its log is written
    /// first.
    pub unsettled: bool,
    /// A hash of the bytes before size: when they change, the file isn't the one that was read.
    before: u64,
    /// Whether enough lines were there to know the format for good.
    settled: bool,
    /// The end without a line end that has been given: how far it went.
    loose: u64,
}

/// What has happened to an open session.
#[derive(Debug, PartialEq)]
pub enum News {
    Nothing,
    /// There are more rows: where each starts, and how many things they show.
    Grown {
        starts: Vec<u64>,
        things: usize,
    },
    /// The end has no line end, and nothing has been written for a while.
    Loose(Row),
    /// Rows that were there have changed, and there may be more: how many things those show. Only in a database.
    Changed {
        things: usize,
    },
    /// It isn't the session that was read any more: it was cut, replaced or rewritten.
    Other,
    /// There is no such file just now.
    Gone,
}

/// How long a file is left alone before its end is shown without a line end.
const QUIET: i64 = 1_000_000_000;
/// How many bytes are remembered of what comes before the end.
const TRACE: u64 = 64;

#[cfg(unix)]
pub(super) fn read_at(file: &File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, at)
}
#[cfg(windows)]
pub(super) fn read_at(file: &File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, at)
}

/// The bytes from start to end, or fewer where the file has become shorter.
pub(super) fn read(file: &File, start: u64, end: u64) -> std::io::Result<Vec<u8>> {
    let mut out = vec![0; usize::try_from(end.saturating_sub(start)).unwrap_or(0)];
    let mut got = 0;
    while got < out.len() {
        match read_at(file, &mut out[got..], start + got as u64) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    out.truncate(got);
    Ok(out)
}

/// The start of the line that holds the byte before at.
pub(super) fn line_start(file: &File, at: u64) -> std::io::Result<u64> {
    let mut hi = at.saturating_sub(1); // its own line end doesn't count
    while hi > 0 {
        let lo = hi.saturating_sub(BIG_CHUNK);
        if let Some(i) = memrchr(b'\n', &read(file, lo, hi)?) {
            return Ok(lo + i as u64 + 1);
        }
        hi = lo;
    }
    Ok(0)
}

/// Where the line that starts at at ends, after its line end.
pub(super) fn line_end(file: &File, at: u64, size: u64) -> std::io::Result<u64> {
    let mut lo = at;
    while lo < size {
        let b = read(file, lo, (lo + BIG_CHUNK).min(size))?;
        if let Some(i) = memchr(b'\n', &b) {
            return Ok(lo + i as u64 + 1);
        }
        if b.is_empty() {
            break;
        }
        lo += b.len() as u64;
    }
    Ok(size)
}

/// How long ago a time was, in nanoseconds.
fn since(then: i64) -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    now.map_or(0, |d| d.as_nanos() as i64).saturating_sub(then)
}

pub(super) fn trace(file: &File, at: u64) -> std::io::Result<u64> {
    Ok(super::catalog::hash(&read(file, at.saturating_sub(TRACE), at)?))
}

/// The format a file's first lines show, and whether there are enough of them to know.
pub(super) fn format_of(head: &[u8]) -> (Option<Format>, bool) {
    const LINES: usize = 50;
    let found = head.split(|b| *b == b'\n').take(LINES).filter_map(Format::of_line).min();
    (found, memchr_iter(b'\n', head).nth(LINES).is_some() || head.len() as u64 >= CHUNK)
}

fn database_state(path: &str) -> (Option<Stamp>, Option<Stamp>) {
    let of = |p: &str| std::fs::metadata(p).ok().map(|m| Stamp::of(&m));
    (of(path), of(&format!("{path}-wal")))
}

/// Whether a database was written to so short a time ago that a reader may not see all of it.
fn is_new(now: &(Option<Stamp>, Option<Stamp>)) -> bool {
    let last = [now.0, now.1].into_iter().flatten().map(|s| s.mtime).max();
    last.is_some_and(|at| since(at) < 250_000_000)
}

fn row(format: Format, role: &str, bytes: &[u8], start: u64, end: u64, most: usize) -> Row {
    let events = format.events(bytes, role, most);
    let json = Raw::of(bytes).is_none_or(|r| r.is_dict() || r.is_list());
    Row { start, end, events, trouble: (!json).then_some(Trouble::NotJson) }
}

/// How many things a row shows.
fn shown(r: &Row) -> usize {
    r.events.len() + usize::from(r.trouble.is_some())
}

impl Session {
    /// Open one, as sources::Session names it. An error is in words.
    pub fn open(name: &str) -> Result<Session, String> {
        trip("open", name);
        let (path, id) = sqlite::split_ref(name);
        let at = Path::new(path);
        let words = |e: &dyn std::fmt::Display| format!("It can't be read: {e}");
        if sqlite::is_database(at) {
            let harness = sqlite::Harness::of(at).ok_or("It is a database, and not one ct knows")?;
            let database = Some(database_state(path));
            let paged = match sqlite::Paged::open(harness, at, id) {
                Err(e) if e.is_busy() => return Err(words(&e)),
                p => p.ok().flatten(),
            };
            let body = if let Some(p) = paged {
                Body::Paged(p.into())
            } else {
                // of a kind that is read whole, or laid out in a way that has no keys
                let mut rows = Vec::new();
                harness.rows(at, id, |r| rows.push(r)).map_err(|e| words(&e))?;
                Body::Rows(rows.into())
            };
            let unsettled = database.as_ref().is_some_and(is_new);
            return Ok(Session { database, unsettled, ..Session::new(name, body, 0, None) });
        }
        let file = File::open(at).map_err(|e| words(&e))?;
        let stamp = Stamp::of(&file.metadata().map_err(|e| words(&e))?);
        Self::of_file(name, file, stamp).map_err(|e| words(&e))
    }

    /// A session's rows that were made here: the cleaned view. There is nothing to follow.
    #[must_use]
    pub fn made(name: &str, rows: Arc<Vec<sqlite::DbRow>>) -> Session {
        Session::new(name, Body::Rows(rows), 0, None)
    }

    /// Another handle on it, for a thread of its own.
    pub fn another(&self) -> Result<Session, String> {
        match &self.body {
            Body::Rows(rows) => Ok(Session::new(&self.name, Body::Rows(Arc::clone(rows)), 0, None)),
            _ => Session::open(&self.name),
        }
    }

    fn new(name: &str, body: Body, size: u64, stamp: Option<Stamp>) -> Session {
        let size = match &body {
            Body::Rows(rows) => rows.len() as u64,
            Body::Paged(p) => p.keys.len() as u64,
            Body::File { .. } => size,
        };
        Session {
            body,
            size,
            stamp,
            name: name.into(),
            database: None,
            unsettled: false,
            before: 0,
            settled: true,
            loose: 0,
        }
    }

    fn of_file(name: &str, file: File, stamp: Stamp) -> std::io::Result<Session> {
        let len = stamp.size;
        let head = read(&file, 0, len.min(CHUNK))?;
        let (found, settled) = format_of(&head);
        // One line, or a first line that isn't JSON by itself: maybe all of it is one document.
        let document = match memchr(b'\n', &head) {
            Some(i) => i as u64 + 1 == len || !whole(&head[..i]),
            None => line_end(&file, 0, len)? == len,
        };
        if document && len <= 4 * LONGEST_ROW {
            let all = read(&file, 0, len)?;
            if let Some((format, places)) = Some(&all).filter(|all| whole(all)).and_then(|a| Format::of_document(a)) {
                let row =
                    |p: std::ops::Range<usize>| sqlite::DbRow { format, role: String::new(), data: all[p].to_vec() };
                let rows: Vec<_> = places.into_iter().map(row).collect();
                return Ok(Session::new(name, Body::Rows(rows.into()), 0, Some(stamp)));
            }
        }
        // the end of the last whole line
        let size = if len == 0 || read(&file, len - 1, len)? == b"\n" { len } else { line_start(&file, len)? };
        let format = match found {
            Some(f) => f,
            None => {
                let tail = read(&file, size.saturating_sub(CHUNK), size)?;
                tail.split(|b| *b == b'\n').filter_map(Format::of_line).min().unwrap_or(Format::OpenAi)
            }
        };
        let before = trace(&file, size)?;
        Ok(Session { before, settled, ..Session::new(name, Body::File { file, format }, size, Some(stamp)) })
    }

    /// The last rows.
    pub fn tail(&self) -> std::io::Result<Window> {
        self.before(self.size)
    }

    /// The rows from at on, if at is still where a row starts.
    pub fn again(&self, at: u64) -> std::io::Result<Option<Window>> {
        let starts = match &self.body {
            Body::Rows(_) | Body::Paged(_) => at < self.size,
            Body::File { file, .. } => at < self.size && (at == 0 || read(file, at - 1, at)? == b"\n"),
        };
        if starts { self.after(at).map(Some) } else { Ok(None) }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The file, for reading all of it elsewhere, and what ties a result to its call in it.
    #[must_use]
    pub fn file(&self) -> Option<(File, Format)> {
        match &self.body {
            Body::File { file, format } => Some((file.try_clone().ok()?, *format)),
            Body::Rows(_) | Body::Paged(_) => None,
        }
    }

    /// A row by its number, where rows have numbers, as it is stored.
    fn stored(&self, n: u64) -> std::io::Result<Option<Cow<'_, sqlite::DbRow>>> {
        let n = usize::try_from(n).unwrap_or(usize::MAX);
        match &self.body {
            Body::Rows(rows) => Ok(rows.get(n).map(Cow::Borrowed)),
            Body::Paged(p) => Ok(p.get(n).map_err(std::io::Error::other)?.map(Cow::Owned)),
            Body::File { .. } => Ok(None),
        }
    }

    fn numbered(&self, n: u64, most: usize) -> std::io::Result<Row> {
        let missing = Row { start: n, end: n + 1, ..Row::default() };
        Ok(self.stored(n)?.map_or(missing, |r| row(r.format, &r.role, &r.data, n, n + 1, most)))
    }

    /// What a query is found in, among the rows from one to another, the last ones first. Only where rows have
    /// numbers: a file is searched as a whole.
    pub fn search_rows(
        &self,
        rows: std::ops::Range<u64>,
        q: &Query,
        stop: &impl Fn() -> bool,
        mut give: impl FnMut(Vec<Thing>, u64),
    ) -> std::io::Result<()> {
        const SOME: u64 = 64;
        let mut hi = rows.end;
        while hi > rows.start && !stop() {
            let lo = hi.saturating_sub(SOME).max(rows.start);
            let mut hits = vec![];
            for n in lo..hi {
                if let Some(r) = self.stored(n)?.filter(|r| q.may_be_in(&r.data)) {
                    q.in_row(r.format, &r.role, &r.data, n, &mut hits);
                }
            }
            hi = lo;
            give(hits, hi - rows.start);
        }
        Ok(())
    }

    /// The result of a call that starts at from, among rows that start at these places, or in any that a database
    /// has. The first one is the one.
    pub fn result(&self, call: &str, from: u64, places: &[u64]) -> std::io::Result<Option<(u64, Event)>> {
        let is_it = |e: &Event| e.kind == Kind::Result && e.call == call;
        match &self.body {
            Body::Rows(_) | Body::Paged(_) => {
                let find = memchr::memmem::Finder::new(call);
                for i in from..self.size {
                    if let Some(r) = self.stored(i)?.filter(|r| find.find(&r.data).is_some())
                        && let Some(e) = r.format.events(&r.data, &r.role, FIRST).into_iter().find(is_it)
                    {
                        return Ok(Some((i, e)));
                    }
                }
            }
            Body::File { file, .. } => {
                for at in places.iter().filter(|p| **p >= from) {
                    let start = line_start(file, at + 1)?;
                    let end = line_end(file, start, self.size)?;
                    if let Some(e) = self.row(start, end, FIRST)?.events.into_iter().find(is_it) {
                        return Ok(Some((start, e)));
                    }
                }
            }
        }
        Ok(None)
    }

    /// The next row the person wrote, from at on or before it: the rows from there on. stop ends the search.
    pub fn mine(&self, at: u64, down: bool, stop: impl Fn() -> bool) -> std::io::Result<Option<Window>> {
        let user = memchr::memmem::Finder::new(b"\"user");
        let hit = |r: &Row| r.events.iter().any(|e| e.kind == Kind::User && !by_harness(e));
        let mut at = at;
        while !stop() && if down { at < self.size } else { at > 0 } {
            let start = match &self.body {
                Body::Rows(_) | Body::Paged(_) => {
                    at = if down { at + 1 } else { at - 1 };
                    let i = if down { at - 1 } else { at };
                    hit(&self.numbered(i, 200)?).then_some(i)
                }
                Body::File { file, format } => {
                    // whole lines, from a chunk's or one long one's
                    let (lo, hi) = if down {
                        let hi = (at + BIG_CHUNK).min(self.size);
                        (at, if hi == self.size { hi } else { line_start(file, hi)?.max(at) })
                    } else {
                        let lo = at.saturating_sub(BIG_CHUNK);
                        (if lo == 0 { 0 } else { line_end(file, lo, at)? }, at)
                    };
                    let (lo, hi) = match (lo < hi, down) {
                        (true, _) => (lo, hi),
                        (false, true) => (at, line_end(file, at, self.size)?),
                        (false, false) => (line_start(file, at)?, at),
                    };
                    let b = read(file, lo, hi.min(lo + LONGEST_ROW))?;
                    at = if down { hi } else { lo };
                    let is_mine = |l: &&[u8]| user.find(l).is_some() && hit(&row(*format, "", l, 0, 0, 200));
                    let mut lines = b.split_inclusive(|c| *c == b'\n');
                    let l = if down { lines.find(is_mine) } else { lines.rfind(is_mine) };
                    l.map(|l| lo + (l.as_ptr() as usize - b.as_ptr() as usize) as u64)
                }
            };
            if let Some(start) = start {
                return self.after(start).map(Some);
            }
        }
        Ok(None)
    }

    /// Look at the file again, and take in what was added to it.
    pub fn follow(&mut self) -> std::io::Result<News> {
        if self.database.is_none() && self.stamp.is_none() {
            return Ok(News::Nothing); // made here
        }
        if let Some(before) = &self.database {
            let path = sqlite::split_ref(&self.name).0;
            let now = database_state(path);
            if now == *before && !self.unsettled {
                return Ok(News::Nothing);
            }
            if now.0.is_none() {
                return Ok(News::Gone);
            }
            self.unsettled = is_new(&now);
            let file = |s: &Option<Stamp>| s.map(|s| (s.dev, s.ino));
            let same_file = file(&now.0) == file(&before.0);
            // one that is busy is read the next time
            if let Body::Paged(p) = &mut self.body
                && same_file
            {
                let Ok(Some(keys)) = p.list() else { return Ok(News::Nothing) };
                self.database = Some(now);
                let old = std::mem::replace(&mut p.keys, keys);
                if old == p.keys {
                    return Ok(News::Nothing);
                }
                let grown = p.keys.starts_with(&old);
                self.size = p.keys.len() as u64;
                let mut things = 0;
                for n in old.len() as u64..self.size {
                    things += shown(&self.numbered(n, 1)?);
                }
                return Ok(if grown { News::Grown { starts: vec![], things } } else { News::Changed { things } });
            }
            let Ok(new) = Session::open(&self.name) else { return Ok(News::Nothing) };
            let news = match (&self.body, &new.body) {
                (Body::Rows(old), Body::Rows(rows)) if rows == old => News::Nothing,
                (Body::Rows(old), Body::Rows(rows)) if rows.starts_with(old.as_slice()) => {
                    let mut things = 0;
                    for n in self.size..new.size {
                        things += shown(&new.numbered(n, 1)?);
                    }
                    News::Grown { starts: vec![], things }
                }
                _ => News::Other,
            };
            *self = Session { unsettled: self.unsettled, ..new };
            return Ok(news);
        }
        let at_path = std::fs::metadata(&self.name).ok().map(|m| Stamp::of(&m));
        let (Some(at_path), Some(seen)) = (at_path, self.stamp) else { return Ok(News::Gone) };
        let Body::File { file, format } = &self.body else {
            return Ok(if at_path == seen { News::Nothing } else { News::Other });
        };
        let now = Stamp::of(&file.metadata()?);
        if (at_path.dev, at_path.ino) != (now.dev, now.ino) || now.size < self.size {
            return Ok(News::Other);
        }
        let waits = now.size > self.size && now.size != self.loose;
        if now == seen && !waits {
            return Ok(News::Nothing);
        }
        if now != seen && now.size <= seen.size {
            return Ok(News::Other); // written to, and not longer
        }
        if trace(file, self.size)? != self.before {
            return Ok(News::Other);
        }
        let (mut starts, mut things, mut at) = (Vec::new(), 0, self.size);
        let mut line = self.size;
        while at < now.size && now != seen {
            let b = read(file, at, (at + BIG_CHUNK).min(now.size))?;
            if b.is_empty() {
                break;
            }
            for i in memchr_iter(b'\n', &b) {
                let end = at + i as u64 + 1;
                starts.push(line);
                // a line that is all in this chunk is looked into; a longer one is one thing
                things += match usize::try_from(line.checked_sub(at).unwrap_or(u64::MAX)) {
                    Ok(from) if from <= i => shown(&row(*format, "", &b[from..=i], line, end, 1)),
                    _ => 1,
                };
                line = end;
            }
            at += b.len() as u64;
        }
        self.stamp = Some(now);
        if line > self.size {
            if !self.settled {
                let (found, settled) = format_of(&read(file, 0, line.min(CHUNK))?);
                if found.is_some_and(|f| f != *format) {
                    return Ok(News::Other);
                }
                self.settled = settled;
            }
            self.before = trace(file, line)?;
            (self.size, self.loose) = (line, 0);
            return Ok(News::Grown { starts, things });
        }
        if waits && since(now.mtime) >= QUIET && now.size - self.size <= LONGEST_ROW {
            self.loose = now.size;
            let last = read(file, self.size, now.size)?;
            if whole(&last) {
                let r = row(*format, "", &last, self.size, now.size, FIRST);
                return Ok(News::Loose(Row { trouble: Some(Trouble::Unterminated), ..r }));
            }
        }
        Ok(News::Nothing)
    }

    /// Read it again after it was found to be another. False when that has to wait: one document that is being
    /// written isn't whole.
    pub fn renew(&mut self) -> Result<bool, String> {
        if self.database.is_some() {
            return Ok(true); // following it has read it
        }
        let new = Session::open(&self.name)?;
        if self.is_document() && !new.is_document() && new.stamp.is_some_and(|s| since(s.mtime) < QUIET) {
            return Ok(false);
        }
        *self = new;
        Ok(true)
    }

    /// Give an end without a line end once more: what was shown of it is gone from the screen.
    pub fn loose_again(&mut self) {
        self.loose = 0;
    }

    /// Whether the results of calls can be found by the calls' ids.
    #[must_use]
    pub fn pairs(&self) -> bool {
        match &self.body {
            Body::Rows(_) | Body::Paged(_) => true,
            Body::File { format, .. } => super::index::key_of(*format).is_some(),
        }
    }

    /// Whether it is one document, which can't be read while it is being written.
    #[must_use]
    pub fn is_document(&self) -> bool {
        self.stamp.is_some() && matches!(self.body, Body::Rows(_))
    }

    /// The first rows.
    pub fn head(&self) -> std::io::Result<Window> {
        self.after(0)
    }

    /// The rows that end where at is, as many as are enough to show.
    pub fn before(&self, at: u64) -> std::io::Result<Window> {
        let at = at.min(self.size);
        let mut w = Window { rows: vec![], start: at, end: at };
        let mut things = 0;
        match &self.body {
            Body::Rows(_) | Body::Paged(_) => {
                while w.start > 0 && things < ENOUGH && w.rows.len() < MOST_ROWS {
                    w.start -= 1;
                    w.rows.push(self.numbered(w.start, FIRST)?);
                    things += w.rows.last().map_or(0, shown);
                }
            }
            Body::File { file, format } => {
                let lo = at.saturating_sub(CHUNK);
                let b = read(file, lo, at)?;
                // starts of the lines that are all in this chunk
                let inner = b.len().saturating_sub(1);
                let mut starts: Vec<usize> = memchr_iter(b'\n', &b[..inner]).map(|i| i + 1).collect();
                if lo == 0 && !b.is_empty() {
                    starts.insert(0, 0);
                }
                let mut end = b.len();
                for start in starts.into_iter().rev() {
                    let r = row(*format, "", &b[start..end], lo + start as u64, lo + end as u64, FIRST);
                    end = start;
                    w.start = r.start;
                    things += shown(&r);
                    w.rows.push(r);
                    if things >= ENOUGH || w.rows.len() >= MOST_ROWS {
                        break;
                    }
                }
                if w.rows.is_empty() && at > 0 {
                    let start = line_start(file, at)?;
                    w.rows.push(self.row(start, at, FIRST)?);
                    w.start = start;
                }
            }
        }
        w.rows.reverse();
        Ok(w)
    }

    /// The rows from at on, as many as are enough to show.
    pub fn after(&self, at: u64) -> std::io::Result<Window> {
        let mut w = Window { rows: vec![], start: at, end: at };
        let mut things = 0;
        match &self.body {
            Body::Rows(_) | Body::Paged(_) => {
                while w.end < self.size && things < ENOUGH && w.rows.len() < MOST_ROWS {
                    w.rows.push(self.numbered(w.end, FIRST)?);
                    things += w.rows.last().map_or(0, shown);
                    w.end += 1;
                }
            }
            Body::File { file, format } => {
                let b = read(file, at, (at + CHUNK).min(self.size))?;
                let mut start = 0;
                for i in memchr_iter(b'\n', &b) {
                    let r = row(*format, "", &b[start..=i], at + start as u64, at + i as u64 + 1, FIRST);
                    start = i + 1;
                    w.end = r.end;
                    things += shown(&r);
                    w.rows.push(r);
                    if things >= ENOUGH || w.rows.len() >= MOST_ROWS {
                        break;
                    }
                }
                if w.rows.is_empty() && at < self.size {
                    let end = line_end(file, at, self.size)?;
                    w.rows.push(self.row(at, end, FIRST)?);
                    w.end = end;
                }
            }
        }
        Ok(w)
    }

    /// One row again, with more of its text.
    pub fn row(&self, start: u64, end: u64, most: usize) -> std::io::Result<Row> {
        Ok(match &self.body {
            Body::Rows(_) | Body::Paged(_) => self.numbered(start, most)?,
            Body::File { file, format } => {
                let b = read(file, start, end.min(start + LONGEST_ROW))?;
                row(*format, "", &b, start, end, most)
            }
        })
    }
}

/// Whether text is one whole JSON value.
pub(super) fn whole(text: &[u8]) -> bool {
    std::str::from_utf8(text).is_ok_and(|t| ct_core::json::loads(t).is_ok())
}

/// Words the harness puts in the person's place.
#[must_use]
pub fn by_harness(e: &Event) -> bool {
    const STARTS: [&str; 10] = [
        "<environment_context>",
        "<environment_details>",
        "<system-reminder>",
        "<user_instructions>",
        "<INSTRUCTIONS>",
        "<permissions instructions>",
        "<command-",
        "<local-command-",
        "<task-notification>",
        "# AGENTS.md instructions for",
    ];
    let text = e.text.trim_start();
    e.aside || (e.kind == Kind::User && STARTS.iter().any(|s| text.starts_with(s)))
}

/// What a list says about a session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Title {
    /// Nobody has looked.
    #[default]
    Unread,
    Text(String),
    /// Nobody has said anything in it.
    Nothing,
    /// It isn't in the part that is read for a list.
    NotYet,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Label {
    pub folder: Option<String>,
    pub title: Title,
}

/// How much of a file is read for its title.
const HEAD: usize = 1024 * 1024;

/// The folder a session ran in, and the first thing the person said. known is a title the harness keeps.
#[must_use]
pub fn label(name: &str, known: Option<&str>) -> Label {
    trip("label", name);
    let first = |events: Vec<Event>| {
        let said = events.into_iter().find(|e| e.kind == Kind::User && !by_harness(e) && !e.text.trim().is_empty());
        said.map(|e| Title::Text(sqlite::title_line(&e.text)))
    };
    let (path, id) = sqlite::split_ref(name);
    let at = Path::new(path);
    if sqlite::is_database(at) {
        let title = known.filter(|t| !t.is_empty()).map(|t| Title::Text(sqlite::title_line(t)));
        let title = title.unwrap_or_else(|| {
            let (mut found, mut read) = (None, false);
            if let Some(h) = sqlite::Harness::of(at) {
                let each = |r: sqlite::DbRow| {
                    if found.is_none() {
                        found = first(r.format.events(&r.data, &r.role, 400));
                    }
                };
                read = h.rows(at, id, each).is_ok();
            }
            found.unwrap_or(if read { Title::Nothing } else { Title::NotYet })
        });
        return Label { folder: sqlite::folder(at, id), title };
    }
    let Ok(file) = File::open(at) else { return Label { folder: None, title: Title::NotYet } };
    let (mut head, mut done, mut out) = (Vec::new(), 0, Label::default());
    let mut formats: Option<Format> = None;
    for upto in [16 * 1024, 64 * 1024, 256 * 1024, HEAD] {
        let Ok(more) = read(&file, head.len() as u64, upto as u64) else { break };
        head.extend(more);
        let ended = head.len() < upto;
        if out.folder.is_none() && upto <= 256 * 1024 {
            out.folder = crate::folders::folder_in(&String::from_utf8_lossy(&head));
        }
        // only lines that are all here: a line that is cut says too little
        let new = memrchr(b'\n', &head[done..]).map_or(done, |i| done + i + 1);
        let end = if ended { head.len() } else { new };
        let lines = || head[done..end].split(|b| *b == b'\n').filter(|l| !l.is_empty());
        formats = lines().take(50).filter_map(Format::of_line).chain(formats).min();
        if let Some(f) = formats
            && let Some(t) = lines().find_map(|l| first(f.events(l, "", 400)))
        {
            out.title = t;
        }
        done = end;
        if ended && out.title == Title::Unread {
            let doc = Some(&head).filter(|h| whole(h)).and_then(|h| Format::of_document(h));
            let said = doc.and_then(|(f, rows)| rows.into_iter().find_map(|r| first(f.events(&head[r], "", 400))));
            out.title = said.unwrap_or(Title::Nothing);
        }
        if ended || (out.title != Title::Unread && (out.folder.is_some() || upto >= 256 * 1024)) {
            break;
        }
    }
    if out.title == Title::Unread {
        out.title = Title::NotYet;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn line(n: usize, size: usize) -> String {
        let text = format!("{n} {}", "é".repeat(size));
        format!("{{\"type\":\"user\",\"uuid\":\"{n}\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}\n")
    }

    fn session(text: &[u8]) -> (tempfile::NamedTempFile, Session) {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(text).unwrap();
        let s = Session::open(f.path().to_str().unwrap()).unwrap();
        (f, s)
    }

    /// Whichever way a file is read through, its rows are the same.
    #[test]
    fn windows_equal_a_full_read() {
        let sizes = [0, 3, 500, 200_000, 10, 90_000, 131_000, 700_000, 0, 1];
        let text: String = (0..600).map(|n| line(n, if n % 50 < 10 { sizes[n % 50] } else { n })).collect();
        let (_f, s) = session(text.as_bytes());
        let mut want = Vec::new();
        let mut at = 0;
        for l in text.split_inclusive('\n') {
            want.push(row(Format::ClaudeCode, "", l.as_bytes(), at, at + l.len() as u64, FIRST));
            at += l.len() as u64;
        }
        let (mut down, mut at) = (Vec::new(), 0);
        while at < s.size {
            let w = s.after(at).unwrap();
            assert_eq!(w.start, at);
            at = w.end;
            down.extend(w.rows);
        }
        assert_eq!(down, want);
        let (mut up, mut at) = (Vec::new(), s.size);
        while at > 0 {
            let w = s.before(at).unwrap();
            assert_eq!(w.end, at);
            at = w.start;
            up.splice(0..0, w.rows);
        }
        assert_eq!(up, want);
        assert_eq!(s.tail().unwrap(), s.before(s.size).unwrap());
        let long = &want[7];
        assert!(long.events[0].cut && !s.row(long.start, long.end, usize::MAX >> 1).unwrap().events[0].cut);
    }

    #[test]
    fn the_end_of_a_file() {
        // half a character, half a row
        let mut torn = (line(1, 2) + &line(2, 2)).into_bytes();
        torn.truncate(torn.len() - 7);
        let (_f, s) = session(&torn);
        assert_eq!((s.tail().unwrap().rows.len(), s.size), (1, line(1, 2).len() as u64));
        // a whole row without its line end is held back while someone may be writing it
        let text = line(1, 2) + line(2, 2).trim_end();
        let (f, mut s) = session(text.as_bytes());
        assert_eq!((s.tail().unwrap().rows.len(), s.follow().unwrap()), (1, News::Nothing));
        f.as_file().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(5)).unwrap();
        let mut s = {
            drop(s);
            Session::open(f.path().to_str().unwrap()).unwrap()
        };
        let News::Loose(r) = s.follow().unwrap() else { panic!() };
        assert_eq!((r.trouble, r.start, r.end), (Some(Trouble::Unterminated), s.size, text.len() as u64));
        assert_eq!(s.follow().unwrap(), News::Nothing);
        let (_f, s) = session(b"");
        assert_eq!(s.tail().unwrap(), Window::default());
        let (_f, s) = session((line(1, 2) + "what\n" + &line(2, 2)).as_bytes());
        assert_eq!(s.tail().unwrap().rows[1].trouble, Some(Trouble::NotJson));
    }

    #[test]
    fn one_document() {
        let doc = r#"{"sessionId": "s", "messages": [{"type": "user", "content": "hello there"},
            {"type": "gemini", "content": "hi"}]}"#;
        let (f, s) = session(doc.as_bytes());
        let w = s.tail().unwrap();
        assert_eq!((w.rows.len(), &*w.rows[0].events[0].text, s.size), (2, "hello there", 2));
        assert_eq!(label(f.path().to_str().unwrap(), None).title, Title::Text("hello there".into()));
    }

    #[test]
    fn a_title_is_what_the_person_said_first() {
        let said = |text: &str| {
            format!(
                "{{\"type\":\"user\",\"cwd\":\"/w/p\",\"uuid\":\"1\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}\n"
            )
        };
        let result = format!(
            "{{\"type\":\"user\",\"uuid\":\"1\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"content\":\"{}\"}}]}}}}\n",
            "x".repeat(100_000)
        );
        let title = |text: String| {
            let (f, _) = session(text.as_bytes());
            label(f.path().to_str().unwrap(), None)
        };
        let found = title(said("<system-reminder>no</system-reminder>") + &result + &said("fix\\n the parser"));
        assert_eq!(found, Label { folder: Some("/w/p".into()), title: Title::Text("fix the parser".into()) });
        assert_eq!(title(result.clone()).title, Title::Nothing);
        // past what is read, and in a line that is cut there: it isn't guessed at
        assert_eq!(title(result.repeat(12) + &said("late")).title, Title::NotYet);
        assert_eq!(title(said(&"long ".repeat(300_000))).title, Title::NotYet);
    }

    #[test]
    fn follows_a_file_through_everything() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let name = path.to_str().unwrap();
        let append = |s: &str| fs::File::options().append(true).open(&path).unwrap().write_all(s.as_bytes()).unwrap();
        fs::write(&path, "").unwrap();
        let mut s = Session::open(name).unwrap();
        // from nothing: only now is its format known
        append(&line(1, 1));
        assert_eq!(s.follow().unwrap(), News::Other);
        let mut s = Session::open(name).unwrap();
        append(&line(2, 1));
        let first = line(1, 1).len() as u64;
        assert_eq!(s.follow().unwrap(), News::Grown { starts: vec![first], things: 1 });
        assert_eq!((s.follow().unwrap(), s.tail().unwrap().rows.len()), (News::Nothing, 2));
        // a line in two writes, cut in the middle of a character
        let l = line(3, 4).into_bytes();
        let cut = l.iter().position(|b| *b == 0xC3).unwrap() + 1;
        let mut f = fs::File::options().append(true).open(&path).unwrap();
        f.write_all(&l[..cut]).unwrap();
        assert_eq!(s.follow().unwrap(), News::Nothing);
        f.write_all(&l[cut..]).unwrap();
        assert!(matches!(s.follow().unwrap(), News::Grown { things: 1, .. }));
        // many at once, longer than one read
        let many: String = (0..40).map(|n| line(n, 30_000)).collect();
        append(&many);
        let News::Grown { starts, things } = s.follow().unwrap() else { panic!() };
        assert_eq!(starts.len(), 40);
        assert!(things == 40 && s.size == fs::metadata(&path).unwrap().len());
        for (i, w) in starts.windows(2).enumerate() {
            assert_eq!(w[1] - w[0], line(i, 30_000).len() as u64);
        }
        // everything that makes it another file
        let other = |what: &str, act: &dyn Fn()| {
            fs::write(&path, line(1, 1) + &line(2, 9) + &line(3, 9)).unwrap();
            let mut s = Session::open(name).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(3));
            act();
            assert_eq!(s.follow().unwrap(), News::Other, "{what}");
        };
        other("cut", &|| fs::File::options().write(true).open(&path).unwrap().set_len(first).unwrap());
        other("emptied and written shorter", &|| fs::write(&path, line(9, 1)).unwrap());
        other("rewritten in the same size", &|| fs::write(&path, line(1, 1) + &line(2, 9) + &line(4, 9)).unwrap());
        other("rewritten longer", &|| fs::write(&path, line(5, 9) + &line(6, 9) + &line(7, 9) + &line(8, 9)).unwrap());
        other("replaced", &|| {
            fs::write(dir.path().join("new"), line(1, 1) + &line(2, 9) + &line(3, 9)).unwrap();
            fs::rename(dir.path().join("new"), &path).unwrap();
        });
        let keep = fs::File::open(&path).unwrap(); // so its number isn't used again
        other("removed and made again", &|| {
            fs::remove_file(&path).unwrap();
            fs::write(&path, line(1, 1) + &line(2, 9) + &line(3, 9) + &line(4, 1)).unwrap();
        });
        drop(keep);
        let mut s = Session::open(name).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(s.follow().unwrap(), News::Gone);
    }

    #[test]
    fn the_next_thing_the_person_said() {
        let result = |size: usize| {
            format!(
                "{{\"type\":\"user\",\"uuid\":\"1\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"t\",\"content\":\"{}\"}}]}}}}\n",
                "x".repeat(size)
            )
        };
        let (mut text, mut said) = (String::new(), vec![]);
        for n in 0..60 {
            if [0, 7, 8, 40, 59].contains(&n) {
                said.push(text.len() as u64);
                text += &line(n, 5);
            } else {
                text += &result([10, 300_000, 5000, 1_500_000][n % 4]);
            }
        }
        let (_f, s) = session(text.as_bytes());
        let (mut at, mut found) = (0, vec![]);
        while let Some(w) = s.mine(at, true, || false).unwrap() {
            found.push(w.start);
            at = w.rows[0].end;
        }
        assert_eq!(found, said);
        let (mut at, mut found) = (s.size, vec![]);
        while let Some(w) = s.mine(at, false, || false).unwrap() {
            found.insert(0, w.start);
            at = w.start;
        }
        assert_eq!(found, said);
        assert!(s.mine(0, true, || true).unwrap().is_none());
    }

    #[test]
    fn follows_a_database() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "pragma journal_mode=wal;
             create table session (id text primary key, parent_id text, title text, time_updated integer, directory text);
             create table message (id text primary key, session_id text, time_created integer, data text);
             create table part (id text primary key, message_id text, session_id text, time_updated integer, data text);
             insert into session values ('a', null, 'x', 1, '/w'), ('b', null, 'y', 1, '/w');
             insert into message values ('m', 'a', 1, '{\"role\":\"user\"}'), ('n', 'b', 1, '{\"role\":\"user\"}');",
        )
        .unwrap();
        let part = |id: &str, of: &str, at: i64, text: &str| {
            let data = format!("{{\"type\":\"text\",\"text\":\"{text}\"}}");
            db.execute("insert or replace into part values (?, ?, '', ?, ?)", (id, of, at, data)).unwrap();
        };
        part("p1", "m", 1, "one");
        part("p2", "m", 1, "two");
        let mut s = Session::open(&format!("{}#a", path.display())).unwrap();
        let said = |s: &Session| -> Vec<String> {
            s.tail().unwrap().rows.iter().flat_map(|r| r.events.iter().map(|e| e.text.clone())).collect()
        };
        assert_eq!((said(&s), s.follow().unwrap()), (vec!["one".to_owned(), "two".into()], News::Nothing));
        part("p3", "m", 2, "three");
        assert_eq!(s.follow().unwrap(), News::Grown { starts: vec![], things: 1 });
        // of the same size, but changed later
        part("p2", "m", 3, "TWO");
        assert_eq!(s.follow().unwrap(), News::Changed { things: 0 });
        assert_eq!(said(&s), ["one", "TWO", "three"]);
        // another session of the database
        part("q1", "n", 4, "other");
        assert_eq!(s.follow().unwrap(), News::Nothing);
        db.execute_batch("pragma wal_checkpoint(truncate); delete from part where id='p1'").unwrap();
        assert_eq!(s.follow().unwrap(), News::Changed { things: 0 });
        assert_eq!(said(&s), ["TWO", "three"]);
    }
}
