//! Every folder and file that sessions are in, and what has changed there. The same check runs at the start, against
//! the catalog, and while the list is on the screen.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ct_sys::{how_it_matters, matters};

use super::catalog::{Catalog, Database, Dir, Row, Stamp};
use super::session::{Label, Title};
use crate::guard::safely;
use crate::sources::{Look, SMALLEST, Source};
use crate::sqlite;

const THREADS: usize = 4;
/// A folder read this soon after it changed is read again: it may have changed once more in the same instant.
const SOON: i64 = 2_000_000_000;
/// While folders are looked in, what is found is given this often.
const SHOW_EVERY: Duration = Duration::from_millis(8);

/// A session as it is now, or that it is gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Now(Row),
    Gone(Arc<str>),
}

/// What a check found.
#[derive(Debug, Default)]
pub struct Found {
    pub changes: Vec<Change>,
    /// Sessions whose folder and title have to be read, newest first.
    pub unread: Vec<Want>,
}

/// A session to read the folder and title of, and the title its harness keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Want {
    pub name: Arc<str>,
    pub known: Option<String>,
    pub stamp: Stamp,
    pub in_database: bool,
}

/// What a listing of a database gives: its sessions, each with its folder where the harness keeps it.
pub type Listing = Result<Vec<(sqlite::Listed, Option<String>)>, String>;

#[derive(Default)]
pub struct Tree {
    pub sources: Vec<Source>,
    /// By source too: two sources can have one folder.
    dirs: HashMap<(u8, Arc<str>), Dir>,
    databases: HashMap<Arc<str>, Database>,
    /// The sessions in each database.
    inside: HashMap<Arc<str>, Vec<Arc<str>>>,
    rows: HashMap<Arc<str>, Row>,
    /// Databases that couldn't be read, and why.
    pub skipped: HashMap<Arc<str>, String>,
    /// Whether anything is other than in the catalog.
    pub changed: bool,
    /// How long was spent in each source, on all threads together.
    pub took: Vec<Duration>,
}

/// Do something for each of some things on a few threads. The answers are in the things' order.
pub fn each<T: Sync, R: Send>(all: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    const SOME: usize = 64;
    if all.len() <= SOME {
        return all.iter().map(f).collect();
    }
    let (next, f) = (AtomicUsize::new(0), &f);
    let work = || {
        let mut out = Vec::new();
        loop {
            let from = next.fetch_add(SOME, Ordering::Relaxed);
            let Some(some) = all.get(from..all.len().min(from + SOME)).filter(|s| !s.is_empty()) else { return out };
            out.push((from, some.iter().map(f).collect::<Vec<R>>()));
        }
    };
    let mut parts = std::thread::scope(|scope| {
        let how = how_it_matters();
        let others = (1..THREADS).map(|_| {
            scope.spawn(move || {
                how.into_iter().for_each(matters);
                work()
            })
        });
        let others: Vec<_> = others.collect();
        let mut parts = work();
        for o in others {
            match o.join() {
                Ok(some) => parts.extend(some),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        parts
    });
    parts.sort_unstable_by_key(|p| p.0);
    parts.into_iter().flat_map(|p| p.1).collect()
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as i64)
}

fn stamp(path: &str) -> Option<Stamp> {
    std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file).map(|m| Stamp::of(&m))
}

fn wal(path: &str) -> Option<(i64, u64)> {
    let at = stamp(&format!("{path}-wal"))?;
    Some((at.mtime, at.size))
}

/// A folder to look in: its source, and how far into the source's pattern it is.
type Place = (u8, u8, Arc<str>);

impl Tree {
    #[must_use]
    pub fn new(sources: Vec<Source>) -> Self {
        Tree { took: vec![Duration::ZERO; sources.len()], sources, ..Tree::default() }
    }

    /// Start from what a catalog has.
    pub fn take(&mut self, c: &Catalog) {
        self.dirs = c.dirs().map(|d| ((d.source, Arc::clone(&d.path)), d)).collect();
        self.databases = c.databases().map(|d| (Arc::clone(&d.path), d)).collect();
        self.rows = (0..c.len()).map(|i| c.row(i)).map(|r| (Arc::clone(&r.name), r)).collect();
        for name in self.rows.values().filter(|r| r.in_database).map(|r| &r.name) {
            let ends = name.match_indices('#').map(|(i, _)| i).chain([name.len()]);
            if let Some((path, _)) = ends.filter_map(|i| self.databases.get_key_value(&name[..i])).next() {
                self.inside.entry(Arc::clone(path)).or_default().push(Arc::clone(name));
            }
        }
    }

    #[must_use]
    pub fn harness(&self, source: u8) -> &'static str {
        self.sources.get(usize::from(source)).map_or("", |s| s.harness)
    }

    /// The harness of a session.
    #[must_use]
    pub fn harness_of(&self, name: &str) -> &'static str {
        self.rows.get(name).map_or("", |r| self.harness(r.source))
    }

    /// A label that was read. False when the session has changed since it was asked for.
    pub fn label(&mut self, name: &str, stamp: Stamp, label: &Label) -> bool {
        let Some(r) = self.rows.get_mut(name).filter(|r| r.stamp == stamp) else { return false };
        if r.label != *label {
            r.label = label.clone();
            self.changed = true;
        }
        true
    }

    /// Look at these files again.
    pub fn check_files(&mut self, names: &[Arc<str>], found: &mut Found) {
        let stamps = each(names, |n| stamp(n));
        for (name, stamp) in names.iter().zip(stamps) {
            self.put(name, None, stamp, found);
        }
    }

    /// Of files that something happened to, the ones that are sessions, and whether any may be a new one or a
    /// database.
    #[must_use]
    pub fn touched(&self, paths: &[String]) -> (Vec<Arc<str>>, bool) {
        let (mut files, mut others) = (Vec::new(), false);
        let sources = 0..u8::try_from(self.sources.len()).unwrap_or(u8::MAX);
        for p in paths {
            if let Some(r) = self.rows.get(&**p).filter(|r| !r.in_database) {
                files.push(Arc::clone(&r.name));
                continue;
            }
            let folder = p.rsplit_once('/').map(|(dir, _)| Arc::<str>::from(dir));
            others = others
                || self.databases.contains_key(p.strip_suffix("-wal").unwrap_or(p))
                || folder.is_some_and(|f| sources.clone().any(|s| self.dirs.contains_key(&(s, Arc::clone(&f)))));
        }
        (files, others)
    }

    /// The files there are, newest first, leaving out the first so many.
    #[must_use]
    pub fn files(&self, after: usize) -> Vec<Arc<str>> {
        let mut all: Vec<_> = self.rows.values().filter(|r| !r.in_database).map(|r| (r.stamp.mtime, &r.name)).collect();
        all.sort_unstable_by(|a, b| b.cmp(a));
        all.into_iter().skip(after).map(|r| Arc::clone(r.1)).collect()
    }

    /// What a file is now. source is given for one that may be new.
    fn put(&mut self, name: &Arc<str>, source: Option<u8>, stamp: Option<Stamp>, found: &mut Found) {
        let before = self.rows.get(name);
        let Some(stamp) = stamp else {
            if let Some(r) = self.rows.remove(name) {
                self.changed = true;
                if r.stamp.size > SMALLEST {
                    found.changes.push(Change::Gone(r.name));
                }
            }
            return;
        };
        if before.is_some_and(|r| r.stamp == stamp) {
            return;
        }
        let Some(source) = source.or(before.map(|r| r.source)) else { return };
        // What was read from a file that has only grown is shown until it is read again.
        let same =
            before.filter(|r| (r.stamp.dev, r.stamp.ino) == (stamp.dev, stamp.ino) && r.stamp.size <= stamp.size);
        let label = same.map(|r| r.label.clone()).unwrap_or_default();
        let was_shown = before.is_some_and(|r| r.stamp.size > SMALLEST);
        let row = Row { name: Arc::clone(name), source, stamp, in_database: false, label };
        if stamp.size > SMALLEST {
            found.unread.push(Want { name: Arc::clone(name), known: None, stamp, in_database: false });
            found.changes.push(Change::Now(row.clone()));
        } else if was_shown {
            found.changes.push(Change::Gone(Arc::clone(name)));
        }
        self.rows.insert(Arc::clone(name), row);
        self.changed = true;
    }

    /// Look in every folder that has changed, and in the ones that are new. give is called with what is found as it
    /// is found, so that a slow folder holds nothing back but itself.
    pub fn check_dirs(&mut self, mut give: impl FnMut(Found)) {
        let known: Vec<Dir> = self.dirs.values().cloned().collect();
        let now_are = each(&known, |d| std::fs::metadata(&*d.path).ok().filter(std::fs::Metadata::is_dir));
        let mut places: Vec<Place> = Vec::new();
        for (d, at) in known.iter().zip(now_are) {
            let Some(at) = at else {
                self.dirs.remove(&(d.source, Arc::clone(&d.path)));
                self.changed = true;
                continue;
            };
            let at = Stamp::of(&at);
            if (at.dev, at.mtime) != (d.dev, d.mtime) || d.mtime.saturating_add(SOON) >= d.read {
                places.push((d.source, d.part, Arc::clone(&d.path)));
            }
        }
        for (i, s) in self.sources.iter().enumerate() {
            let (Some(base), Ok(i)) = (s.base.to_str(), u8::try_from(i)) else { continue };
            let place = (i, Arc::<str>::from(base));
            if !self.dirs.contains_key(&place) && s.base.is_dir() {
                places.push((i, 0, place.1));
            }
        }
        if places.is_empty() {
            return;
        }
        let known: HashSet<(u8, Arc<str>)> = self.dirs.keys().cloned().collect();
        let sources = self.sources.clone();
        // the places to look in, and how many are there or being looked in
        let queue = (Mutex::new((places.len(), places)), Condvar::new());
        std::thread::scope(|scope| {
            let (to, from) = channel();
            let how = how_it_matters();
            for _ in 0..THREADS {
                let (to, queue, known, sources) = (to.clone(), &queue, &known, &sources);
                scope.spawn(move || {
                    how.into_iter().for_each(matters);
                    let lock = || queue.0.lock().unwrap_or_else(PoisonError::into_inner);
                    loop {
                        let mut q = lock();
                        let place = loop {
                            if let Some(p) = q.1.pop() {
                                break p;
                            }
                            if q.0 == 0 {
                                return;
                            }
                            q = queue.1.wait(q).unwrap_or_else(PoisonError::into_inner);
                        };
                        drop(q);
                        let began = Instant::now();
                        // one that isn't counted as done would be waited for for ever
                        let looked = safely(|| look(sources, &place)).ok().flatten();
                        let mut next = Vec::new();
                        if let Some(l) = &looked {
                            for (dir, part) in &l.look.dirs {
                                let Some(dir) = dir.to_str().map(Arc::<str>::from) else { continue };
                                if !known.contains(&(place.0, Arc::clone(&dir))) {
                                    next.push((place.0, *part, dir));
                                }
                            }
                        }
                        let _ = to.send((place, looked, began.elapsed()));
                        let mut q = lock();
                        q.0 = q.0 + next.len() - 1;
                        q.1.extend(next);
                        drop(q);
                        queue.1.notify_all();
                    }
                });
            }
            drop(to);
            let (mut found, mut given) = (Found::default(), Instant::now());
            for ((source, part, path), looked, took) in from {
                self.took[usize::from(source)] += took;
                let Some(l) = looked else { continue };
                let dir = Dir {
                    path: Arc::clone(&path),
                    source,
                    part,
                    dev: l.before.dev,
                    mtime: l.before.mtime,
                    read: l.read,
                };
                let key = (source, path);
                if self.dirs.get(&key).is_none_or(|d| (d.dev, d.mtime) != (dir.dev, dir.mtime)) {
                    self.changed = true;
                }
                self.dirs.insert(key, dir);
                let database = self.sources[usize::from(source)].database.is_some();
                for (file, stamp) in l.look.files.iter().zip(l.stamps) {
                    let Some(name) = file.to_str().map(Arc::<str>::from) else { continue };
                    if !database {
                        self.put(&name, Some(source), stamp, &mut found);
                    } else if stamp.is_some() && !self.databases.contains_key(&name) {
                        let db = Database { path: Arc::clone(&name), source, stamp: Stamp::default(), wal: None };
                        self.databases.insert(name, db);
                    }
                }
                if !found.changes.is_empty() && (found.changes.len() >= 2000 || given.elapsed() > SHOW_EVERY) {
                    given = Instant::now();
                    give(std::mem::take(&mut found));
                }
            }
            if !found.changes.is_empty() {
                give(found);
            }
        });
    }

    /// The databases that have changed since they were listed, with their state now. What was in one that is gone is
    /// given as gone.
    pub fn stale_databases(&mut self, found: &mut Found) -> Vec<Database> {
        let all: Vec<Database> = self.databases.values().cloned().collect();
        let mut stale = Vec::new();
        for (d, now) in all.iter().zip(each(&all, |d| (stamp(&d.path), wal(&d.path)))) {
            match now {
                (None, _) => {
                    self.replace(d, vec![], found);
                    self.databases.remove(&d.path);
                    self.skipped.remove(&d.path);
                }
                (Some(stamp), wal) if stamp != d.stamp || wal != d.wal => {
                    stale.push(Database { stamp, wal, ..d.clone() })
                }
                _ => {}
            }
        }
        stale
    }

    /// Take in the listing of a database. One that couldn't be listed keeps what it had, is tried again, and is
    /// named in skipped.
    pub fn listed(&mut self, d: Database, listing: Listing, took: Duration, found: &mut Found) {
        self.took[usize::from(d.source)] += took;
        match listing {
            Ok(all) => {
                self.skipped.remove(&d.path);
                self.replace(&d, all, found);
                // What was written just before may not have been visible: the log is written first. List it again.
                let last = d.wal.map_or(d.stamp.mtime, |w| w.0.max(d.stamp.mtime));
                let d = if last.saturating_add(SOON) >= now() { Database { stamp: Stamp::default(), ..d } } else { d };
                self.databases.insert(Arc::clone(&d.path), d);
            }
            Err(e) => {
                self.skipped.insert(Arc::clone(&d.path), format!("{}: {e}", d.path));
            }
        }
    }

    /// The sessions of a database are now these.
    fn replace(&mut self, d: &Database, now: Vec<(sqlite::Listed, Option<String>)>, found: &mut Found) {
        self.changed = true;
        let mut names = Vec::with_capacity(now.len());
        // Antigravity's folder is read from the session itself
        let folder_known =
            self.sources[usize::from(d.source)].database.is_some_and(|h| h != sqlite::Harness::Antigravity);
        for (l, folder) in now {
            let name = if l.id.is_empty() { Arc::clone(&d.path) } else { format!("{}#{}", d.path, l.id).into() };
            let stamp = Stamp { dev: 0, ino: 0, mtime: (l.mtime * 1e9) as i64, size: l.size };
            names.push(Arc::clone(&name));
            let before = self.rows.get(&name);
            let title = sqlite::title_line(&l.title);
            let mut label = before.map(|r| r.label.clone()).unwrap_or_default();
            if !title.is_empty() {
                label.title = Title::Text(title);
            }
            if folder.is_some() {
                label.folder = folder;
            }
            if before.is_some_and(|r| r.stamp == stamp && r.label == label) {
                continue;
            }
            let row = Row { name: Arc::clone(&name), source: d.source, stamp, in_database: true, label };
            if l.title.is_empty() || !folder_known {
                let known = Some(l.title).filter(|t| !t.is_empty());
                found.unread.push(Want { name: Arc::clone(&name), known, stamp, in_database: true });
            }
            found.changes.push(Change::Now(row.clone()));
            self.rows.insert(name, row);
        }
        let there: HashSet<&Arc<str>> = names.iter().collect();
        for name in self.inside.remove(&d.path).unwrap_or_default() {
            if !there.contains(&name) && self.rows.remove(&name).is_some() {
                found.changes.push(Change::Gone(name));
            }
        }
        self.inside.insert(Arc::clone(&d.path), names);
    }

    /// Every session whose title isn't known, newest first.
    #[must_use]
    pub fn unread(&self) -> Vec<Want> {
        let unread = self.rows.values().filter(|r| r.label.title == Title::Unread && is_session(r));
        let mut out: Vec<Want> = unread
            .map(|r| Want { name: Arc::clone(&r.name), known: None, stamp: r.stamp, in_database: r.in_database })
            .collect();
        out.sort_unstable_by_key(|w| std::cmp::Reverse(w.stamp.mtime));
        out
    }

    /// The catalog of what is here now.
    #[must_use]
    pub fn catalog(&self, places: u64, home: &str) -> Option<Vec<u8>> {
        let mut rows: Vec<&Row> = self.rows.values().collect();
        rows.sort_unstable_by(|a, b| b.stamp.mtime.cmp(&a.stamp.mtime).then_with(|| a.name.cmp(&b.name)));
        let dirs: Vec<&Dir> = self.dirs.values().collect();
        // one that couldn't be read keeps the state it was last listed in
        let databases: Vec<&Database> = self.databases.values().collect();
        super::catalog::bytes(places, home, |s| self.harness(s), &rows, &dirs, &databases)
    }

    /// Every session, for tests.
    #[must_use]
    pub fn names(&self) -> HashSet<(&'static str, Arc<str>)> {
        let shown = self.rows.values().filter(|r| is_session(r));
        shown.map(|r| (self.harness(r.source), Arc::clone(&r.name))).collect()
    }
}

/// A file can be too small to have a session in it.
#[must_use]
pub fn is_session(r: &Row) -> bool {
    r.in_database || r.stamp.size > SMALLEST
}

/// One folder: its state before it was read, when that was, what is in it, and the state of its files.
struct Looked {
    before: Stamp,
    read: i64,
    look: Look,
    stamps: Vec<Option<Stamp>>,
}

fn look(sources: &[Source], (source, part, path): &Place) -> Option<Looked> {
    let before = std::fs::metadata(&**path).ok().filter(std::fs::Metadata::is_dir)?;
    let read = now();
    let look = sources[usize::from(*source)].look(Path::new(&**path), *part, false);
    let stamps = look.files.iter().map(|f| f.to_str().and_then(stamp)).collect();
    Some(Looked { before: Stamp::of(&before), read, look, stamps })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::Env;
    use std::fs;

    struct Home(tempfile::TempDir, Tree);

    impl Home {
        fn new() -> Home {
            let dir = tempfile::tempdir().unwrap();
            let tree = Tree::new(crate::sources::sources(&Env::of(dir.path().to_str().unwrap(), &[])));
            Home(dir, tree)
        }

        fn at(&self, name: &str) -> std::path::PathBuf {
            self.0.path().join(name)
        }

        fn put(&self, name: &str, size: usize) {
            let p = self.at(name);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "x".repeat(size)).unwrap();
        }

        /// What a check finds: each change as + or - and the name, sorted.
        fn check(&mut self) -> Vec<String> {
            let mut all = Found::default();
            let files = self.1.files(0);
            self.1.check_files(&files, &mut all);
            self.1.check_dirs(|f| {
                all.changes.extend(f.changes);
                all.unread.extend(f.unread);
            });
            let home = format!("{}/", self.0.path().display());
            let mut out: Vec<String> = all
                .changes
                .iter()
                .map(|c| match c {
                    Change::Now(r) => format!("+{} {}", r.name.replace(&home, ""), r.stamp.size),
                    Change::Gone(n) => format!("-{}", n.replace(&home, "")),
                })
                .collect();
            out.sort();
            out
        }
    }

    const ONE: &str = ".claude/projects/p/one.jsonl";

    #[test]
    fn every_change_is_found_and_nothing_else() {
        let mut h = Home::new();
        assert!(h.check().is_empty());
        h.put(ONE, 300);
        h.put(".claude/projects/p/small.jsonl", 100);
        h.put(".claude/projects/p/subagents/a.jsonl", 300);
        h.put(".claude/projects/p/s/tool-results/t.jsonl", 300);
        h.put(".gemini/tmp/x/chats/a.json", 300);
        h.put(".gemini/tmp/x/chats/b.jsonl", 300);
        let one = format!("+{ONE} 300");
        assert_eq!(h.check(), [&one, "+.gemini/tmp/x/chats/a.json 300", "+.gemini/tmp/x/chats/b.jsonl 300"]);
        assert!(h.check().is_empty());
        // grown, both the one and the one that was too small: a folder's time says nothing about that
        h.put(ONE, 301);
        h.put(".claude/projects/p/small.jsonl", 201);
        assert_eq!(h.check(), [format!("+{ONE} 301"), "+.claude/projects/p/small.jsonl 201".into()]);
        // replaced by one of the same size
        h.put("new", 301);
        fs::rename(h.at("new"), h.at(ONE)).unwrap();
        assert_eq!(h.check(), [format!("+{ONE} 301")]);
        // cut to nothing, then gone
        h.put(ONE, 0);
        assert_eq!(h.check(), [format!("-{ONE}")]);
        fs::remove_file(h.at(ONE)).unwrap();
        assert!(h.check().is_empty());
        // a folder renamed with all that is in it, and new ones deep down
        fs::rename(h.at(".claude/projects/p"), h.at(".claude/projects/q")).unwrap();
        h.put(".codex/sessions/2026/12/31/r.jsonl", 300);
        assert_eq!(
            h.check(),
            [
                "+.claude/projects/q/small.jsonl 201",
                "+.codex/sessions/2026/12/31/r.jsonl 300",
                "-.claude/projects/p/small.jsonl"
            ]
        );
        fs::remove_dir_all(h.at(".codex")).unwrap();
        assert_eq!(h.check(), ["-.codex/sessions/2026/12/31/r.jsonl"]);
        h.put(".codex/sessions/2026/12/31/r.jsonl", 300);
        assert_eq!(h.check(), ["+.codex/sessions/2026/12/31/r.jsonl 300"]);
    }

    /// From a catalog, a check finds what has changed since, as it does without one.
    #[test]
    fn goes_on_from_a_catalog() {
        let mut h = Home::new();
        h.put(ONE, 300);
        h.put(".claude/projects/p/small.jsonl", 100);
        h.put(".claude/projects/p/two.jsonl", 300);
        h.check();
        let c = |h: &Home| {
            let path = h.at("catalog");
            super::super::catalog::save(&path, &h.1.catalog(1, "").unwrap()).unwrap();
            Catalog::load(&path, 1).unwrap()
        };
        let saved = c(&h);
        assert_eq!(saved.len(), 3);
        h.1 = Tree::new(std::mem::take(&mut h.1.sources));
        h.1.take(&saved);
        assert!(h.check().is_empty() && !h.1.unread().is_empty());
        fs::remove_file(h.at(ONE)).unwrap();
        h.put(".claude/projects/p/small.jsonl", 201);
        h.put(".claude/projects/new/three.jsonl", 300);
        assert_eq!(
            h.check(),
            ["+.claude/projects/new/three.jsonl 300", "+.claude/projects/p/small.jsonl 201", &format!("-{ONE}")]
        );
    }

    #[test]
    fn a_link_back_ends() {
        let mut h = Home::new();
        h.put(ONE, 300);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(h.at(".claude/projects"), h.at(".claude/projects/p/up")).unwrap();
            h.put("elsewhere/x.jsonl", 300);
            std::os::unix::fs::symlink(h.at("elsewhere"), h.at(".claude/projects/away")).unwrap();
            std::os::unix::fs::symlink(h.at("elsewhere"), h.at("elsewhere/again")).unwrap();
            assert_eq!(h.check(), ["+.claude/projects/away/x.jsonl 300", &format!("+{ONE} 300")]);
        }
    }

    #[test]
    fn a_database_is_listed_when_it_or_its_log_changes() {
        let mut h = Home::new();
        let path = h.at(".local/share/opencode/opencode.db");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "pragma journal_mode=wal;
             create table session (id text primary key, parent_id text, title text, time_updated integer, directory text);
             create table message (id text primary key, session_id text, data text);
             create table part (id text primary key, message_id text, session_id text, data text);
             insert into session values ('a', null, 'First', 5000000000000, '/w'), ('b', null, 'Empty', 1, '/w'),
                ('c', 'a', 'Sub', 1, '/w');
             insert into part values ('1', 'm', 'a', '{}'), ('2', 'm', 'c', '{}');",
        )
        .unwrap();
        let list = |h: &mut Home| -> Vec<String> {
            h.check();
            let mut found = Found::default();
            for d in h.1.stale_databases(&mut found) {
                let how = h.1.sources[usize::from(d.source)].database.unwrap();
                let listing = how.quick_sessions(Path::new(&*d.path)).map_err(|e| e.to_string());
                h.1.listed(d, listing, Duration::ZERO, &mut found);
            }
            assert!(found.unread.is_empty(), "title and folder came with it");
            let said = |c: &Change| match c {
                Change::Now(r) => format!("+{} {:?}", r.name.split_once('#').unwrap().1, r.label),
                Change::Gone(n) => format!("-{}", n.split_once('#').unwrap().1),
            };
            found.changes.iter().map(said).collect()
        };
        let label = |t: &str| Label { folder: Some("/w".into()), title: Title::Text(t.into()) };
        assert_eq!(list(&mut h), [format!("+a {:?}", label("First"))]);
        assert!(list(&mut h).is_empty());
        db.execute_batch(
            "update session set title = 'Renamed' where id = 'a'; insert into part values ('3', 'm', 'b', '{}')",
        )
        .unwrap();
        assert_eq!(list(&mut h), [format!("+a {:?}", label("Renamed")), format!("+b {:?}", label("Empty"))]);
        db.execute_batch("delete from session where id = 'a'; create index i on part (session_id)").unwrap();
        assert_eq!(list(&mut h), ["-a"]);
        drop(db);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
        assert_eq!(list(&mut h), ["-b"]);
    }
}
