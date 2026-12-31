//! One open session, read by rows from any place in it. A file is read with pread into buffers of our own, from its
//! end backwards, and only as much as is asked for. A session that is one JSON document, or is kept in a database,
//! is read whole.

use std::fs::File;
use std::path::Path;

use ct_core::scan::Raw;
use ct_core::view::{Event, Format, Kind};
use memchr::{memchr, memchr_iter, memrchr};

use super::catalog::Stamp;
use crate::sqlite;

/// What is read at once.
const CHUNK: u64 = 256 * 1024;
const BIG_CHUNK: u64 = 1024 * 1024;
/// The most of one row that is read. The rest of a longer one isn't shown.
const LONGEST_ROW: u64 = 64 * 1024 * 1024;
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
    Rows(Vec<(Format, String, Vec<u8>)>),
}

pub struct Session {
    body: Body,
    /// Where its last whole row ends.
    pub size: u64,
    /// The file as it was when it was opened. None for a database.
    pub stamp: Option<Stamp>,
}

#[cfg(unix)]
fn read_at(file: &File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buf, at)
}
#[cfg(windows)]
fn read_at(file: &File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buf, at)
}

/// The bytes from start to end, or fewer where the file has become shorter.
fn read(file: &File, start: u64, end: u64) -> std::io::Result<Vec<u8>> {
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
fn line_start(file: &File, at: u64) -> std::io::Result<u64> {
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
fn line_end(file: &File, at: u64, size: u64) -> std::io::Result<u64> {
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
        let (path, id) = sqlite::split_ref(name);
        let at = Path::new(path);
        let words = |e: &dyn std::fmt::Display| format!("It can't be read: {e}");
        if sqlite::is_database(at) {
            let harness = sqlite::Harness::of(at).ok_or("It is a database, and not one ct knows")?;
            let mut rows = Vec::new();
            harness.rows(at, id, |r| rows.push((r.format, r.role, r.data))).map_err(|e| words(&e))?;
            return Ok(Session { size: rows.len() as u64, body: Body::Rows(rows), stamp: None });
        }
        let file = File::open(at).map_err(|e| words(&e))?;
        let stamp = Stamp::of(&file.metadata().map_err(|e| words(&e))?);
        Self::of_file(file, stamp).map_err(|e| words(&e))
    }

    fn of_file(file: File, stamp: Stamp) -> std::io::Result<Session> {
        let len = stamp.size;
        let head = read(&file, 0, len.min(CHUNK))?;
        let found = head.split(|b| *b == b'\n').take(50).filter_map(Format::of_line).min();
        // One line, or a first line that isn't JSON by itself: maybe all of it is one document.
        let document = match memchr(b'\n', &head) {
            Some(i) => i as u64 + 1 == len || !whole(&head[..i]),
            None => line_end(&file, 0, len)? == len,
        };
        if document && len <= 4 * LONGEST_ROW {
            let all = read(&file, 0, len)?;
            if let Some((format, places)) = Some(&all).filter(|all| whole(all)).and_then(|a| Format::of_document(a)) {
                let rows: Vec<_> = places.into_iter().map(|p| (format, String::new(), all[p].to_vec())).collect();
                return Ok(Session { size: rows.len() as u64, body: Body::Rows(rows), stamp: Some(stamp) });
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
        Ok(Session { body: Body::File { file, format }, size, stamp: Some(stamp) })
    }

    /// The last rows.
    pub fn tail(&self) -> std::io::Result<Window> {
        let mut w = self.before(self.size)?;
        if let Body::File { file, format } = &self.body {
            let len = file.metadata()?.len();
            if len > self.size && len - self.size <= BIG_CHUNK {
                // An agent that has ended may leave its last line without a line end. One that is still writing it
                // hasn't written all of its JSON.
                let last = read(file, self.size, len)?;
                if whole(&last) {
                    let mut r = row(*format, "", &last, self.size, len, FIRST);
                    r.trouble = Some(Trouble::Unterminated);
                    w.end = len;
                    w.rows.push(r);
                }
            }
        }
        Ok(w)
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
            Body::Rows(rows) => {
                while w.start > 0 && things < ENOUGH && w.rows.len() < MOST_ROWS {
                    w.start -= 1;
                    w.rows.push(numbered(rows, w.start, FIRST));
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
            Body::Rows(rows) => {
                while w.end < self.size && things < ENOUGH && w.rows.len() < MOST_ROWS {
                    w.rows.push(numbered(rows, w.end, FIRST));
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
            Body::Rows(rows) => numbered(rows, start, most),
            Body::File { file, format } => {
                let b = read(file, start, end.min(start + LONGEST_ROW))?;
                row(*format, "", &b, start, end, most)
            }
        })
    }
}

fn numbered(rows: &[(Format, String, Vec<u8>)], n: u64, most: usize) -> Row {
    let Some((format, role, data)) = usize::try_from(n).ok().and_then(|i| rows.get(i)) else { return Row::default() };
    row(*format, role, data, n, n + 1, most)
}

/// Whether text is one whole JSON value.
fn whole(text: &[u8]) -> bool {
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
        // a whole row without its line end
        let text = line(1, 2) + line(2, 2).trim_end();
        let (_f, s) = session(text.as_bytes());
        let w = s.tail().unwrap();
        assert_eq!((w.rows.len(), w.rows[1].trouble, w.end), (2, Some(Trouble::Unterminated), text.len() as u64));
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
}
