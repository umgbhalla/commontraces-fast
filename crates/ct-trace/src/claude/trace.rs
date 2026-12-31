//! A session that is open.

use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::build::Builder;
use super::live;
use super::row::{self, Rec};
use crate::text::{Body, KEPT};
use crate::{Homes, Part, Result, SessionInfo, Source, Status, Step, Trace, What};

/// A larger file gives its end first.
const LARGE: u64 = 8 << 20;
/// How much of a file a thread takes at a time.
const CHUNK: u64 = 2 << 20;
/// No text that was put into a file of its own is read beyond this.
const LONGEST: u64 = 256 << 20;

pub struct Session {
    file: PathBuf,
    log: File,
    inode: u64,
    /// Every row before this place has been read.
    read_to: u64,
    /// How large the file was when it was last looked at.
    seen: u64,
    info: SessionInfo,
    built: Builder,
    home: PathBuf,
    /// The session itself, also when this is one of its agents.
    session: String,
    /// All was given and nothing kept: when the file grows it is read again.
    given: bool,
    /// When it was last asked whether its process is at work.
    looked: Instant,
}

impl Session {
    pub fn open(homes: &Homes, info: &SessionInfo) -> Result<Session> {
        let file = info.place.file.clone().ok_or("this session has no file")?;
        let log = File::open(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let inode = log.metadata().map_err(|e| e.to_string())?.ino();
        let session = info.id.split('/').next().unwrap_or("").to_string();
        let built = Builder::new(&session, &info.model, info.id.contains('/'));
        Ok(Session {
            file,
            log,
            inode,
            read_to: 0,
            seen: 0,
            info: info.clone(),
            built,
            home: homes.claude.clone(),
            session,
            given: false,
            looked: Instant::now(),
        })
    }

    fn fresh(&self) -> Builder {
        Builder::new(&self.session, &self.info.model, self.info.id.contains('/'))
    }

    /// The last rows of a large file. A row can be large itself, so more is taken until there is something to show.
    fn end(&self, size: u64) -> Option<Part> {
        let mut take = 1 << 20;
        loop {
            let from = size.saturating_sub(take);
            let mut text = read_at(&self.log, from, size).ok()?;
            let start = if from == 0 { 0 } else { memchr::memchr(b'\n', &text).map_or(text.len(), |n| n + 1) };
            let mut built = self.fresh();
            for (at, line) in lines(&text[start..]) {
                built.push(row::parse(line, from + (start + at) as u64, KEPT));
            }
            text.clear();
            let shown = built.steps.iter().filter(|s| !matches!(s.what, What::Bookkeeping { .. })).count();
            if shown >= 40 || take >= 16 << 20 || from == 0 {
                built.settle(self.info.status == Status::Running);
                return Some(Part::End { steps: built.steps, turns: built.turns });
            }
            take *= 4;
        }
    }

    /// Read everything, on a few threads. False when nobody wants it any more.
    fn all(&mut self, size: u64) -> Result<()> {
        self.built = self.fresh();
        let end = last_whole(&self.log, size).map_err(|e| self.trouble(&e))?;
        let chunks = end.div_ceil(CHUNK);
        let threads = std::thread::available_parallelism().map_or(4, usize::from).clamp(1, 8).min(chunks as usize);
        if threads <= 1 {
            let text = read_at(&self.log, 0, end).map_err(|e| self.trouble(&e))?;
            lines(&text).for_each(|(at, line)| self.built.push(row::parse(line, at as u64, KEPT)));
        } else {
            let (log, built) = (&self.log, &mut self.built);
            in_threads(log, end, chunks, threads, built).map_err(|e| format!("{}: {e}", self.file.display()))?;
        }
        (self.read_to, self.seen) = (end, size);
        // it grew by doubling, and can be tens of MB
        self.built.steps.shrink_to_fit();
        Ok(())
    }

    fn trouble(&self, e: &std::io::Error) -> String {
        format!("{}: {e}", self.file.display())
    }

    fn settle(&mut self) {
        self.looked = Instant::now();
        let last = |b: &Builder| b.turns.last().map_or(Status::Unknown, |t| t.status);
        let agent = self.info.id.contains('/');
        let live = live::all(&self.home);
        // of an agent only the list knows whether it was at work, and its own rows when it has ended
        let running = live.get(&self.session).is_some_and(|l| {
            if agent { self.info.status == Status::Running && last(&self.built) != Status::Done } else { l.busy }
        });
        self.built.settle(running);
        self.info.status = match last(&self.built) {
            _ if running => Status::Running,
            Status::Unknown if self.info.status != Status::Running => self.info.status,
            status => status,
        };
        self.info.bytes = self.seen;
        if self.info.model.is_empty() {
            self.info.model.clone_from(&self.built.model);
        }
        let totals = self.built.totals();
        self.info.cost = totals.cost.or(self.info.cost);
        self.info.tokens = self.info.tokens.or(Some(totals.input + totals.output).filter(|t| *t > 0));
    }

    fn line(&self, from: &Source) -> Result<(u64, Vec<u8>)> {
        let Source::Line { at, len } = from else { return Err("not a line of this session".into()) };
        let bytes = read_at(&self.log, *at, at.saturating_add(*len)).map_err(|e| self.trouble(&e))?;
        Ok((*at, bytes))
    }

    /// Everything from the start again, when the file was replaced or written anew.
    fn again(&mut self) -> Result<Part> {
        self.log = File::open(&self.file).map_err(|e| self.trouble(&e))?;
        let meta = self.log.metadata().map_err(|e| self.trouble(&e))?;
        (self.inode, self.given) = (meta.ino(), false);
        self.all(meta.len())?;
        self.settle();
        Ok(self.more(0))
    }

    fn more(&mut self, from: usize) -> Part {
        let b = &mut self.built;
        b.low = b.steps.len();
        Part::More { from, steps: b.steps[from..].to_vec(), turns: b.turns.clone(), totals: b.totals() }
    }

    /// The text of an output that was too long for its row. Only files the harness put beside the session are read,
    /// whatever the record says.
    fn put_aside(&self, line: &[u8]) -> Option<Result<String>> {
        let v: serde_json::Value = serde_json::from_slice(line).ok()?;
        let named =
            v.get("toolUseResult").and_then(|t| t.get("persistedOutputPath")).and_then(serde_json::Value::as_str);
        let shown =
            v.get("message")?.get("content")?.get(0)?.get("content").and_then(serde_json::Value::as_str).unwrap_or("");
        let told = || {
            let rest = shown.strip_prefix("<persisted-output>")?.split("saved to: ").nth(1)?;
            rest.lines().next()
        };
        let name = Path::new(named.or_else(told)?).file_name()?;
        let folder = self.file.ancestors().find(|a| a.file_name().is_some_and(|n| n == self.session.as_str()));
        let folder = folder.map_or_else(|| self.file.with_extension(""), Path::to_path_buf);
        Some(whole_file(&folder.join("tool-results").join(name)))
    }
}

fn whole_file(path: &Path) -> Result<String> {
    let trouble = |e: std::io::Error| format!("{}: {e}", path.display());
    // not a link: that could lead anywhere
    let meta = path.symlink_metadata().map_err(trouble)?;
    if !meta.is_file() || meta.len() > LONGEST {
        return Err(format!("{}: not a file that can be shown", path.display()));
    }
    std::fs::read(path).map_err(trouble).map(|b| String::from_utf8_lossy(&b).into_owned())
}

impl Trace for Session {
    fn info(&self) -> &SessionInfo {
        &self.info
    }

    fn read(&mut self, give: &mut dyn FnMut(Part) -> bool) -> Result<()> {
        let size = self.log.metadata().map_err(|e| self.trouble(&e))?.len();
        if size > LARGE
            && let Some(end) = self.end(size)
            && !give(end)
        {
            return Ok(());
        }
        self.all(size)?;
        self.settle();
        let b = &mut self.built;
        b.low = b.steps.len();
        // a long session is large, so there are two of it only while it is written to
        self.given = self.info.status != Status::Running;
        let steps = if self.given { std::mem::take(&mut b.steps) } else { b.steps.clone() };
        give(Part::All { steps, turns: b.turns.clone(), totals: b.totals() });
        if self.given {
            let empty = self.fresh();
            let was = std::mem::replace(&mut self.built, empty);
            (self.built.model, self.built.unknown) = (was.model, was.unknown);
        }
        Ok(())
    }

    fn follow(&mut self) -> Result<Option<Part>> {
        let meta = std::fs::metadata(&self.file).map_err(|e| self.trouble(&e))?;
        if meta.ino() == self.inode && meta.len() == self.seen {
            // one that was killed writes nothing about it
            if self.info.status != Status::Running || self.looked.elapsed() < Duration::from_secs(1) {
                return Ok(None);
            }
            self.settle();
            if self.info.status == Status::Running {
                return Ok(None);
            }
            let from = self.built.low.min(self.built.steps.len());
            return Ok(Some(self.more(from)));
        }
        if self.given || meta.ino() != self.inode || meta.len() < self.read_to {
            return self.again().map(Some);
        }
        self.seen = meta.len();
        let text = read_at(&self.log, self.read_to, self.seen).map_err(|e| self.trouble(&e))?;
        // a last line without its end is still being written
        let Some(end) = memchr::memrchr(b'\n', &text) else { return Ok(None) };
        for (at, line) in lines(&text[..=end]) {
            self.built.push(row::parse(line, self.read_to + at as u64, KEPT));
        }
        self.read_to += end as u64 + 1;
        self.settle();
        let from = self.built.low.min(self.built.steps.len());
        Ok(Some(self.more(from)))
    }

    fn full(&mut self, step: &Step) -> Result<Step> {
        let mut built = self.fresh();
        built.model.clone_from(&self.built.model);
        let mut aside = None;
        for from in &step.from {
            let (at, line) = self.line(from)?;
            aside = aside.or_else(|| self.put_aside(&line));
            built.push(row::parse(&line, at, usize::MAX));
        }
        let found = built.steps.into_iter().find(|s| s.id == step.id);
        let mut found = found.ok_or("the record isn't there any more")?;
        (found.status, found.aside) = (step.status, step.aside);
        // these come of the steps before it, which weren't read again
        match (&mut found.what, &step.what) {
            (What::Plan { items, .. }, What::Plan { items: kept, .. }) => items.clone_from(kept),
            (What::Agent { sessions, .. }, What::Agent { sessions: kept, .. }) => sessions.clone_from(kept),
            _ => {}
        }
        if let Some(text) = aside {
            let text = Body { head: text?, ..Body::default() };
            match &mut found.what {
                What::Ran { output, .. } | What::Tool { output, .. } => *output = text,
                What::Read { text: t, .. } | What::Searched { text: t, .. } | What::Web { text: t, .. } => *t = text,
                What::Agent { result, .. } => *result = text,
                _ => {}
            }
        }
        Ok(found)
    }

    fn raw(&mut self, from: &Source) -> Result<String> {
        self.line(from).map(|(_, line)| String::from_utf8_lossy(&line).trim_end().into())
    }

    fn picture(&mut self, step: &Step, n: usize) -> Result<Vec<u8>> {
        let mut all = vec![];
        for from in &step.from {
            all.extend(row::picture_data(&self.line(from)?.1, &step.id));
        }
        let data = all.into_iter().nth(n).filter(|d| !d.is_empty()).ok_or("the picture isn't in the record")?;
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data.trim()).map_err(|e| e.to_string())
    }

    fn unknown(&self) -> BTreeMap<String, usize> {
        self.built.unknown.clone()
    }
}

fn read_at(log: &File, from: u64, to: u64) -> std::io::Result<Vec<u8>> {
    // what a record or a file that was cut short says isn't taken on trust
    let to = to.min(log.metadata()?.len());
    let mut buf = vec![0; usize::try_from(to.saturating_sub(from)).unwrap_or(0)];
    log.read_exact_at(&mut buf, from)?;
    Ok(buf)
}

/// Where the last whole line ends.
fn last_whole(log: &File, size: u64) -> std::io::Result<u64> {
    let mut to = size;
    while to > 0 {
        let from = to.saturating_sub(64 << 10);
        if let Some(n) = memchr::memrchr(b'\n', &read_at(log, from, to)?) {
            return Ok(from + n as u64 + 1);
        }
        to = from;
    }
    Ok(0)
}

/// Each line that isn't empty, with where it begins.
fn lines(text: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let rest = text.get(at..).filter(|r| !r.is_empty())?;
        let len = memchr::memchr(b'\n', rest).map_or(rest.len(), |n| n + 1);
        let from = at;
        at += len;
        Some((from, &rest[..len]))
    })
    .filter(|(_, l)| !l.trim_ascii().is_empty())
}

fn in_threads(log: &File, end: u64, chunks: u64, threads: usize, built: &mut Builder) -> std::io::Result<()> {
    let next = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (send, get) = mpsc::channel();
        for _ in 0..threads {
            let (send, next, stop) = (send.clone(), &next, &stop);
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    if n >= chunks || send.send((n, chunk(log, n, end))).is_err() {
                        return;
                    }
                }
            });
        }
        drop(send);
        let mut early = BTreeMap::new();
        let mut want = 0;
        for (n, recs) in get {
            early.insert(n, recs);
            while let Some(recs) = early.remove(&want) {
                match recs {
                    Ok(recs) => recs.into_iter().for_each(|r| built.push(r)),
                    Err(e) => {
                        stop.store(true, Ordering::Relaxed);
                        return Err(e);
                    }
                }
                want += 1;
            }
        }
        Ok(())
    })
}

/// The rows that begin in this part of the file.
fn chunk(log: &File, n: u64, end: u64) -> std::io::Result<Vec<Rec>> {
    let (from, to) = (n * CHUNK, ((n + 1) * CHUNK).min(end));
    // from one byte before, to see whether a row begins right at the start
    let back = from.saturating_sub(1);
    let mut text = read_at(log, back, to)?;
    let start = if from == 0 { 0 } else { memchr::memchr(b'\n', &text).map_or(text.len(), |n| n + 1) };
    if start >= text.len() {
        return Ok(vec![]);
    }
    let mut to = to;
    while to < end && text.last() != Some(&b'\n') {
        let more = read_at(log, to, (to + (256 << 10)).min(end))?;
        let len = memchr::memchr(b'\n', &more).map_or(more.len(), |n| n + 1);
        if more.is_empty() {
            break;
        }
        text.extend_from_slice(&more[..len]);
        to += len as u64;
    }
    Ok(lines(&text[start..]).map(|(at, line)| row::parse(line, back + (start + at) as u64, KEPT)).collect())
}
