//! The threads that read. The screen's thread asks, and gets its answers as messages.

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use super::session::{Label, Row, Session, Window, label};
use crate::env::Env;
use crate::sources::{self, Session as Found};

/// What the reader is asked. turn tells one opened session from the next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Open { turn: u64, name: Arc<str> },
    Head { turn: u64 },
    Tail { turn: u64 },
    Before { turn: u64, at: u64 },
    After { turn: u64, at: u64 },
    More { turn: u64, start: u64, end: u64, most: usize },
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
#[derive(Debug)]
pub enum Msg {
    Input(crossterm::event::Event),
    /// Sessions of one source.
    Found(Vec<Found>),
    /// All sources have been looked in. These databases couldn't be read.
    AllFound(Vec<String>),
    Labels(Vec<(Arc<str>, Label)>),
    Read(u64, Answer),
    /// The terminal is gone, or a signal said to stop.
    Stop,
}

/// Look for sessions, each source on a thread of its own, and say what is found as it is found.
pub fn find(env: Env, to: Sender<Msg>) {
    std::thread::spawn(move || {
        let skipped = sources::discover_each(&env, false, |found| {
            let _ = to.send(Msg::Found(found));
        });
        let _ = to.send(Msg::AllFound(skipped));
    });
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
    while let Ok(first) = asked.recv() {
        // only the session asked for last matters
        let mut asks: Vec<Ask> = std::iter::once(first).chain(asked.try_iter()).collect();
        let last = asks.iter().rposition(|a| matches!(a, Ask::Open { .. })).unwrap_or(0);
        for a in asks.drain(last..) {
            if let Some((turn, answer)) = open.answer(a)
                && to.send(Msg::Read(turn, answer)).is_err()
            {
                return;
            }
        }
    }
}

/// The open session, and which one it is.
#[derive(Default)]
pub struct Reader {
    session: Option<(u64, Session)>,
}

impl Reader {
    pub fn answer(&mut self, ask: Ask) -> Option<(u64, Answer)> {
        if let Ask::Open { turn, name } = &ask {
            self.session = None;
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
        };
        Some((turn, answer.unwrap_or_else(|e| Answer::Failed(format!("It can't be read: {e}")))))
    }
}

/// A session whose folder and title aren't known, and the title its harness keeps.
pub type Unread = (Arc<str>, Option<String>);

#[derive(Default)]
struct Queue {
    /// On the screen now: first.
    now: Vec<Unread>,
    /// The rest, newest last.
    later: Vec<Unread>,
    taken: HashSet<Arc<str>>,
}

/// The threads that read the starts of files, for the list.
pub struct Labels(Arc<(Mutex<Queue>, Condvar)>);

const WORKERS: usize = 4;
const BATCH: usize = 32;

impl Labels {
    #[must_use]
    pub fn new(to: &Sender<Msg>) -> Self {
        let all = Arc::new((Mutex::new(Queue::default()), Condvar::new()));
        for _ in 0..WORKERS {
            let (all, to) = (Arc::clone(&all), to.clone());
            std::thread::spawn(move || {
                loop {
                    let some = take(&all);
                    let read = some.into_iter().map(|(name, known)| {
                        let l = label(&name, known.as_deref());
                        (name, l)
                    });
                    if to.send(Msg::Labels(read.collect())).is_err() {
                        return;
                    }
                }
            });
        }
        Labels(all)
    }

    /// Read these, newest first.
    pub fn add(&self, mut some: Vec<Unread>) {
        some.reverse();
        let mut q = self.0.0.lock().unwrap_or_else(PoisonError::into_inner);
        // what was found first is as new as what is found now: one list, newest last
        q.later.splice(0..0, some);
        drop(q);
        self.0.1.notify_all();
    }

    /// Read these before anything else.
    pub fn first(&self, some: Vec<Unread>) {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner).now = some;
        self.0.1.notify_all();
    }
}

fn take(all: &(Mutex<Queue>, Condvar)) -> Vec<Unread> {
    let mut q = all.0.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        let mut out = Vec::new();
        while out.len() < BATCH {
            // a few at a time while they are on the screen, so all of the threads have some
            let Some(next) =
                q.now.pop().or_else(|| if out.is_empty() || q.now.is_empty() { q.later.pop() } else { None })
            else {
                break;
            };
            if q.taken.insert(Arc::clone(&next.0)) {
                out.push(next);
            }
        }
        if !out.is_empty() {
            return out;
        }
        q = all.1.wait(q).unwrap_or_else(PoisonError::into_inner);
    }
}
