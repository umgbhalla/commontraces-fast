//! The screens: every session of Claude Code and Codex on this machine, and the one that is open.
//!
//! The screen's thread owns all state and reads no files: it waits on one channel, takes all that is there, and draws
//! once.

pub mod app;
pub mod doctor;
pub mod list;
pub mod load;
pub mod page;
pub mod render;

use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use ct_trace::Homes;

use app::App;
use load::Msg;

use crate::env::Env;
use crate::listing::now;
use crate::viewer::term;

/// Ages are shown to the minute.
const AGES: Duration = Duration::from_secs(20);
/// How long the first screen waits for something to show.
const FIRST: Duration = Duration::from_millis(90);

#[must_use]
pub fn homes(env: &Env) -> Homes {
    let at = |var: &str, or: &str| env.var(var).map_or_else(|| std::path::Path::new(&env.home).join(or), Into::into);
    Homes { claude: at("CLAUDE_CONFIG_DIR", ".claude"), codex: at("CODEX_HOME", ".codex"), cache: env.cache_dir() }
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

/// Run until the person leaves.
pub fn run(env: &Env) -> std::io::Result<()> {
    let began = Instant::now();
    ct_sys::matters(ct_sys::Matters::Now);
    let (to, from) = channel();
    let homes = homes(env);
    let listers = load::lister(&homes, &to);
    signals(to.clone())?;
    let gone = to.clone();
    let screen = term::Screen::open(move || {
        let _ = gone.send(Msg::Stop);
    })?;
    input(to.clone());
    let mut app = App::new(homes, &env.home, to, term::size(), env.var("NO_COLOR").is_none());
    let mut shows_list = true;
    let mut wait = FIRST;
    while !app.ended {
        match from.recv_timeout(wait) {
            Ok(msg) => {
                app.handle(msg);
                from.try_iter().for_each(|m| app.handle(m));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        // the first screen has everything on it, when that takes no longer than a person would notice
        let left = FIRST.saturating_sub(began.elapsed());
        if !app.is_ready() && !left.is_zero() && !app.ended {
            wait = left;
            continue;
        }
        wait = AGES;
        screen.show(app.frame(now()));
        if shows_list != app.shows_list() {
            shows_list = !shows_list;
            for l in &listers {
                let _ = l.send(shows_list);
            }
        }
    }
    drop(screen);
    if let Some(bug) = crate::guard::last() {
        eprintln!("{bug}");
    }
    Ok(())
}
