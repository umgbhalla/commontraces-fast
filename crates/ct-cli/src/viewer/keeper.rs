//! The thread that knows what is on this machine. It loads the catalog, checks it against the disk, tells the screen
//! what is other than it was, and saves the catalog. Each kind of database is listed on a thread of its own, so a
//! slow one holds back nothing else.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use super::catalog::{self, Catalog, Database, Stamp};
use super::session::Label;
use super::tree::{Found, Listing, Tree};
use super::work::{Labels, Msg};
use crate::env::Env;
use crate::sources::sources;

/// What the keeper is told.
pub enum Note {
    Labels(Vec<(Arc<str>, Stamp, Label)>),
    Listed(Database, Listing, Duration),
    /// All databases of one source have been listed.
    ListedAll(&'static str),
    Stop(Sender<()>),
}

/// How many of the newest sessions are checked before the rest.
const NEWEST: usize = 500;
/// The catalog is saved when nothing has been said for this long.
const QUIET: Duration = Duration::from_secs(1);

pub struct Keeper {
    tree: Tree,
    places: u64,
    home: String,
    /// The catalog's file. None when there is nowhere to keep it.
    file: Option<PathBuf>,
    to: Sender<Msg>,
    me: Sender<Note>,
    labels: Arc<Labels>,
    /// The sources whose databases are being listed.
    listing: HashSet<&'static str>,
    said_skipped: Vec<String>,
}

/// What a catalog is for: where sessions are looked for, and the home folder its keys are written with.
fn places(env: &Env) -> u64 {
    use std::fmt::Write;
    let mut all = env.home.clone();
    for s in sources(env) {
        let _ = write!(all, "\n{}\0{}\0{}", s.harness, s.base.display(), s.pattern);
    }
    catalog::hash(all.as_bytes())
}

/// Start the keeper. Returns where to tell it things.
pub fn start(env: &Env, to: Sender<Msg>) -> (Sender<Note>, Arc<Labels>) {
    let (me, notes) = channel();
    let labels = Arc::new(Labels::new(&to, &me));
    let (env, tell, theirs) = (env.clone(), me.clone(), Arc::clone(&labels));
    std::thread::spawn(move || {
        let file = env.cache_dir().join("sessions.list");
        let mut keeper = Keeper {
            tree: Tree::new(sources(&env)),
            places: places(&env),
            home: env.home.clone(),
            file: Some(file),
            to,
            me,
            labels: theirs,
            listing: HashSet::new(),
            said_skipped: vec![],
        };
        keeper.begin();
        keeper.run(&notes, &env);
    });
    (tell, labels)
}

/// Let the keeper save what it knows, and wait for that, though not for long.
pub fn stop(tell: &Sender<Note>) {
    let (done, wait) = channel();
    if tell.send(Note::Stop(done)).is_ok() {
        let _ = wait.recv_timeout(Duration::from_secs(2));
    }
}

impl Keeper {
    fn begin(&mut self) {
        let old = self.file.as_ref().and_then(|f| Catalog::load(f, self.places)).map(Arc::new);
        if let Some(c) = old {
            let _ = self.to.send(Msg::Catalog(Arc::clone(&c)));
            self.tree.take(&c);
            let newest = (0..c.len()).filter(|i| !c.in_database(*i)).take(NEWEST).map(|i| c.name(i).into()).collect();
            self.check_files(newest);
            let _ = self.to.send(Msg::Newest);
            let rest = self.tree.files(NEWEST);
            self.check_files(rest);
            self.labels.add(self.tree.unread());
        } else {
            self.tree.changed = true;
            let _ = self.to.send(Msg::NoCatalog);
        }
        self.check_places();
        let _ = self.to.send(Msg::Checked);
    }

    fn check_files(&mut self, names: Vec<Arc<str>>) {
        let mut found = Found::default();
        self.tree.check_files(&names, &mut found);
        tell(&self.to, &self.labels, found);
    }

    /// Look for new files, and start listing the databases that have changed.
    fn check_places(&mut self) {
        let (to, labels) = (&self.to, &self.labels);
        self.tree.check_dirs(|found| tell(to, labels, found));
        let mut found = Found::default();
        let mut stale: BTreeMap<&'static str, Vec<Database>> = BTreeMap::new();
        for d in self.tree.stale_databases(&mut found) {
            stale.entry(self.tree.harness(d.source)).or_default().push(d);
        }
        tell(&self.to, &self.labels, found);
        for (harness, all) in stale {
            if self.listing.insert(harness) {
                self.list(harness, all);
            }
        }
        self.say_waiting();
    }

    fn list(&self, harness: &'static str, all: Vec<Database>) {
        let me = self.me.clone();
        let how: Vec<_> = all.iter().map(|d| self.tree.sources[usize::from(d.source)].database).collect();
        std::thread::spawn(move || {
            for (d, how) in all.into_iter().zip(how) {
                let Some(how) = how else { continue };
                let began = Instant::now();
                let listing = how.quick_sessions(std::path::Path::new(&*d.path)).map_err(|e| e.to_string());
                if me.send(Note::Listed(d, listing, began.elapsed())).is_err() {
                    return;
                }
            }
            let _ = me.send(Note::ListedAll(harness));
        });
    }

    fn say_waiting(&mut self) {
        let mut waiting: Vec<&'static str> = self.listing.iter().copied().collect();
        waiting.sort_unstable();
        let _ = self.to.send(Msg::Waiting(waiting));
        let mut skipped: Vec<String> = self.tree.skipped.values().cloned().collect();
        skipped.sort_unstable();
        if skipped != self.said_skipped {
            self.said_skipped.clone_from(&skipped);
            let _ = self.to.send(Msg::Skipped(skipped));
        }
    }

    fn run(&mut self, notes: &Receiver<Note>, env: &Env) {
        loop {
            match notes.recv_timeout(QUIET) {
                Ok(Note::Stop(done)) => {
                    self.save(env);
                    let _ = done.send(());
                    return;
                }
                Ok(note) => self.hear(note),
                Err(RecvTimeoutError::Timeout) => {
                    if self.listing.is_empty() {
                        self.save(env);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn hear(&mut self, note: Note) {
        match note {
            Note::Labels(all) => {
                for (name, stamp, label) in all {
                    self.tree.label(&name, stamp, &label);
                }
            }
            Note::Listed(d, listing, took) => {
                let mut found = Found::default();
                self.tree.listed(d, listing, took, &mut found);
                tell(&self.to, &self.labels, found);
            }
            Note::ListedAll(harness) => {
                self.listing.remove(harness);
                self.say_waiting();
            }
            Note::Stop(_) => {}
        }
    }

    /// A catalog that can't be saved only makes the next start slower.
    fn save(&mut self, env: &Env) {
        let Some(file) = self.file.as_ref().filter(|_| self.tree.changed) else { return };
        let bytes = self.tree.catalog(self.places, &self.home);
        let saved = env.make_cache_dir().ok().zip(bytes).is_some_and(|(_, b)| catalog::save(file, &b).is_ok());
        self.tree.changed = false;
        if !saved {
            self.file = None;
        }
    }
}

/// Titles are asked for first: the screen may ask for the ones it shows as soon as it hears of them.
fn tell(to: &Sender<Msg>, labels: &Labels, found: Found) {
    if !found.unread.is_empty() {
        labels.add(found.unread);
    }
    if !found.changes.is_empty() {
        let _ = to.send(Msg::Changes(found.changes));
    }
}
