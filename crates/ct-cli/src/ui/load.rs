//! The threads behind the screens: one that lists the sessions again and again, and one for each session that is open.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use ct_trace::{Harness, Homes, Listed, Part, SessionInfo, Source, Step, Trace};

use super::notes::Notes;
use super::review::Subject;
use crate::guard::safely;

/// What reaches the screen's thread.
pub enum Msg {
    Input(crossterm::event::Event),
    /// Every session of one harness. The last is whether it was looked for on the disk, and not only remembered.
    Listed(Harness, Listed, bool),
    /// How many marks each session has.
    Marks(HashMap<String, usize>),
    /// Something of an open session: the number it was opened under, and what it is.
    Page(u64, Box<Answer>),
    /// Whether the terminal's background is dark.
    Dark(bool),
    /// The terminal is gone, or a signal said to stop.
    Stop,
}

pub enum Answer {
    /// What is known of it now that it is open.
    Info(Box<SessionInfo>),
    Part(Part),
    /// All of one step.
    Full(Box<Step>),
    /// Its records as they were written.
    Raw(String, Vec<String>),
    /// What is marked in it.
    Notes(Notes),
    /// The steps that have these words where a page has no text of them.
    Found(String, Vec<String>),
    /// One line for the person.
    Said(String),
    Failed(String),
}

pub enum Ask {
    Full(Step),
    Raw(Step),
    /// Open one of its pictures with the system's own program.
    Picture(Step, usize),
    /// Look for words, in lower case, in all of these steps.
    Find(String, Vec<Step>),
    /// Mark a step, or write on it, or with None take the mark away.
    Mark(String, Option<String>),
    /// Make its review, for the page of this number.
    Review(u64, Box<Subject>),
    /// Whether it is on the screen, and so has to be kept up to date.
    Shown(bool),
}

/// How often an open session is looked at.
const LOOK: Duration = Duration::from_millis(100);
/// How often everything is listed again while the list is on the screen.
const LIST: Duration = Duration::from_secs(2);

/// List what there is, first what is remembered. Something sent to the sender that comes back makes it look now.
pub fn lister(homes: &Homes, to: &Sender<Msg>) -> Vec<Sender<bool>> {
    let start = |harness: Harness| {
        let (tell, told) = channel::<bool>();
        let (homes, to) = (homes.clone(), to.clone());
        std::thread::spawn(move || list(harness, &homes, &to, &told));
        tell
    };
    vec![start(Harness::Codex), start(Harness::Claude)]
}

fn list(harness: Harness, homes: &Homes, to: &Sender<Msg>, told: &Receiver<bool>) {
    let mut before: Vec<SessionInfo> = vec![];
    let (mut shown, mut first) = (true, true);
    // what was there the last time is shown while the files are looked at
    if harness == Harness::Claude
        && let Ok(known) = safely(|| ct_trace::claude::list_quick(homes))
        && !known.sessions.is_empty()
    {
        before.clone_from(&known.sessions);
        let _ = to.send(Msg::Listed(harness, known, false));
    }
    loop {
        let began = Instant::now();
        let listed = safely(|| match harness {
            Harness::Claude => ct_trace::claude::list(homes),
            Harness::Codex => ct_trace::codex::list(homes),
        });
        let listed = listed.unwrap_or_else(|bug| Listed { sessions: vec![], trouble: vec![bug] });
        let failed = listed.sessions.is_empty() && !before.is_empty();
        if first || (!failed && listed.sessions != before) {
            before.clone_from(&listed.sessions);
            if to.send(Msg::Listed(harness, listed, true)).is_err() {
                return;
            }
        }
        first = false;
        // one that takes long isn't done all the time
        let mut end = began + if shown { LIST } else { LIST * 3 }.max(began.elapsed() * 10);
        loop {
            match told.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(now) if now && !shown => (shown, end) = (now, Instant::now()),
                Ok(now) => shown = now,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }
}

/// Count the marks, on a thread of its own.
pub fn marks(notes: &Path, to: &Sender<Msg>) {
    let (notes, to) = (notes.to_owned(), to.clone());
    std::thread::spawn(move || to.send(Msg::Marks(super::notes::counts(&notes))));
}

/// Open a session on a thread of its own. It ends when the sender is dropped.
pub fn open(homes: &Homes, notes: &Path, info: &Arc<SessionInfo>, page: u64, to: &Sender<Msg>) -> Sender<Ask> {
    let (ask, asked) = channel();
    let (homes, info, to, notes) = (homes.clone(), Arc::clone(info), to.clone(), notes.to_owned());
    std::thread::spawn(move || {
        let say = |a: Answer| to.send(Msg::Page(page, a.into())).is_ok();
        say(super::notes::load(&notes, &info.id).map_or_else(Answer::Said, Answer::Notes));
        // for the page of a review
        let give = |page: u64, part: Part| to.send(Msg::Page(page, Answer::Part(part).into())).is_ok();
        let done = safely(|| read(&homes, &notes, &info, &asked, &say, &give));
        if let Err(why) = done.unwrap_or_else(Err) {
            say(Answer::Failed(why));
        }
    });
    ask
}

fn read(
    homes: &Homes,
    notes: &Path,
    info: &SessionInfo,
    asked: &Receiver<Ask>,
    say: &dyn Fn(Answer) -> bool,
    give: &dyn Fn(u64, Part) -> bool,
) -> Result<(), String> {
    let mut trace = ct_trace::open(homes, info)?;
    let mut closed = false;
    let mut early = vec![];
    trace.read(&mut |part| {
        // what was asked meanwhile waits, but one that was closed isn't read to its end
        loop {
            match asked.try_recv() {
                Ok(a) => early.push(a),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    closed = true;
                    return false;
                }
            }
        }
        closed = !say(Answer::Part(part));
        !closed
    })?;
    if closed || !say(Answer::Info(trace.info().clone().into())) {
        return Ok(());
    }
    let mut shown = true;
    let mut early = early.into_iter();
    loop {
        let wait = if shown { LOOK } else { Duration::from_secs(3600) };
        let ask = match early.next().map_or_else(|| asked.recv_timeout(wait), Ok) {
            Ok(a) => Some(a),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let open = match ask {
            Some(Ask::Shown(now)) => {
                shown = now;
                true
            }
            Some(Ask::Mark(step, note)) => {
                let all = super::notes::change(notes, &info.id, &step, note);
                say(all.map_or_else(Answer::Said, Answer::Notes))
            }
            Some(Ask::Review(page, subject)) => {
                let made =
                    safely(|| super::review::make(homes, trace.as_mut(), *subject, &mut |part| give(page, part)));
                made.map_or_else(|bug| say(Answer::Said(bug)), |_| true)
            }
            Some(a) => {
                let answer = safely(|| answer(homes, trace.as_mut(), a));
                say(answer.unwrap_or_else(Answer::Said))
            }
            None => match trace.follow() {
                Ok(Some(part)) => say(Answer::Part(part)) && say(Answer::Info(trace.info().clone().into())),
                Ok(None) => true,
                Err(why) => {
                    // it may be there again later
                    std::thread::sleep(Duration::from_secs(1));
                    say(Answer::Said(why))
                }
            },
        };
        if !open {
            return Ok(());
        }
    }
}

fn answer(homes: &Homes, trace: &mut dyn Trace, ask: Ask) -> Answer {
    match ask {
        Ask::Full(step) => trace.full(&step).map_or_else(Answer::Said, |s| Answer::Full(s.into())),
        Ask::Raw(step) => {
            let one = |from: &Source| trace.raw(from).unwrap_or_else(|why| why);
            Answer::Raw(step.id.clone(), step.from.iter().map(one).collect())
        }
        Ask::Picture(step, n) => Answer::Said(match show_picture(homes, trace, &step, n) {
            Ok(path) => format!("opened {path}"),
            Err(why) => why,
        }),
        Ask::Find(words, steps) => {
            let end = Instant::now() + Duration::from_secs(5);
            let mut found = vec![];
            for s in steps {
                if Instant::now() > end {
                    break;
                }
                let all = trace.full(&s);
                if all.is_ok_and(|s| s.any_text(&mut |t| ct_trace::text::has(t, &words))) {
                    found.push(s.id);
                }
            }
            Answer::Found(words, found)
        }
        Ask::Shown(_) | Ask::Mark(..) | Ask::Review(..) => Answer::Said(String::new()),
    }
}

fn show_picture(homes: &Homes, trace: &mut dyn Trace, step: &Step, n: usize) -> Result<String, String> {
    let all = super::page::pictures(step);
    let p = all.get(n).ok_or("there is no picture here")?;
    let path = if let Some(path) = p.path.as_ref().filter(|p| std::path::Path::new(p).is_file()) {
        path.clone()
    } else {
        let bytes = trace.picture(step, n)?;
        let end = p.kind.rsplit('/').next().filter(|e| e.bytes().all(|b| b.is_ascii_alphanumeric()));
        let end = end.filter(|e| !e.is_empty()).unwrap_or("png");
        let name = format!("{:016x}.{end}", crate::viewer::catalog::hash(&bytes));
        let path = homes.cache.join("pictures").join(name);
        crate::env::write_private(&path, &bytes).map_err(|e| format!("the picture can't be written: {e}"))?;
        path.to_string_lossy().into_owned()
    };
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let null = std::process::Stdio::null;
    let run = std::process::Command::new(program).arg(&path).stdin(null()).stdout(null()).stderr(null()).spawn();
    let mut child = run.map_err(|e| format!("{program} doesn't start: {e}"))?;
    let _ = child.wait();
    Ok(path)
}
