//! The threads that read. The screen's thread asks, and gets its answers as messages.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ct_core::trace::how_big;
use ct_core::view::{Event, Format};
use ct_sys::{Matters, matters};

use super::catalog::{Catalog, Stamp};
use super::index::{self, Hints, Index};
use super::keeper::Note;
use super::search::Query;
use super::session::{Label, News, Row, Session, Title, Window, label};
use super::tree::{Change, Want};
use crate::env::Env;
use crate::guard::safely;
use crate::prep::{Pass, prep};
use crate::sqlite::DbRow;

/// One thing that is shown: where its row starts, and which of the row's events it is.
pub type Thing = (u64, usize);

/// What the reader is asked. turn tells one opened session from the next.
#[derive(Clone, Debug)]
pub enum Ask {
    Open {
        turn: u64,
        name: Arc<str>,
    },
    /// Clean a session, and open what comes out.
    Clean {
        turn: u64,
        name: Arc<str>,
    },
    /// It has been cleaned, or that failed.
    Cleaned {
        turn: u64,
        name: Arc<str>,
        made: Result<(Arc<Vec<DbRow>>, Summary), String>,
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
    /// The rows from here on, after the session was found to be another. From its end if no row starts here now.
    Again {
        turn: u64,
        at: u64,
    },
    More {
        turn: u64,
        start: u64,
        end: u64,
        most: usize,
    },
    /// The next thing the person said, after a place or before it.
    Mine {
        turn: u64,
        at: u64,
        down: bool,
    },
    /// The results of these calls, by the ids of the calls.
    Results {
        turn: u64,
        calls: Vec<(Thing, String)>,
    },
    /// Look for this in the whole session, or stop looking. Each search has a number.
    Search {
        turn: u64,
        search: u64,
        query: Option<Arc<Query>>,
    },
    /// Sessions that may be opened next. They are read when there is nothing else to do.
    Near(Vec<Arc<str>>),
    /// Something may have happened to the open session's file.
    Look,
    /// The index that was being made, and which one it is.
    Indexed(u64, Index),
}

/// What cleaning a session did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    /// How many values were taken out.
    pub replaced: usize,
    /// How many rows still look as if they had a secret in them.
    pub left: usize,
    /// Whether gitleaks read it. Only a person can turn it off: when it fails, nothing is shown.
    pub gitleaks: bool,
    /// Whether the privacy model looked for names, or why it didn't.
    pub model: Result<(), String>,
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
    /// What the reader is busy with.
    Busy(String),
    /// The rows that come next are cleaned ones.
    Cleaned(Summary),
    /// The same place in what the session is now.
    Again {
        window: Window,
        size: u64,
    },
    /// The next thing the person said is its first row. None when there isn't one.
    Mine(Option<Window>),
    Before(Window),
    After(Window),
    Row(Row),
    Results(Vec<(Thing, Far)>),
    /// Where every row starts.
    Indexed(Vec<u64>),
    /// The session has more rows: how big it is now, where they start, and how many things they show.
    Grown {
        size: u64,
        starts: Vec<u64>,
        things: usize,
    },
    /// Its end, which has no line end and is still so after a while.
    Loose(Row),
    /// It was cut, replaced or rewritten. This is how big it is now.
    Other {
        size: u64,
    },
    /// Rows that were there have changed, in a database, and there may be more.
    Changed {
        size: u64,
        things: usize,
    },
    /// Where a search found something, and how much is left to look through. None for rows that came later.
    Hits {
        search: u64,
        hits: Vec<Thing>,
        left: Option<u64>,
    },
    /// Whether its file is gone.
    Gone(bool),
    Failed(String),
}

/// The result of a call that isn't among the rows that are loaded.
#[derive(Clone, Debug)]
pub enum Far {
    Here(Box<Event>),
    /// The whole session has been looked through.
    NotYet,
    /// The agent's format doesn't tie results to calls.
    Unknown,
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
    /// How far the search in all sessions has come.
    Found(super::find::Found),
    Read(u64, Answer),
    /// The terminal is gone, or a signal said to stop.
    Stop,
}

impl Msg {
    /// Whether the person is waiting for it. The rest is drawn a few times in a hundredth of a second at most.
    #[must_use]
    pub fn is_urgent(&self) -> bool {
        match self {
            Msg::Input(_) | Msg::Newest | Msg::Checked | Msg::Stop => true,
            Msg::Read(_, a) => !matches!(a, Answer::Grown { .. } | Answer::Loose(_) | Answer::Indexed(_)),
            _ => false,
        }
    }
}

/// Where to ask the reader.
#[derive(Clone)]
pub struct Asker {
    to: Sender<Ask>,
    /// The turn asked for last. Work for one before it ends early.
    wanted: Arc<AtomicU64>,
}

impl Asker {
    pub fn send(&self, ask: Ask) {
        if let Ask::Open { turn, .. } | Ask::Clean { turn, .. } = &ask {
            self.wanted.store(*turn, Ordering::Relaxed);
        }
        let _ = self.to.send(ask);
    }
}

/// The thread that has the open session.
#[must_use]
pub fn reader(env: &Env, to: Sender<Msg>) -> Asker {
    let (ask, asked) = channel();
    let asker = Asker { to: ask, wanted: Arc::default() };
    let (me, env) = (asker.clone(), env.clone());
    std::thread::spawn(move || read(&env, &asked, &me, &to));
    asker
}

/// The open session is looked at this often, whatever is heard of its file.
const BACKSTOP: Duration = Duration::from_secs(1);
/// A database that was just written to is looked at again this soon.
const SOON: Duration = Duration::from_millis(10);
/// A session is indexed when it has been open for this long. One that is only passed by isn't.
const SETTLED: Duration = Duration::from_millis(100);
/// While a search goes on, what it finds is given this often.
const SAY_HITS: Duration = Duration::from_millis(16);

fn read(env: &Env, asked: &Receiver<Ask>, me: &Asker, to: &Sender<Msg>) {
    matters(Matters::Now);
    let mut open = Reader { wanted: Arc::clone(&me.wanted), ..Reader::default() };
    let (mut next, mut look_at) = (None, Instant::now() + BACKSTOP);
    let mut rest_until = Instant::now();
    let say = |answers: Vec<(u64, Answer)>| answers.into_iter().all(|(t, a)| to.send(Msg::Read(t, a)).is_ok());
    loop {
        let until = open.index_at.map_or(look_at, |at| at.min(look_at));
        let first = match next.take() {
            Some(a) => Some(a),
            None => match asked.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(a) => Some(a),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            },
        };
        // only the session asked for last matters
        let mut asks: Vec<Ask> = first.into_iter().chain(asked.try_iter()).collect();
        let last = asks.iter().rposition(|a| matches!(a, Ask::Open { .. } | Ask::Clean { .. })).unwrap_or(0);
        let (mut near, mut look) = (None, Instant::now() >= look_at);
        for a in asks.drain(last..) {
            // after its end has been read, the end may be one without a line end
            look |= matches!(a, Ask::Look | Ask::Open { .. } | Ask::Tail { .. });
            let answers = match a {
                Ask::Near(names) => {
                    near = Some(names);
                    continue;
                }
                Ask::Look => continue,
                a => safely(|| match a {
                    Ask::Search { turn, search, query } => {
                        open.search(turn, search, query, to);
                        vec![]
                    }
                    Ask::Clean { turn, name } => {
                        open.leave();
                        clean(env.clone(), turn, name, me.clone(), to.clone());
                        vec![]
                    }
                    Ask::Cleaned { turn, name, made } => open.cleaned(turn, &name, made),
                    Ask::Indexed(which, index) => open.indexed(which, index),
                    a => open.answer(a).into_iter().collect(),
                }),
            };
            if !say(answers.unwrap_or_else(|bug| open.broke(bug))) {
                return;
            }
        }
        if look && Instant::now() < rest_until {
            // a database that is written to all the time is looked at only so often
            look_at = look_at.min(rest_until);
        } else if look {
            let began = Instant::now();
            let answers = safely(|| open.look().into_iter().chain(std::mem::take(&mut open.more)).collect());
            if !say(answers.unwrap_or_else(|bug| open.broke(bug))) {
                return;
            }
            rest_until = Instant::now() + 4 * began.elapsed();
            let soon = open.session.as_ref().is_some_and(|(_, s)| s.unsettled);
            look_at = if soon { rest_until.max(Instant::now() + SOON) } else { Instant::now() + BACKSTOP };
        }
        if open.index_at.is_some_and(|at| at <= Instant::now()) {
            open.start_index(me);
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
                    // a bug in it shows when it is opened
                    Err(_) => drop(safely(|| open.preload(name))),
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
    /// The one that couldn't be opened. It is tried again.
    failed: Option<(u64, Arc<str>)>,
    /// Whether it was said that its file is gone.
    gone: bool,
    /// Where the results of calls may be, once all of the session has been looked through.
    hints: Option<Hints>,
    /// Which index is wanted: another file under the same name has another.
    which: Arc<AtomicU64>,
    index_at: Option<Instant>,
    /// Calls whose results are wanted when the index is there.
    pending: Vec<(Thing, String)>,
    /// What is looked for, and the number of the search. The number is shared with the threads that look.
    query: Option<Arc<Query>>,
    search: Arc<AtomicU64>,
    /// Answers that go after the one that is given.
    more: Vec<(u64, Answer)>,
    wanted: Arc<AtomicU64>,
}

/// A session read before it was asked for.
struct Near {
    name: Arc<str>,
    session: Session,
    tail: Window,
}

fn unreadable(e: &std::io::Error) -> Answer {
    Answer::Failed(format!("It can't be read: {e}"))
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

    /// Drop what is known of the file that was read, and index the one there is now.
    fn start_over(&mut self) {
        self.which.fetch_add(1, Ordering::Relaxed);
        (self.hints, self.gone) = (None, false);
        self.pending.clear();
        self.query = None;
        let file = self.session.as_ref().is_some_and(|(_, s)| s.stamp.is_some() && !s.is_document());
        self.index_at = file.then(|| Instant::now() + SETTLED);
    }

    fn open(&mut self, turn: u64, name: Arc<str>) -> Answer {
        (self.session, self.failed) = (None, None);
        let answer = if let Some(n) = self.preloaded(&name) {
            let size = n.session.size;
            self.session = Some((turn, n.session));
            Answer::Fresh { window: n.tail, size, at_end: true }
        } else {
            match Session::open(&name).and_then(|s| s.tail().map(|w| (s, w)).map_err(|e| e.to_string())) {
                Ok((s, window)) => {
                    let size = s.size;
                    self.session = Some((turn, s));
                    Answer::Fresh { window, size, at_end: true }
                }
                Err(e) => {
                    self.failed = Some((turn, name));
                    Answer::Failed(e)
                }
            }
        };
        self.start_over();
        answer
    }

    /// A bug showed in the session that is open.
    fn broke(&mut self, bug: String) -> Vec<(u64, Answer)> {
        self.leave();
        vec![(self.wanted.load(Ordering::Relaxed), Answer::Failed(bug))]
    }

    /// Leave the session that is open.
    fn leave(&mut self) {
        (self.session, self.failed) = (None, None);
        self.start_over();
    }

    /// A session has been cleaned: open what came out, if it is still wanted.
    fn cleaned(
        &mut self,
        turn: u64,
        name: &str,
        made: Result<(Arc<Vec<DbRow>>, Summary), String>,
    ) -> Vec<(u64, Answer)> {
        if turn != self.wanted.load(Ordering::Relaxed) {
            return vec![];
        }
        let (rows, summary) = match made {
            Ok(m) => m,
            Err(why) => return vec![(turn, Answer::Failed(why))],
        };
        let s = Session::made(name, rows);
        let size = s.size;
        let window = s.tail().map(|window| Answer::Fresh { window, size, at_end: true });
        self.session = Some((turn, s));
        self.start_over();
        vec![(turn, Answer::Cleaned(summary)), (turn, window.unwrap_or_else(|e| unreadable(&e)))]
    }

    pub fn answer(&mut self, ask: Ask) -> Option<(u64, Answer)> {
        let turn = match ask {
            Ask::Open { turn, name } => return Some((turn, self.open(turn, name))),
            Ask::Look => return self.look(),
            Ask::Near(_) | Ask::Indexed(..) | Ask::Search { .. } | Ask::Clean { .. } | Ask::Cleaned { .. } => {
                return None;
            }
            Ask::Head { turn }
            | Ask::Tail { turn }
            | Ask::Before { turn, .. }
            | Ask::After { turn, .. }
            | Ask::Again { turn, .. }
            | Ask::More { turn, .. }
            | Ask::Mine { turn, .. }
            | Ask::Results { turn, .. } => turn,
        };
        let (_, s) = self.session.as_mut().filter(|s| s.0 == turn)?;
        let size = s.size;
        if matches!(ask, Ask::Tail { .. } | Ask::Again { .. } | Ask::After { .. } | Ask::Mine { .. }) {
            s.loose_again();
        }
        let answer = match ask {
            Ask::Tail { .. } => s.tail().map(|window| Answer::Fresh { window, size, at_end: true }),
            Ask::Head { .. } => s.head().map(|window| Answer::Fresh { window, size, at_end: false }),
            Ask::Again { at, .. } => match s.again(at) {
                Ok(Some(window)) => Ok(Answer::Again { window, size }),
                Ok(None) => s.tail().map(|window| Answer::Fresh { window, size, at_end: true }),
                Err(e) => Err(e),
            },
            Ask::Before { at, .. } => s.before(at).map(Answer::Before),
            Ask::After { at, .. } => s.after(at).map(Answer::After),
            Ask::More { start, end, most, .. } => s.row(start, end, most).map(Answer::Row),
            Ask::Mine { at, down, .. } => {
                let wanted = &self.wanted;
                s.mine(at, down, || wanted.load(Ordering::Relaxed) > turn).map(Answer::Mine)
            }
            Ask::Results { calls, .. } => {
                if s.pairs() && s.file().is_some() && self.hints.is_none() {
                    self.pending.extend(calls);
                    self.index_at = self.index_at.map(|_| Instant::now());
                    return None;
                }
                Ok(self.results(calls))
            }
            _ => return None,
        };
        Some((turn, answer.unwrap_or_else(|e| unreadable(&e))))
    }

    fn results(&self, calls: Vec<(Thing, String)>) -> Answer {
        let Some((_, s)) = &self.session else { return Answer::Results(vec![]) };
        let find = |(thing, call): (Thing, String)| {
            let places = self.hints.as_ref().map(|h| h.of(&call)).unwrap_or_default();
            let far = match s.result(&call, thing.0, &places) {
                _ if !s.pairs() => Far::Unknown,
                Ok(Some((_, e))) => Far::Here(e.into()),
                Ok(None) => Far::NotYet,
                Err(_) => Far::Unknown,
            };
            (thing, far)
        };
        Answer::Results(calls.into_iter().map(find).collect())
    }

    /// See what has happened to the file since it was last looked at.
    pub fn look(&mut self) -> Option<(u64, Answer)> {
        if let Some((turn, name)) = self.failed.clone() {
            return Some((turn, self.open(turn, name))).filter(|a| !matches!(a.1, Answer::Failed(_)));
        }
        let (turn, s) = self.session.as_mut()?;
        let (turn, before) = (*turn, s.size);
        let answer = match s.follow().ok()? {
            News::Nothing if self.gone => Answer::Gone(false),
            News::Nothing => return None,
            News::Gone if self.gone => return None,
            News::Gone => Answer::Gone(true),
            News::Loose(row) => Answer::Loose(row),
            News::Grown { starts, things } => {
                let size = s.size;
                if let (Some(h), Some((f, format))) = (&mut self.hints, s.file())
                    && let Some(more) = index::build(&f, format, before, size, &|| false)
                {
                    h.add(more.hints);
                }
                if let Some(q) = &self.query {
                    let mut hits = vec![];
                    let found = match s.file() {
                        Some((f, format)) => q.in_file(&f, format, before..size, &|| false, |h, _| hits.extend(h)),
                        None => s.search_rows(before..size, q, &|| false, |h, _| hits.extend(h)),
                    };
                    if found.is_ok() && !hits.is_empty() {
                        let search = self.search.load(Ordering::Relaxed);
                        self.more.push((turn, Answer::Hits { search, hits, left: None }));
                    }
                }
                Answer::Grown { size, starts, things }
            }
            News::Changed { things } => Answer::Changed { size: s.size, things },
            News::Other => {
                if !s.renew().ok()? {
                    return None;
                }
                let size = s.size;
                self.start_over();
                Answer::Other { size }
            }
        };
        if let Answer::Gone(gone) = answer {
            self.gone = gone;
        }
        Some((turn, answer))
    }

    /// Look for something in all of the session, on threads of its own.
    fn search(&mut self, turn: u64, search: u64, query: Option<Arc<Query>>, to: &Sender<Msg>) {
        self.search.store(search, Ordering::Relaxed);
        self.query.clone_from(&query);
        let Some((q, (_, s))) = query.zip(self.session.as_ref().filter(|s| s.0 == turn)) else { return };
        let (size, file) = (s.size, s.file());
        let rows = if file.is_none() { s.another() } else { Err(String::new()) };
        let (which, mine) = (Arc::clone(&self.which), self.which.load(Ordering::Relaxed));
        let (now, to) = (Arc::clone(&self.search), to.clone());
        std::thread::spawn(move || {
            matters(Matters::Later);
            let stop = || now.load(Ordering::Relaxed) != search || which.load(Ordering::Relaxed) != mine;
            let (mut found, mut said_at) = (vec![], None::<Instant>);
            let mut give = |hits: Vec<Thing>, left: u64| {
                found.extend(hits);
                let first = said_at.is_none() && !found.is_empty();
                if first || left == 0 || said_at.is_some_and(|at| at.elapsed() > SAY_HITS) {
                    said_at = Some(Instant::now());
                    let hits = std::mem::take(&mut found);
                    let _ = to.send(Msg::Read(turn, Answer::Hits { search, hits, left: Some(left) }));
                }
            };
            let done = safely(|| match file {
                Some((f, format)) => q.in_file(&f, format, 0..size, &stop, &mut give),
                None => match rows {
                    Ok(s) => s.search_rows(0..size.min(s.size), &q, &stop, &mut give),
                    Err(e) => Err(std::io::Error::other(e)),
                },
            });
            // what can't be read has no more hits
            if !matches!(done, Ok(Ok(()))) || size == 0 {
                give(vec![], 0);
            }
        });
    }

    fn start_index(&mut self, me: &Asker) {
        self.index_at = None;
        let Some((turn, s)) = &self.session else { return };
        let Some((file, format)) = s.file() else { return };
        let (turn, size, me) = (*turn, s.size, me.clone());
        let (which, mine) = (Arc::clone(&self.which), self.which.load(Ordering::Relaxed));
        std::thread::spawn(move || {
            matters(Matters::Later);
            let stop = || which.load(Ordering::Relaxed) != mine || me.wanted.load(Ordering::Relaxed) > turn;
            if let Ok(Some(index)) = safely(|| index::build(&file, format, 0, size, &stop)) {
                me.send(Ask::Indexed(mine, index));
            }
        });
    }

    /// The index is there: take it, with what was added to the file while it was made.
    fn indexed(&mut self, which: u64, mut index: Index) -> Vec<(u64, Answer)> {
        let Some((turn, s)) = self.session.as_ref().filter(|_| which == self.which.load(Ordering::Relaxed)) else {
            return vec![];
        };
        if s.size > index.size
            && let Some((f, format)) = s.file()
        {
            // without the rest it would be wrong
            let Some(more) = index::build(&f, format, index.size, s.size, &|| false) else { return vec![] };
            index.starts.extend(more.starts);
            index.hints.add(more.hints);
        }
        let turn = *turn;
        self.hints = Some(index.hints);
        let mut out = vec![(turn, Answer::Indexed(index.starts))];
        let pending = std::mem::take(&mut self.pending);
        if !pending.is_empty() {
            out.push((turn, self.results(pending)));
        }
        out
    }
}

/// A session in a larger file isn't cleaned here: it takes some eight times its size in memory, and a trace can be
/// 25 MB at most.
const MOST_CLEANED: u64 = 256 * 1024 * 1024;

/// Clean a session on a thread of its own. When not all of the cleaning could be done, what comes back is why, and
/// none of the text.
fn clean(env: Env, turn: u64, name: Arc<str>, me: Asker, to: Sender<Msg>) {
    static ONE: Mutex<()> = Mutex::new(());
    std::thread::spawn(move || {
        matters(Matters::Later);
        let left = || me.wanted.load(Ordering::Relaxed) != turn;
        // one at a time: what is passed by isn't cleaned
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        if left() {
            return;
        }
        let mut say = |what: &str| {
            let _ = to.send(Msg::Read(turn, Answer::Busy(what.into())));
        };
        let size = std::fs::metadata(&*name).map_or(0, |m| m.len());
        let made = if size > MOST_CLEANED {
            Err(format!("it is {}, and at most {} is cleaned to be looked at", how_big(size), how_big(MOST_CLEANED)))
        } else {
            prep(&env, &name, true, None, &mut say)
        };
        let made = made.and_then(|c| {
            let gitleaks = match c.gitleaks {
                Pass::Failed(why) => return Err(why),
                Pass::Ran(_) => true,
                Pass::Off => false,
            };
            let row = |l: &str| DbRow { format: Format::Pi, role: String::new(), data: l.into() };
            let rows: Vec<DbRow> = c.text.lines().map(row).collect();
            Ok((
                rows.into(),
                Summary {
                    replaced: c.red.replaced().len(),
                    left: c.left.len(),
                    gitleaks,
                    model: c.model.ran.map(drop),
                },
            ))
        });
        let made = made.map_err(|why| format!("It can't be shown cleaned: {why}. c shows it as it was written."));
        me.send(Ask::Cleaned { turn, name, made });
    });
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
                    matters(Matters::Later);
                    loop {
                        let some = take(&all);
                        let (mut read, mut shown) = (vec![], vec![]);
                        for w in some {
                            match safely(|| label(&w.name, w.known.as_deref())) {
                                Ok(l) => {
                                    shown.push((Arc::clone(&w.name), l.clone()));
                                    read.push((w.name, w.stamp, l));
                                }
                                // the keeper isn't told, so it is read again at the next start
                                Err(bug) => shown.push((w.name, Label { folder: None, title: Title::Text(bug) })),
                            }
                        }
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
        let rows = |r: &mut Reader, turn| match r.answer(Ask::Open { turn, name: Arc::clone(&name) }) {
            Some((_, Answer::Fresh { window, .. })) => window.rows.len(),
            other => panic!("{other:?}"),
        };
        r.preload(Arc::clone(&name));
        assert_eq!((r.near.len(), rows(&mut r, 1), r.near.len()), (1, 1, 0));
        r.preload(Arc::clone(&name));
        say("two");
        assert_eq!(rows(&mut r, 2), 2);
    }

    /// Answers come one by one, as the thread gives them.
    #[test]
    fn a_result_far_away_is_found_when_all_has_been_read() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let block = |b: &str| {
            format!("{{\"type\":\"user\",\"uuid\":\"u\",\"message\":{{\"role\":\"user\",\"content\":[{b}]}}}}\n")
        };
        let result = |id: &str, t: &str| {
            block(&format!("{{\"type\":\"tool_result\",\"tool_use_id\":\"{id}\",\"content\":\"{t}\"}}"))
        };
        let text = block("{\"type\":\"text\",\"text\":\"hello\"}").repeat(5000)
            + &result("a", "first")
            + &result("a", "second");
        f.write_all(text.as_bytes()).unwrap();
        f.flush().unwrap();
        let (to, from) = channel();
        let ask = reader(&Env::default(), to);
        let calls = |ids: &[&str]| Ask::Results {
            turn: 1,
            calls: ids.iter().enumerate().map(|(i, id)| ((0, i), (*id).to_owned())).collect(),
        };
        let next = || match from.recv_timeout(Duration::from_secs(10)).unwrap() {
            Msg::Read(1, a) => a,
            _ => panic!(),
        };
        ask.send(Ask::Open { turn: 1, name: f.path().to_str().unwrap().into() });
        ask.send(calls(&["a", "b"]));
        assert!(matches!(next(), Answer::Fresh { at_end: true, .. }));
        let Answer::Indexed(starts) = next() else { panic!() };
        assert_eq!(starts.len(), 5002);
        let Answer::Results(all) = next() else { panic!() };
        assert!(matches!(&all[0].1, Far::Here(e) if e.text == "first") && matches!(all[1].1, Far::NotYet));
        // then the other one comes
        f.write_all(result("b", "late").as_bytes()).unwrap();
        ask.send(Ask::Look);
        assert!(matches!(next(), Answer::Grown { things: 1, starts, .. } if starts == [text.len() as u64]));
        ask.send(calls(&["b"]));
        let Answer::Results(all) = next() else { panic!() };
        assert!(matches!(&all[0].1, Far::Here(e) if e.text == "late"));
        // cut, gone, and there again
        f.as_file().set_len(0).unwrap();
        ask.send(Ask::Look);
        assert!(matches!(next(), Answer::Other { size: 0 }));
        std::fs::remove_file(f.path()).unwrap();
        ask.send(Ask::Look);
        let mut a = next();
        if matches!(a, Answer::Indexed(_)) {
            a = next();
        }
        assert!(matches!(a, Answer::Gone(true)));
        std::fs::write(f.path(), result("c", "new")).unwrap();
        ask.send(Ask::Look);
        assert!(matches!(next(), Answer::Other { size: 1.. }));
    }
}
