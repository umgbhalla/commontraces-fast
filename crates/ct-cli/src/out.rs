//! What the commands say: on stdout, as JSON for a script or in words for a person. An error is one line.

use std::io::{IsTerminal, Write};

use ct_core::dict;
use ct_core::json::{Style, Value, dumps};

/// Why a command stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    /// In words for the person.
    Said(String),
    /// The site refused, with its own message, or couldn't be reached: then the status is 0.
    Site { status: u16, message: String },
    /// It has been said already.
    Code(u8),
}

pub type Done<T> = Result<T, Stop>;

impl From<String> for Stop {
    fn from(why: String) -> Stop {
        Stop::Said(why)
    }
}

impl From<&str> for Stop {
    fn from(why: &str) -> Stop {
        Stop::Said(why.into())
    }
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stop::Said(why) | Stop::Site { message: why, .. } => f.write_str(why),
            Stop::Code(n) => write!(f, "stopped with {n}"),
        }
    }
}

/// Write a line. Whoever read it may be gone, as after "ct list | head": then there is nothing left to do.
pub fn line(text: &str) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{text}").and_then(|()| out.flush()).is_err() {
        std::process::exit(1);
    }
}

#[macro_export]
macro_rules! say {
    ($($t:tt)*) => { $crate::out::line(&format!($($t)*)) };
}

/// JSON on one line.
pub fn json(v: impl Into<Value>) {
    line(&dumps(&v.into(), Style::ASCII));
}

/// JSON on many lines.
pub fn json_lines(v: impl Into<Value>) {
    line(&dumps(&v.into(), Style::ASCII.indented(1)));
}

/// What a session says, for a terminal: nothing in it moves the cursor or sets a colour.
#[must_use]
pub fn plain(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { '\u{fffd}' } else { c }).collect()
}

/// Say why it stopped, and give the code to leave with.
#[must_use]
pub fn stopped(why: &Stop, as_json: bool) -> u8 {
    match why {
        Stop::Code(n) => return *n,
        Stop::Said(why) if as_json => json(dict! { "error" => why.as_str() }),
        Stop::Site { status, message } if as_json => {
            json(dict! { "error" => message.as_str(), "status" => i64::from(*status) });
        }
        Stop::Said(why) => eprintln!("{why}"),
        Stop::Site { message, .. } => eprintln!("Error: {message}"),
    }
    1
}

/// Ask at the keyboard. "" when there is no answer.
#[must_use]
pub fn ask(question: &str) -> String {
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "{question}").and_then(|()| out.flush());
    drop(out);
    let mut said = String::new();
    if std::io::stdin().read_line(&mut said).unwrap_or(0) == 0 {
        line("");
    }
    said.trim().to_owned()
}

/// Whether a person is at the keyboard.
#[must_use]
pub fn at_keyboard() -> bool {
    std::io::stdin().is_terminal()
}

/// A line on stderr that is written over by the next one. Only on a terminal.
pub struct Progress(Option<usize>);

impl Progress {
    #[must_use]
    pub fn new(on: bool) -> Progress {
        Progress((on && std::io::stderr().is_terminal()).then_some(0))
    }

    pub fn show(&mut self, text: &str) {
        if let Progress(Some(wide)) = self {
            let now = text.chars().count();
            let mut err = std::io::stderr().lock();
            let _ = write!(err, "\r  {text}{}", " ".repeat(wide.saturating_sub(now))).and_then(|()| err.flush());
            *wide = now;
        }
    }

    pub fn clear(&mut self) {
        if let Progress(Some(wide)) = self
            && *wide > 0
        {
            let mut err = std::io::stderr().lock();
            let _ = write!(err, "\r{}\r", " ".repeat(*wide + 2)).and_then(|()| err.flush());
            *wide = 0;
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        self.clear();
    }
}
