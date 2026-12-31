//! The list of every session on this machine, and the reader beside it. The design is docs/ct-viewer.md.
//!
//! The screen's thread owns all state and reads no files: it waits on one channel, takes all that is there, and
//! draws once. Nothing here writes to a session or its folder: the only files written are the catalog and
//! gitleaks, in ct's own cache folder.

pub mod app;
pub mod bench;
pub mod catalog;
pub mod find;
pub mod index;
pub mod keeper;
pub mod list;
pub mod pane;
pub mod search;
pub mod session;
pub mod stage;
pub mod term;
pub mod text;
pub mod tree;
pub mod watch;
pub mod work;

use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use app::App;
use keeper::Note;
use work::Msg;

use crate::env::Env;

/// How long the first screen waits for the sessions to be found.
const FIRST_SCREEN: Duration = Duration::from_millis(25);
/// Ages are shown to the minute.
const AGES: Duration = Duration::from_secs(30);
/// What nobody asked for is drawn no more often than twice in this time. One thing that happens is often heard of
/// twice, for the list and for the reader: the second doesn't have to wait for its turn.
const REPAINT: Duration = Duration::from_millis(16);

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn input(to: Sender<Msg>) {
    std::thread::spawn(move || {
        ct_sys::matters(ct_sys::Matters::Now);
        while let Ok(e) = crossterm::event::read() {
            if to.send(Msg::Input(e)).is_err() {
                return;
            }
        }
        let _ = to.send(Msg::Stop);
    });
}

#[cfg(unix)]
fn signals(to: Sender<Msg>) -> std::io::Result<()> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let mut all = signal_hook::iterator::Signals::new([SIGHUP, SIGINT, SIGTERM])?;
    std::thread::spawn(move || {
        for _ in all.forever() {
            let _ = to.send(Msg::Stop);
        }
    });
    Ok(())
}
#[cfg(not(unix))]
fn signals(_: Sender<Msg>) -> std::io::Result<()> {
    Ok(())
}

/// Run the viewer until the person leaves it.
pub fn run(env: &Env) -> std::io::Result<()> {
    let began = Instant::now();
    ct_sys::matters(ct_sys::Matters::Now);
    let (to, from) = channel();
    let (keeper, labels) = keeper::start(env, to.clone());
    let ask = work::reader(env, to.clone());
    let finder = find::Finder::start(to.clone());
    let watch = watch::Watch::start(keeper.clone(), ask.clone());
    let _ = keeper.send(Note::Watch(Arc::clone(&watch)));
    signals(to.clone())?;
    let gone = to.clone();
    let screen = term::Screen::open(move || {
        let _ = gone.send(Msg::Stop);
    })?;
    input(to);
    let mut app = App::new(env, term::size());
    let mut drawn: Option<Instant> = None;
    let mut before: Option<Instant> = None;
    let mut shows_list = true;
    while !app.ended {
        // Take all that is there. What nobody waits for is taken for a little longer, and drawn at once.
        let mut news = false;
        let mut wait = if drawn.is_some() { AGES } else { FIRST_SCREEN.saturating_sub(began.elapsed()) };
        loop {
            let msg = match from.recv_timeout(wait) {
                Ok(msg) => msg,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            };
            let mut urgent = false;
            for msg in std::iter::once(msg).chain(from.try_iter()) {
                // what is added at the end of a session comes as often as its agent writes
                let added = matches!(msg, Msg::Read(_, work::Answer::After(_))) && app.pane.follows();
                urgent |= msg.is_urgent() && !added;
                if matches!(msg, Msg::Input(crossterm::event::Event::FocusGained)) {
                    let _ = keeper.send(Note::Sweep);
                }
                news |= app.handle(msg);
            }
            for a in app.pane.asks.drain(..) {
                ask.send(a);
            }
            wait = match drawn {
                Some(_) if !news => AGES,
                Some(_) if !urgent => before.map_or(Duration::ZERO, |at| REPAINT.saturating_sub(at.elapsed())),
                Some(_) => break,
                None if app.is_checked() || app.ended => break,
                None => FIRST_SCREEN.saturating_sub(began.elapsed()),
            };
            if wait.is_zero() {
                break;
            }
        }
        (before, drawn) = (drawn, Some(Instant::now()));
        let frame = app.frame(now());
        for a in app.pane.asks.drain(..) {
            ask.send(a);
        }
        app.finds.drain(..).for_each(|f| finder.send(f));
        let unread = app.list.unread();
        if !unread.is_empty() {
            labels.first(&unread);
        }
        screen.show(frame);
        let rows = if app.shows_list() { app.list.in_sight() } else { vec![] };
        watch.screen(app.pane.name.as_ref(), rows);
        if shows_list != app.shows_list() {
            shows_list = !shows_list;
            let _ = keeper.send(Note::Shown(shows_list));
        }
    }
    drop(screen);
    keeper::stop(&keeper);
    if let Some(bug) = crate::guard::last() {
        eprintln!("{bug}");
    }
    Ok(())
}
