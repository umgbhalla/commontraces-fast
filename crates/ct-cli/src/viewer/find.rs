//! Looks for words in every session on the machine, the newest first, and goes on watching the ones that change.
//! Files are read past the system's cache: a pass over all of them must not push out what everything else uses.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use ct_core::view::Format;
use ct_sys::{Matters, matters};
use memchr::{memchr, memrchr};

use super::catalog::Stamp;
use super::search::{Buffers, Query};
use super::session::{FORMAT_HEAD, Session, format_of, line_start, read, trace, whole};
use super::work::Msg;
use crate::guard::{safely, trip};
use crate::sqlite;

const THREADS: usize = 4;
/// What has been found is given this often.
const SAY: Duration = Duration::from_millis(16);
/// How much of a file is read at first. Most sessions are smaller.
const HEAD: u64 = 1024 * 1024;

pub enum Find {
    /// Look in these, in this order. Each comes with its size. Each search has a number.
    Start {
        search: u64,
        query: Arc<Query>,
        sessions: Vec<(Arc<str>, u64)>,
    },
    /// These have changed since the search began.
    Changed(Vec<Arc<str>>),
    Stop {
        search: u64,
    },
}

/// How far a search has come.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub search: u64,
    /// The sessions that have the words, and weren't said before.
    pub new: Vec<Arc<str>>,
    /// The ones that don't any more.
    pub lost: Vec<Arc<str>>,
    /// How many bytes have been looked through, of how many.
    pub done: u64,
    pub all: u64,
    /// How many sessions couldn't be read.
    pub failed: usize,
    pub ended: bool,
}

/// Where to ask.
pub struct Finder {
    to: Sender<Find>,
    wanted: Arc<AtomicU64>,
}

impl Finder {
    #[must_use]
    pub fn start(to: Sender<Msg>) -> Finder {
        let (ask, asked) = channel();
        let wanted = Arc::new(AtomicU64::new(0));
        let mut all = All { to, wanted: Arc::clone(&wanted), ..All::new() };
        std::thread::spawn(move || {
            matters(Matters::Later);
            all.run(&asked);
        });
        Finder { to: ask, wanted }
    }

    pub fn send(&self, find: Find) {
        if let Find::Start { search, .. } | Find::Stop { search } = &find {
            self.wanted.store(*search, Ordering::Relaxed); // what is being done for an earlier one ends
        }
        let _ = self.to.send(find);
    }
}

/// What is known of a session after it has been looked through.
#[derive(Clone, Copy, Debug)]
struct Look {
    has: bool,
    /// For a file with a session's rows in its lines: up to where it was read, to go on from there.
    rows: Option<Rows>,
}

#[derive(Clone, Copy, Debug)]
struct Rows {
    file: (u64, u64),
    format: Format,
    upto: u64,
    /// A hash of what comes just before.
    before: u64,
}

/// Leave what is read out of the system's cache.
fn uncached(file: &File) {
    #[cfg(target_vendor = "apple")]
    let _ = rustix::fs::fcntl_nocache(file, true);
    #[cfg(not(target_vendor = "apple"))]
    let _ = file;
}

/// The same where that is said after reading.
fn forget(file: &File) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let _ = rustix::fs::fadvise(file, 0, None, rustix::fs::Advice::DontNeed);
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = file;
}

/// Look for a query in one session, or in what was added to it since the last look.
fn look(
    q: &Query,
    name: &str,
    last: Option<&Look>,
    b: &mut Buffers,
    stop: &(impl Fn() -> bool + Sync),
) -> std::io::Result<Look> {
    trip("find", name);
    let path = sqlite::split_ref(name).0;
    if path.len() != name.len() || sqlite::is_database(Path::new(path)) {
        return by_rows(q, name, stop);
    }
    let file = File::open(path)?;
    uncached(&file);
    let stamp = Stamp::of(&file.metadata()?);
    let (id, len) = ((stamp.dev, stamp.ino), stamp.size);
    let seen = |has, format, last_line: u64| -> std::io::Result<Look> {
        let rows = Rows { file: id, format, upto: last_line, before: trace(&file, last_line)? };
        forget(&file);
        Ok(Look { has, rows: Some(rows) })
    };
    if let Some((has, r)) = last.and_then(|l| Some((l.has, l.rows?)))
        && r.file == id
        && len >= r.upto
        && trace(&file, r.upto)? == r.before
    {
        let has = has || q.is_in(&file, r.format, r.upto..len, b, stop)?;
        return seen(has, r.format, line_start(&file, len + 1)?.max(r.upto));
    }
    let head = read(&file, 0, len.min(HEAD))?;
    let (format, _) = format_of(&head[..head.len().min(FORMAT_HEAD)]);
    // One line, or a first line that isn't JSON by itself: maybe all of it is one document.
    let rows = memchr(b'\n', &head).is_some_and(|i| i as u64 + 1 < len && whole(&head[..i]));
    let Some((format, true)) = format.map(|f| (f, rows)) else { return by_rows(q, name, stop) };
    let end = memrchr(b'\n', &head).map_or(0, |i| i + 1);
    let has = q.is_in_lines(format, &head[..end], b) || q.is_in(&file, format, end as u64..len, b, stop)?;
    let last_line = if len == head.len() as u64 { end as u64 } else { line_start(&file, len + 1)? };
    seen(has, format, last_line)
}

fn by_rows(q: &Query, name: &str, stop: &(impl Fn() -> bool + Sync)) -> std::io::Result<Look> {
    let s = Session::open(name).map_err(std::io::Error::other)?;
    let has = std::cell::Cell::new(false);
    if let Some((file, format)) = s.file() {
        has.set(q.is_in(&file, format, 0..s.size, &mut Buffers::default(), stop)?);
    } else {
        s.search_rows(0..s.size, q, &|| has.get() || stop(), |hits, _| has.set(has.get() || !hits.is_empty()))?;
    }
    Ok(Look { has: has.get(), rows: None })
}

/// The search that is going on, or whose sessions are watched.
struct All {
    to: Sender<Msg>,
    wanted: Arc<AtomicU64>,
    query: Option<Arc<Query>>,
    looks: HashMap<Arc<str>, Look>,
    say: Found,
    said_at: Option<Instant>,
}

impl All {
    fn new() -> All {
        All {
            to: channel().0,
            wanted: Arc::default(),
            query: None,
            looks: HashMap::new(),
            say: Found::default(),
            said_at: None,
        }
    }

    fn run(&mut self, asked: &Receiver<Find>) {
        while let Ok(first) = asked.recv() {
            let (mut start, mut changed) = (None, HashSet::new());
            for f in std::iter::once(first).chain(asked.try_iter()) {
                match f {
                    Find::Changed(names) => changed.extend(names),
                    Find::Start { search, query, sessions } => {
                        changed.clear();
                        start = Some((search, query, sessions));
                    }
                    Find::Stop { .. } => {
                        changed.clear();
                        self.query = None;
                        start = None;
                    }
                }
            }
            if let Some((search, query, sessions)) = start {
                self.looks.clear();
                (self.query, self.say, self.said_at) = (Some(query), Found { search, ..Found::default() }, None);
                self.look_in(&sized(sessions));
                self.say.ended = true;
                self.tell();
            }
            if self.query.is_some() && !changed.is_empty() {
                let began = Instant::now();
                self.look_in(&changed.into_iter().map(|n| (n, 0)).collect::<Vec<_>>());
                if !self.say.new.is_empty() || !self.say.lost.is_empty() {
                    self.tell();
                }
                // what is written to all the time is looked at only so often
                std::thread::sleep((4 * began.elapsed()).min(Duration::from_millis(200)));
            }
        }
    }

    fn tell(&mut self) {
        self.said_at = Some(Instant::now());
        let said = self.say.clone();
        self.say.new.clear();
        self.say.lost.clear();
        let _ = self.to.send(Msg::Found(said));
    }

    /// Look in these on a few threads, and say what is found as it is.
    fn look_in(&mut self, some: &[(Arc<str>, u64)]) {
        self.say.all += some.iter().map(|s| s.1).sum::<u64>();
        // what can't be looked through together is looked at one by one
        let left = self.look_with(some, jobs(some));
        if !left.is_empty() {
            self.look_with(some, left.into_iter().map(Job::One).collect());
        }
    }

    fn look_with(&mut self, some: &[(Arc<str>, u64)], jobs: Vec<Job>) -> Vec<usize> {
        let Some(q) = self.query.clone() else { return vec![] };
        let (wanted, search, next) = (Arc::clone(&self.wanted), self.say.search, AtomicUsize::new(0));
        let before: Vec<Option<Look>> = some.iter().map(|s| self.looks.get(&s.0).copied()).collect();
        let stop = || wanted.load(Ordering::Relaxed) != search;
        let jobs = &jobs;
        let work = |to: Sender<_>| {
            let mut b = Buffers::default();
            loop {
                let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)).filter(|_| !stop()) else { return };
                let done = match job {
                    Job::One(i) => {
                        let found = safely(|| look(&q, &some[*i].0, before[*i].as_ref(), &mut b, &stop));
                        Done::One(*i, found.unwrap_or_else(|why| Err(std::io::Error::other(why))))
                    }
                    Job::Part(all, n) => {
                        let found = safely(|| sweep(&q, all, *n, &stop));
                        Done::Part(all, found.unwrap_or_else(|why| Err(sqlite::Error::Other(why))))
                    }
                };
                if to.send(done).is_err() {
                    return;
                }
            }
        };
        let mut left: Vec<usize> = vec![];
        std::thread::scope(|scope| {
            let (to, from) = channel();
            for _ in 0..THREADS.min(jobs.len()) {
                let (to, work) = (to.clone(), &work);
                scope.spawn(move || {
                    matters(Matters::Later);
                    work(to);
                });
            }
            drop(to);
            // for each database: how many of its parts are done, and whether all of them could be
            let mut parts: HashMap<&str, (i64, bool)> = HashMap::new();
            for done in from {
                match done {
                    Done::One(i, found) => {
                        let (name, size) = &some[i];
                        let had = before[i].is_some_and(|l| l.has);
                        let has = found.as_ref().is_ok_and(|l| l.has);
                        match found {
                            Ok(l) => drop(self.looks.insert(Arc::clone(name), l)),
                            Err(e) => {
                                self.looks.remove(name);
                                let failed = e.kind() != std::io::ErrorKind::NotFound && !self.say.ended;
                                self.say.failed += usize::from(failed);
                            }
                        }
                        match (had, has) {
                            (false, true) => self.say.new.push(Arc::clone(name)),
                            (true, false) => self.say.lost.push(Arc::clone(name)),
                            _ => {}
                        }
                        self.say.done += size;
                    }
                    Done::Part(all, found) => {
                        let state = parts.entry(&all.path).or_insert((0, true));
                        state.0 += 1;
                        if let Ok(found) = found {
                            for i in found {
                                let name = &some[i].0;
                                let had = self.looks.insert(Arc::clone(name), Look { has: true, rows: None });
                                if !had.is_some_and(|l| l.has) {
                                    self.say.new.push(Arc::clone(name));
                                }
                            }
                            self.say.done += all.size / PARTS.unsigned_abs();
                        } else {
                            state.1 = false;
                        }
                        if state.0 == PARTS {
                            let missing = all.sessions.values().filter(|i| !self.looks.contains_key(&some[**i].0));
                            if state.1 {
                                let none = missing.map(|i| (Arc::clone(&some[*i].0), Look { has: false, rows: None }));
                                let none: Vec<_> = none.collect();
                                self.looks.extend(none);
                            } else {
                                left.extend(missing);
                            }
                        }
                    }
                }
                if self.said_at.is_none_or(|at| at.elapsed() >= SAY) && !self.say.ended {
                    self.tell();
                }
            }
        });
        // counted again when they are looked at one by one
        self.say.done = self.say.done.min(self.say.all - left.iter().map(|i| some[*i].1).sum::<u64>());
        left
    }
}

/// How many parts a database is looked through in.
const PARTS: i64 = 16;
/// With fewer sessions than this from a database, each is looked at by itself.
const TOGETHER: usize = 8;

/// The sessions of one database: its harness, and where each is among all sessions, by its id.
struct Together {
    path: String,
    harness: sqlite::Harness,
    size: u64,
    sessions: HashMap<String, usize>,
}

enum Job {
    One(usize),
    Part(Arc<Together>, i64),
}

enum Done<'a> {
    One(usize, std::io::Result<Look>),
    Part(&'a Arc<Together>, Result<HashSet<usize>, sqlite::Error>),
}

fn jobs(some: &[(Arc<str>, u64)]) -> Vec<Job> {
    let mut databases: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, (name, _)) in some.iter().enumerate() {
        let path = sqlite::split_ref(name).0;
        if path.len() != name.len() {
            databases.entry(path).or_default().push(i);
        }
    }
    let (mut out, mut skip) = (vec![], HashSet::new());
    let mut together: HashMap<usize, Arc<Together>> = HashMap::new();
    for (path, all) in databases.into_iter().filter(|d| d.1.len() >= TOGETHER) {
        let Some(harness) = sqlite::Harness::of(Path::new(path)) else { continue };
        if !matches!(harness, sqlite::Harness::OpenCode | sqlite::Harness::Goose) {
            continue;
        }
        let sessions = all.iter().map(|i| (sqlite::split_ref(&some[*i].0).1.to_owned(), *i)).collect();
        let size = all.iter().map(|i| some[*i].1).sum();
        skip.extend(all.iter().copied());
        together.insert(all[0], Together { path: path.to_owned(), harness, size, sessions }.into());
    }
    for i in 0..some.len() {
        if let Some(t) = together.get(&i) {
            out.extend((0..PARTS).map(|n| Job::Part(Arc::clone(t), n)));
        } else if !skip.contains(&i) {
            out.push(Job::One(i));
        }
    }
    out
}

/// The sessions that have it in one part of a database.
fn sweep(q: &Query, all: &Together, part: i64, stop: &dyn Fn() -> bool) -> Result<HashSet<usize>, sqlite::Error> {
    let (mut out, mut hits) = (HashSet::new(), vec![]);
    let mut give = |id: String, row: sqlite::DbRow| {
        if let Some(i) = all.sessions.get(&id).filter(|i| !out.contains(*i)) {
            hits.clear();
            q.in_row(row.format, &row.role, &row.data, 0, &mut hits);
            if !hits.is_empty() {
                out.insert(*i);
            }
        }
    };
    let could = all.harness.sweep(Path::new(&all.path), (part, PARTS), &|b| q.may_be_in(b), stop, &mut give)?;
    if could { Ok(out) } else { Err(sqlite::Error::Other("it is read one by one".into())) }
}

/// Sessions with their sizes. The ones in a database share its size.
fn sized(mut sessions: Vec<(Arc<str>, u64)>) -> Vec<(Arc<str>, u64)> {
    let mut databases: HashMap<String, (u64, u64)> = HashMap::new();
    let path = |name: &str| Some(sqlite::split_ref(name).0).filter(|p| p.len() != name.len()).map(str::to_owned);
    for (name, _) in &sessions {
        if let Some(p) = path(name) {
            let size = || std::fs::metadata(&p).map_or(0, |m| m.len());
            databases.entry(p.clone()).or_insert_with(|| (size(), 0)).1 += 1;
        }
    }
    if !databases.is_empty() {
        for (name, size) in &mut sessions {
            if let Some((all, n)) = path(name).and_then(|p| databases.get(&p)) {
                *size = all / n;
            }
        }
    }
    sessions
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn said(text: &str) -> String {
        format!(
            "{{\"type\":\"user\",\"uuid\":\"u\",\"sessionId\":\"s\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}\n"
        )
    }

    #[test]
    fn every_session_and_what_changes_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = |n: &str| dir.path().join(n).to_string_lossy().into_owned();
        let long: String = (0..9000).map(|i| said(&format!("line {i} {}", "y".repeat(300)))).collect();
        assert!(long.len() as u64 > 2 * HEAD);
        std::fs::write(path("early"), said("a red heron") + &long).unwrap();
        std::fs::write(path("late"), long.clone() + &said("a Red Heron")).unwrap();
        std::fs::write(path("none"), &long).unwrap();
        std::fs::write(path("short"), said("nothing") + &said("red") + &said("heron")).unwrap();
        std::fs::write(path("torn"), said("nothing") + said("the red heron").trim_end()).unwrap();
        std::fs::write(path("document"), "{\"messages\":[{\"role\":\"user\",\"content\":\"red heron\"}]}").unwrap();
        std::fs::write(path("notes"), "a red heron\n").unwrap();
        let all = ["early", "late", "none", "short", "torn", "document", "notes", "missing"];
        let sessions: Vec<_> = all.iter().map(|n| (Arc::from(path(n)), 10)).collect();

        let (to, from) = channel();
        let finder = Finder::start(to);
        let next = |ended: bool| {
            let (mut new, mut lost) = (vec![], vec![]);
            loop {
                let Ok(Msg::Found(f)) = from.recv_timeout(Duration::from_secs(20)) else { panic!("nothing came") };
                let name = |n: &Arc<str>| n.rsplit('/').next().unwrap().to_owned();
                new.extend(f.new.iter().map(name));
                lost.extend(f.lost.iter().map(name));
                if f.ended && (!ended || f.done == f.all) {
                    new.sort();
                    return (new, lost, f.failed, f.all);
                }
            }
        };
        let query = |w: &str| Arc::new(Query::new(w).unwrap());
        finder.send(Find::Start { search: 1, query: query("red heron"), sessions: sessions.clone() });
        let (new, lost, failed, bytes) = next(true);
        assert_eq!(
            (new, lost, failed, bytes),
            (vec!["document".to_owned(), "early".into(), "late".into(), "torn".into()], vec![], 0, 80)
        );

        // what is added to a session, and one that is written anew
        let change = |n: &str| finder.send(Find::Changed(vec![path(n).into()]));
        File::options().append(true).open(path("none")).unwrap().write_all(said("one red heron").as_bytes()).unwrap();
        change("none");
        assert_eq!(next(false).0, ["none"]);
        std::fs::write(path("early"), said("a blue heron")).unwrap();
        change("early");
        assert_eq!(next(false).1, ["early"]);

        finder.send(Find::Start { search: 2, query: query("Red"), sessions });
        assert_eq!(next(true).0, ["late"]);
    }
}
