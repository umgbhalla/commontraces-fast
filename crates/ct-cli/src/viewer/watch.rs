//! Hears of changes to files as they happen. On macOS a few files are watched one by one, because only that tells of
//! a file that its writer holds open. The folders that sessions are in are watched as a whole, on every system.
//! What is heard is only a reason to look: the check every two seconds finds what isn't heard of.

use std::collections::{HashSet, VecDeque};
#[cfg(target_vendor = "apple")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use super::keeper::Note;
use super::work::{Ask, Asker};
use crate::sqlite;

#[derive(Clone, Debug, Default, PartialEq)]
struct Want {
    open: Option<Arc<str>>,
    /// On the screen in the list.
    rows: Vec<Arc<str>>,
    /// Changed not long ago, the last one first.
    recent: VecDeque<Arc<str>>,
}

/// A process may have only 256 files open, unless it was given more.
const RECENT: usize = 32;

pub struct Watch {
    want: Mutex<Want>,
    keeper: Sender<Note>,
    ask: Asker,
    folders: Mutex<Folders>,
    #[cfg(target_vendor = "apple")]
    files: Option<ct_sys::Files>,
}

#[derive(Default)]
struct Folders {
    watcher: Option<RecommendedWatcher>,
    failed: bool,
    known: HashSet<PathBuf>,
}

/// The files that a session is in.
#[cfg(target_vendor = "apple")]
fn files_of(name: &str) -> Vec<String> {
    let path = sqlite::split_ref(name).0;
    if path.len() == name.len() && !sqlite::is_database(Path::new(path)) {
        return vec![path.to_owned()];
    }
    vec![path.to_owned(), format!("{path}-wal")]
}

impl Watch {
    #[must_use]
    pub fn start(keeper: Sender<Note>, ask: Asker) -> Arc<Watch> {
        let watch = Arc::new(Watch {
            want: Mutex::default(),
            keeper,
            ask,
            folders: Mutex::default(),
            #[cfg(target_vendor = "apple")]
            files: ct_sys::Files::new().ok(),
        });
        #[cfg(target_vendor = "apple")]
        if watch.files.is_some() {
            let theirs = Arc::clone(&watch);
            std::thread::spawn(move || theirs.run());
        }
        watch
    }

    fn change(&self, f: impl FnOnce(&mut Want) -> bool) {
        let changed = f(&mut self.want.lock().unwrap_or_else(PoisonError::into_inner));
        #[cfg(target_vendor = "apple")]
        if let Some(files) = self.files.as_ref().filter(|_| changed) {
            files.wake();
        }
        #[cfg(not(target_vendor = "apple"))]
        let _ = changed;
    }

    /// What is on the screen: the open session, and the rows of the list.
    pub fn screen(&self, open: Option<&Arc<str>>, rows: Vec<Arc<str>>) {
        self.change(|w| {
            let changed = w.open.as_ref() != open || w.rows != rows;
            (w.open, w.rows) = (open.cloned(), rows);
            changed
        });
    }

    /// These have changed: they may change again soon.
    pub fn recent(&self, names: impl Iterator<Item = Arc<str>>) {
        self.change(|w| {
            let mut new = false;
            for n in names.take(RECENT) {
                if let Some(at) = w.recent.iter().position(|r| *r == n) {
                    w.recent.remove(at);
                } else {
                    new = true;
                }
                w.recent.push_front(n);
            }
            w.recent.truncate(RECENT);
            new
        });
    }

    /// Say that something happened to these files.
    fn tell(&self, paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        let open = self.want.lock().unwrap_or_else(PoisonError::into_inner).open.clone();
        if let Some(open) = open {
            let path = sqlite::split_ref(&open).0;
            if paths.iter().any(|p| p.strip_prefix(path).is_some_and(|rest| rest.is_empty() || rest == "-wal")) {
                self.ask.send(Ask::Look);
            }
        }
        let _ = self.keeper.send(Note::Touched(paths));
    }

    #[cfg(target_vendor = "apple")]
    fn run(&self) {
        use std::time::Duration;
        ct_sys::matters(ct_sys::Matters::Now);
        let Some(files) = &self.files else { return };
        let (mut seen, mut all, mut open) = (Want::default(), HashSet::<String>::new(), Vec::new());
        let (mut watched, mut lost) = (HashSet::<String>::new(), HashSet::<String>::new());
        let mut tries = 0;
        loop {
            let want = self.want.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if want != seen {
                open = want.open.iter().flat_map(|n| files_of(n)).collect();
                all = want.rows.iter().chain(&want.recent).flat_map(|n| files_of(n)).chain(open.clone()).collect();
                files.retain(|p| all.contains(p));
                watched.retain(|p| all.contains(p));
                lost.retain(|p| all.contains(p));
                (seen, tries) = (want, 0);
            }
            let (mut told, mut missing) = (Vec::new(), None);
            for p in all.iter().filter(|p| !watched.contains(*p)).cloned().collect::<Vec<_>>() {
                if files.watch(&p).is_ok() {
                    // something may have happened between the last look at it and now
                    if lost.remove(&p) || open.contains(&p) {
                        told.push(p.clone());
                    }
                    watched.insert(p);
                } else if p.ends_with("-wal") {
                    missing = missing.or(Some(Duration::from_secs(1)));
                } else {
                    // one that was removed may be made again right away
                    missing = Some(Duration::from_millis((2 << tries.min(8)).min(500)));
                }
            }
            tries += 1;
            self.tell(told);
            let Ok(happened) = files.wait(missing) else { return };
            for h in happened.iter().filter(|h| h.moved) {
                watched.remove(&h.path);
                lost.insert(h.path.clone());
                tries = 0;
            }
            let mut paths: Vec<String> = happened.into_iter().map(|h| h.path).collect();
            paths.dedup();
            self.tell(paths);
        }
    }

    /// Watch the folders that are there and aren't watched yet. When the system can't, the check has to do.
    pub fn folders(self: &Arc<Self>, all: impl Iterator<Item = PathBuf>) {
        let mut f = self.folders.lock().unwrap_or_else(PoisonError::into_inner);
        if f.failed {
            return;
        }
        for base in all {
            if f.known.contains(&base) || !base.is_dir() {
                continue;
            }
            // the system gives real paths, and sessions are named by the ones they are looked for in
            let Ok(real) = base.canonicalize() else { continue };
            f.known.insert(base.clone());
            if f.watcher.is_none() {
                let me = Arc::downgrade(self);
                let made = notify::recommended_watcher(move |e: notify::Result<notify::Event>| {
                    if let (Some(me), Ok(e)) = (me.upgrade(), e)
                        && !matches!(e.kind, EventKind::Access(_))
                    {
                        me.heard(&e.paths);
                    }
                });
                match made {
                    Ok(w) => f.watcher = Some(w),
                    Err(_) => {
                        f.failed = true;
                        return;
                    }
                }
            }
            if real != base {
                REAL.lock().unwrap_or_else(PoisonError::into_inner).push((real.clone(), base));
            }
            if let Some(w) = &mut f.watcher {
                let _ = w.watch(&real, RecursiveMode::Recursive);
            }
        }
    }

    fn heard(&self, paths: &[PathBuf]) {
        let real = REAL.lock().unwrap_or_else(PoisonError::into_inner);
        let named = |p: &PathBuf| {
            let there = real.iter().find_map(|(real, base)| Some(base.join(p.strip_prefix(real).ok()?)));
            there.as_ref().unwrap_or(p).to_str().map(str::to_owned)
        };
        let paths = paths.iter().filter_map(named).collect();
        drop(real);
        self.tell(paths);
    }
}

/// Folders that are reached by another name than their own: their real path, and the one they are known by.
static REAL: Mutex<Vec<(PathBuf, PathBuf)>> = Mutex::new(Vec::new());
