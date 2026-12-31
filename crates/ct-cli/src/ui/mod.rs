//! The screens: every session of Claude Code and Codex on this machine, and the one that is open.
//!
//! The screen's thread owns all state and reads no files: it waits on one channel, takes all that is there, and draws
//! once.

pub mod app;
pub mod doctor;
pub mod list;
pub mod load;
pub mod notes;
pub mod page;
pub mod render;
pub mod review;

use std::sync::mpsc::{RecvTimeoutError, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use ct_trace::Homes;

use app::App;
use load::Msg;

use crate::env::Env;
use crate::listing::now;
use crate::viewer::term;
use crate::viewer::text::{Colours, Depth};

/// Ages are shown to the minute.
const AGES: Duration = Duration::from_secs(20);
/// How long a page waits for the colours of its code, so that it is painted once.
const HOLD: Duration = Duration::from_millis(8);
/// How long to get ready what may be on the screen next, before looking for a key.
const SLICE: Duration = Duration::from_micros(1500);
/// How long the first screen waits for something to show.
const FIRST: Duration = Duration::from_millis(90);

#[must_use]
pub fn homes(env: &Env) -> Homes {
    let at = |var: &str, or: &str| env.var(var).map_or_else(|| std::path::Path::new(&env.home).join(or), Into::into);
    Homes { claude: at("CLAUDE_CONFIG_DIR", ".claude"), codex: at("CODEX_HOME", ".codex"), cache: env.cache_dir() }
}

/// Read the keys. First ask the terminal for its background, when nothing else says what it is.
fn input(to: Sender<Msg>, ask: bool) {
    std::thread::spawn(move || {
        ct_sys::matters(ct_sys::Matters::Now);
        if ask {
            background(&to);
        }
        while let Ok(e) = crossterm::event::read() {
            if to.send(Msg::Input(e)).is_err() {
                return;
            }
        }
        let _ = to.send(Msg::Stop);
    });
}

/// Every terminal answers the second question, and those that know their background the first one before it.
#[cfg(unix)]
fn background(to: &Sender<Msg>) {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    if out.write_all(b"\x1b]11;?\x1b\\\x1b[c").and_then(|()| out.flush()).is_err() {
        return;
    }
    drop(out);
    let input = rustix::stdio::stdin();
    let end = Instant::now() + Duration::from_millis(300);
    let mut got = vec![];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        let wait = Timespec { tv_sec: 0, tv_nsec: left.subsec_nanos().into() };
        let mut fds = [PollFd::new(&input, PollFlags::IN)];
        if left.is_zero() || !matches!(poll(&mut fds, Some(&wait)), Ok(1)) {
            break;
        }
        let mut some = [0; 256];
        match rustix::io::read(input, &mut some) {
            Ok(n) if n > 0 => got.extend(&some[..n]),
            _ => break,
        }
        if answers(&got).2 {
            break;
        }
    }
    let (dark, typed, _) = answers(&got);
    if let Some(dark) = dark {
        let _ = to.send(Msg::Dark(dark));
    }
    for c in typed {
        use crossterm::event::{Event, KeyCode, KeyModifiers};
        let code = if c == '\r' { KeyCode::Enter } else { KeyCode::Char(c) };
        let _ = to.send(Msg::Input(Event::Key(crossterm::event::KeyEvent::new(code, KeyModifiers::NONE))));
    }
}
#[cfg(not(unix))]
fn background(_: &Sender<Msg>) {}

/// Whether the background is dark, the keys that were pressed meanwhile, and whether the last answer is there.
fn answers(got: &[u8]) -> (Option<bool>, Vec<char>, bool) {
    let text = String::from_utf8_lossy(got);
    let (mut dark, mut typed, mut done) = (None, vec![], false);
    let mut rest = &*text;
    while let Some(c) = rest.chars().next() {
        if let Some(osc) = rest.strip_prefix("\x1b]") {
            let Some(end) = osc.find(['\x07', '\x1b']) else { break };
            let parts = osc[..end].strip_prefix("11;rgb:").map(|v| v.split('/').collect::<Vec<_>>());
            if let Some([r, g, b]) = parts.as_deref() {
                let part = |s: &str| {
                    let n = u32::from_str_radix(s, 16).ok()?;
                    Some(f64::from(n) / f64::from(16u32.checked_pow(s.len() as u32)? - 1))
                };
                if let (Some(r), Some(g), Some(b)) = (part(r), part(g), part(b)) {
                    dark = Some(0.299 * r + 0.587 * g + 0.114 * b < 0.5);
                }
            }
            rest = osc[end..].trim_start_matches(['\x07', '\x1b', '\\']);
            // the escape of the next answer may have gone with it
            done |= rest.starts_with("[?") && rest.contains('c');
            rest = rest.strip_prefix("[?").map_or(rest, |r| r.split_once('c').map_or("", |r| r.1));
        } else if let Some(csi) = rest.strip_prefix("\x1b[") {
            let Some(end) = csi.find(|c: char| ('@'..='~').contains(&c)) else { break };
            done |= csi.starts_with('?') && csi[end..].starts_with('c');
            rest = &csi[end + 1..];
        } else {
            if c == '\r' || !c.is_control() {
                typed.push(c);
            }
            rest = &rest[c.len_utf8()..];
        }
    }
    (dark, typed, done)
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
    let notes = env.config_dir().join("notes");
    let (pen, keeper) = load::pen(&notes, &to);
    let listers = load::lister(&homes, &to);
    signals(to.clone())?;
    let gone = to.clone();
    let screen = term::Screen::open(move || {
        let _ = gone.send(Msg::Stop);
    })?;
    let colours = Colours::of(|n| env.var(n));
    input(to.clone(), colours.dark.is_none() && matches!(colours.depth, Depth::Many | Depth::All));
    let coloured = to.clone();
    render::code::tell(move || {
        let _ = coloured.send(Msg::Colours);
    });
    let mut app = App::new(homes, pen, &env.home, to, term::size(), colours);
    let mut shows_list = true;
    // since when something has changed that isn't on the screen, and when to paint without that
    let (mut since, mut tick) = (None, began + FIRST);
    let mut ahead = false;
    // keys that come faster than they are answered don't wait for colours
    let mut hurry = false;
    while !app.ended {
        let now_is = Instant::now();
        let msg = if ahead && since.is_none() {
            match from.try_recv() {
                Err(TryRecvError::Empty) => {
                    ahead = app.look_ahead(now_is + SLICE);
                    continue;
                }
                Err(TryRecvError::Disconnected) => break,
                Ok(msg) => Some(msg),
            }
        } else {
            match from.recv_timeout(tick.saturating_duration_since(now_is)) {
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
                Ok(msg) => Some(msg),
            }
        };
        if let Some(msg) = msg {
            let mut keys = usize::from(matches!(msg, Msg::Input(_)));
            app.handle(msg);
            for m in from.try_iter() {
                keys += usize::from(matches!(m, Msg::Input(_)));
                app.handle(m);
            }
            hurry |= keys > 1;
            if !app.is_changed() && since.is_none() {
                // colours of what is near the screen
                ahead = true;
                continue;
            }
        }
        let first = *since.get_or_insert_with(Instant::now);
        // the first screen has everything on it, when that takes no longer than a person would notice
        if !app.is_ready() && began.elapsed() < FIRST && !app.ended {
            tick = began + FIRST;
            continue;
        }
        let frame = app.frame(now());
        if app.misses() && !hurry && first.elapsed() < HOLD && !app.ended {
            tick = first + HOLD;
            continue;
        }
        screen.show(frame);
        (since, ahead, hurry) = (None, true, false);
        tick = Instant::now() + if app.is_at_work() { Duration::from_secs(1) } else { AGES };
        if shows_list != app.shows_list() {
            shows_list = !shows_list;
            for l in &listers {
                let _ = l.send(shows_list);
            }
        }
    }
    drop(screen);
    // the notes are written before it ends
    drop(app);
    let _ = keeper.join();
    if let Some(bug) = crate::guard::last() {
        eprintln!("{bug}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::answers;

    #[test]
    fn what_the_terminal_says_of_itself() {
        let dark = b"\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\\x1b[?62;c";
        assert_eq!(answers(dark), (Some(true), vec![], true));
        assert_eq!(answers(b"\x1b]11;rgb:ff/ff/f0\x07\x1b[?1;2c"), (Some(false), vec![], true));
        assert_eq!(answers(b"j\x1b[I\x1b[?6c\r"), (None, vec!['j', '\r'], true));
        assert_eq!(answers(b"\x1b]11;rgb:1e1e/1e"), (None, vec![], false));
    }
}
