//! The viewer without a terminal: keys go in, and the bytes that a terminal would get come out. For ct bench and for
//! the tests that compare those bytes with what should be on the screen.

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

use super::app::App;
use super::find::Finder;
use super::term::Frame;
use super::tree::Change;
use super::work::{Asker, Msg, reader};
use crate::env::Env;

pub struct Stage {
    pub app: App,
    from: Receiver<Msg>,
    ask: Asker,
    finder: Finder,
    pub shown: Option<Frame>,
    now: f64,
}

/// One frame: when it was ready, after the key, and its bytes.
pub struct Drawn {
    pub after: Duration,
    pub bytes: String,
}

impl Stage {
    /// now is what ages are counted from, in Unix seconds.
    #[must_use]
    pub fn new(env: &Env, size: (usize, usize), sessions: Vec<Change>, now: f64) -> Stage {
        let (to, from) = channel();
        let (ask, finder) = (reader(env, to.clone()), Finder::start(to));
        let mut app = App::new(env, size);
        app.handle(Msg::NoCatalog);
        app.handle(Msg::Changes(sessions));
        app.handle(Msg::Checked);
        Stage { app, from, ask, finder, shown: None, now }
    }

    fn draw(&mut self) -> String {
        let frame = self.app.frame(self.now);
        self.app.pane.asks.drain(..).for_each(|a| self.ask.send(a));
        self.app.finds.drain(..).for_each(|f| self.finder.send(f));
        let bytes = frame.after(self.shown.as_ref());
        self.shown = Some(frame);
        bytes
    }

    /// Give it a message, and draw until ready says that the screen is what was asked for and nothing came for a while.
    pub fn act(&mut self, msg: Msg, quiet: Duration, ready: impl Fn(&App) -> bool) -> Vec<Drawn> {
        let began = Instant::now();
        self.app.handle(msg);
        let bytes = self.draw();
        let mut out = vec![Drawn { after: began.elapsed(), bytes }];
        loop {
            let wait = if ready(&self.app) { quiet } else { Duration::from_secs(20) };
            let Ok(msg) = self.from.recv_timeout(wait) else { return out };
            let mut new = self.app.handle(msg);
            for msg in self.from.try_iter().collect::<Vec<_>>() {
                new |= self.app.handle(msg);
            }
            self.app.pane.asks.drain(..).for_each(|a| self.ask.send(a));
            if new {
                let bytes = self.draw();
                out.push(Drawn { after: began.elapsed(), bytes });
            }
        }
    }

    /// Press a key.
    pub fn key(&mut self, code: KeyCode, quiet: Duration) -> Vec<Drawn> {
        let key = Msg::Input(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        self.act(key, quiet, |app| app.pane.note() != Some("reading"))
    }

    /// Type words and enter after the key that asks for them.
    pub fn search(&mut self, key: char, words: &str, ready: impl Fn(&App) -> bool) -> Vec<Drawn> {
        for c in std::iter::once(key).chain(words.chars()) {
            self.key(KeyCode::Char(c), Duration::ZERO);
        }
        let enter = Msg::Input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        self.act(enter, Duration::from_millis(1), ready)
    }
}
