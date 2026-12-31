//! The threads that read. The screen's thread asks, and gets its answers as messages.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use super::catalog::{Catalog, Stamp};
use super::keeper::Note;
use super::session::{Label, Row, Session, Window, label};
use super::tree::{Change, Want};

/// What the reader is asked. turn tells one opened session from the next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Open {
        turn: u64,
        name: Arc<str>,
    },
    Head {
        turn: u64,
    },
    Tail {
        turn: u64,
    },
    Before {
        turn: u64,
        at: u64,
    },
    After {
        turn: u64,
        at: u64,
    },
    More {
        turn: u64,
        start: u64,
        end: u64,
        most: usize,
    },
    /// Sessions that may be opened next. They are read when there is nothing else to do.
    Near(Vec<Arc<str>>),
}

/// What came of it.
#[derive(Clone, Debug)]
pub enum Answer {
    /// The rows to show in place of any before, and how big the session is.
    Fresh {
        window: Window,
        size: u64,
        at_end: bool,
    },
    Before(Window),
    After(Window),
    Row(Row),
    Failed(String),
}

/// What reaches the screen's thread.
pub enum Msg {
    Input(crossterm::event::Event),
    /// The catalog, which nobody has checked yet.
    Catalog(Arc<Catalog>),
    /// There is none: this is the first run.
    NoCatalog,
    /// The newest sessions of the catalog have been checked.
    Newest,
    Changes(Vec<Change>),
    /// Every file and folder has been checked.
    Checked,
    /// The agents whose databases are being listed.
    Waiting(Vec<&'static str>),
    /// The databases that couldn't be read, and why.
    Skipped(Vec<String>),
    Labels(Vec<(Arc<str>, Label)>),
    Read(u64, Answer),
    /// The terminal is gone, or a signal said to stop.
    Stop,
}

/// The thread that has the open session.
#[must_use]
pub fn reader(to: Sender<Msg>) -> Sender<Ask> {
    let (ask, asked) = channel();
    std::thread::spawn(move || read(&asked, &to));
    ask
}

fn read(asked: &Receiver<Ask>, to: &Sender<Msg>) {
    let mut open = Reader::default();
    let mut next = None;
    while let Some(first) = next.take().or_else(|| asked.recv().ok()) {
        // only the session asked for last matters
        let mut asks: Vec<Ask> = std::iter::once(first).chain(asked.try_iter()).collect();
        let last = asks.iter().rposition(|a| matches!(a, Ask::Open { .. })).unwrap_or(0);
        let mut near = None;
        for a in asks.drain(last..) {
            if let Ask::Near(names) = a {
                near = Some(names);
                continue;
            }
            if let Some((turn, answer)) = open.answer(a)
                && to.send(Msg::Read(turn, answer)).is_err()
            {
                return;
            }
        }
        if let Some(names) = near {
            open.near.retain(|n| names.contains(&n.name));
            // one at a time, and none once something is asked
            for name in names {
                match asked.try_recv() {
                    Ok(a) => {
                        next = Some(a);
                        break;
                    }
                    Err(_) => open.preload(name),
                }
            }
        }
    }
}

/// The open session, and which one it is.
#[derive(Default)]
pub struct Reader {
    session: Option<(u64, Session)>,
    near: Vec<Near>,
}

/// A session read before it was asked for.
struct Near {
    name: Arc<str>,
    session: Session,
    tail: Window,
}

impl Reader {
    fn preload(&mut self, name: Arc<str>) {
        let path = std::path::Path::new(&*name);
        // a database is read whole: not worth it for a maybe
        if self.near.iter().any(|n| n.name == name) || !path.is_file() || crate::sqlite::is_database(path) {
            return;
        }
        if let Ok(session) = Session::open(&name)
            && let Ok(tail) = session.tail()
        {
            self.near.push(Near { name, session, tail });
        }
    }

    /// One that was read before, if its file is still the same.
    fn preloaded(&mut self, name: &str) -> Option<Near> {
        let i = self.near.iter().position(|n| &*n.name == name)?;
        let near = self.near.swap_remove(i);
        let now = std::fs::metadata(name).ok().map(|m| Stamp::of(&m))?;
        (near.session.stamp == Some(now)).then_some(near)
    }

    pub fn answer(&mut self, ask: Ask) -> Option<(u64, Answer)> {
        if let Ask::Open { turn, name } = &ask {
            self.session = None;
            if let Some(n) = self.preloaded(name) {
                let answer = Answer::Fresh { window: n.tail, size: n.session.size, at_end: true };
                self.session = Some((*turn, n.session));
                return Some((*turn, answer));
            }
            match Session::open(name) {
                Ok(s) => self.session = Some((*turn, s)),
                Err(e) => return Some((*turn, Answer::Failed(e))),
            }
        }
        let (open, s) = self.session.as_ref()?;
        let turn = match ask {
            Ask::Open { turn, .. }
            | Ask::Head { turn }
            | Ask::Tail { turn }
            | Ask::Before { turn, .. }
            | Ask::After { turn, .. }
            | Ask::More { turn, .. } => turn,
            Ask::Near(_) => return None,
        };
        if turn != *open {
            return None;
        }
        let fresh = |at_end| move |window| Answer::Fresh { window, size: s.size, at_end };
        let answer = match ask {
            Ask::Open { .. } | Ask::Tail { .. } => s.tail().map(fresh(true)),
            Ask::Head { .. } => s.head().map(fresh(false)),
            Ask::Before { at, .. } => s.before(at).map(Answer::Before),
            Ask::After { at, .. } => s.after(at).map(Answer::After),
            Ask::More { start, end, most, .. } => s.row(start, end, most).map(Answer::Row),
            Ask::Near(_) => return None,
        };
        Some((turn, answer.unwrap_or_else(|e| Answer::Failed(format!("It can't be read: {e}")))))
    }
}

#[derive(Default)]
struct Queue {
    /// What hasn't been read, by name. The lists below may name what isn't here any more.
    waiting: HashMap<Arc<str>, Want>,
    /// On the screen now, the first one last.
    now: Vec<Arc<str>>,
    /// The rest, newest last.
    later: Vec<Arc<str>>,
}

type Shared = (Mutex<Queue>, Condvar);

/// The threads that read the starts of sessions for the list: some for files, and one for databases, which can be
/// slow and would hold back the files.
pub struct Labels {
    files: Arc<Shared>,
    databases: Arc<Shared>,
}

const FILE_WORKERS: usize = 3;
const BATCH: usize = 32;

impl Labels {
    #[must_use]
    pub fn new(to: &Sender<Msg>, keeper: &Sender<Note>) -> Self {
        let queue = |workers| {
            let all = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
            for _ in 0..workers {
                let (all, to, keeper) = (Arc::clone(&all), to.clone(), keeper.clone());
                std::thread::spawn(move || {
                    loop {
                        let some = take(&all);
                        let read = some.iter().map(|w| (w, label(&w.name, w.known.as_deref())));
                        let read: Vec<_> = read.map(|(w, l)| (Arc::clone(&w.name), w.stamp, l)).collect();
                        let shown = read.iter().map(|(n, _, l)| (Arc::clone(n), l.clone())).collect();
                        if to.send(Msg::Labels(shown)).is_err() {
                            return;
                        }
                        let _ = keeper.send(Note::Labels(read));
                    }
                });
            }
            all
        };
        Labels { files: queue(FILE_WORKERS), databases: queue(1) }
    }

    /// Read these, newest first. One that is waiting already is read once, as it is now.
    pub fn add(&self, some: Vec<Want>) {
        let (databases, files): (Vec<_>, Vec<_>) = some.into_iter().partition(|w| w.in_database);
        for (q, mut some) in [(&self.files, files), (&self.databases, databases)] {
            if some.is_empty() {
                continue;
            }
            some.sort_by_key(|w| w.stamp.mtime);
            let mut lock = q.0.lock().unwrap_or_else(PoisonError::into_inner);
            for w in some {
                let name = Arc::clone(&w.name);
                if lock.waiting.insert(Arc::clone(&name), w).is_none() {
                    lock.later.push(name);
                }
            }
            drop(lock);
            q.1.notify_all();
        }
    }

    /// Read the ones on the screen before anything else.
    pub fn first(&self, some: &[Arc<str>]) {
        for q in [&self.files, &self.databases] {
            q.0.lock().unwrap_or_else(PoisonError::into_inner).now = some.to_vec();
            q.1.notify_all();
        }
    }
}

/// The next few to read. While there are some on the screen, few at a time, so that every thread has some of them.
fn take(all: &Shared) -> Vec<Want> {
    let mut lock = all.0.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let q = &mut *lock;
        let mut out = Vec::new();
        while out.len() < 4
            && let Some(name) = q.now.pop()
        {
            out.extend(q.waiting.remove(&name));
        }
        if out.is_empty() {
            while out.len() < BATCH
                && let Some(name) = q.later.pop()
            {
                out.extend(q.waiting.remove(&name));
            }
        }
        if !out.is_empty() {
            return out;
        }
        lock = all.1.wait(lock).unwrap_or_else(PoisonError::into_inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn what_was_read_ahead_is_only_used_while_it_is_true() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let mut say = |text: &str| {
            writeln!(
                f,
                "{{\"type\":\"user\",\"uuid\":\"u\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}"
            )
            .unwrap();
            f.flush().unwrap();
            Arc::<str>::from(f.path().to_str().unwrap())
        };
        let name = say("one");
        let mut r = Reader::default();
        let mut rows = |r: &mut Reader, turn| match r.answer(Ask::Open { turn, name: Arc::clone(&name) }) {
            Some((_, Answer::Fresh { window, .. })) => window.rows.len(),
            other => panic!("{other:?}"),
        };
        r.preload(Arc::clone(&name));
        assert_eq!((r.near.len(), rows(&mut r, 1), r.near.len()), (1, 1, 0));
        r.preload(Arc::clone(&name));
        say("two");
        assert_eq!(rows(&mut r, 2), 2);
    }
}
