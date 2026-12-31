//! The list of every session on this machine, and the reader beside it. The design is docs/ct-viewer.md.
//!
//! The screen's thread owns all state and reads no files: it waits on one channel, takes all that is there, and
//! draws once. Nothing here writes to a session or its folder.

pub mod app;
pub mod list;
pub mod pane;
pub mod session;
pub mod term;
pub mod text;
pub mod work;

use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use app::App;
use work::Msg;

use crate::env::Env;

/// How long the first screen waits for the sessions to be found.
const FIRST_SCREEN: Duration = Duration::from_millis(25);
/// Ages are shown to the minute.
const AGES: Duration = Duration::from_secs(30);

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn input(to: Sender<Msg>) {
    std::thread::spawn(move || {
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
    let (to, from) = channel();
    work::find(env.clone(), to.clone());
    let (ask, labels) = (work::reader(to.clone()), work::Labels::new(&to));
    signals(to.clone())?;
    let gone = to.clone();
    let screen = term::Screen::open(move || {
        let _ = gone.send(Msg::Stop);
    })?;
    input(to);
    let mut app = App::new(env, term::size());
    let mut drawn = false;
    while !app.ended {
        let wait = if drawn { AGES } else { FIRST_SCREEN.saturating_sub(began.elapsed()) };
        match from.recv_timeout(wait) {
            Ok(msg) => app.handle(msg),
            Err(RecvTimeoutError::Timeout) => drawn = true,
            Err(RecvTimeoutError::Disconnected) => break,
        }
        for msg in from.try_iter() {
            app.handle(msg);
        }
        if app.all_found() {
            drawn = true;
        }
        if !drawn {
            continue;
        }
        let frame = app.frame(now());
        for a in app.pane.asks.drain(..) {
            let _ = ask.send(a);
        }
        if !app.unread.is_empty() {
            labels.add(std::mem::take(&mut app.unread));
        }
        labels.first(app.list.unread());
        screen.show(frame);
    }
    Ok(())
}
