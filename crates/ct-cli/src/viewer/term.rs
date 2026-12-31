//! The terminal: its modes, the thread that writes to it, and which bytes turn one frame into the next.

use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;

/// A place on one row of the screen, and what is in it. What it held before is erased first, so bytes needs no
/// spaces at its end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub row: usize,
    pub column: usize,
    pub width: usize,
    pub bytes: Arc<str>,
}

/// Everything on the screen. Frames of one layout have the same slots in the same order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    /// Columns and rows.
    pub size: (usize, usize),
    pub slots: Vec<Slot>,
}

impl Frame {
    pub fn put(&mut self, row: usize, column: usize, width: usize, bytes: Arc<str>) {
        self.slots.push(Slot { row, column, width, bytes });
    }

    fn same_layout(&self, other: &Frame) -> bool {
        let place = |s: &Slot| (s.row, s.column, s.width);
        self.size == other.size
            && self.slots.len() == other.slots.len()
            && self.slots.iter().zip(&other.slots).all(|(a, b)| place(a) == place(b))
    }

    /// The bytes that turn what is on the screen into this. Nothing when it is the same.
    #[must_use]
    pub fn after(&self, before: Option<&Frame>) -> String {
        let before = before.filter(|b| self.same_layout(b));
        let mut out = String::new();
        if before.is_none() {
            out.push_str("\x1b[0m\x1b[2J");
        }
        for (i, slot) in self.slots.iter().enumerate() {
            if before.is_some_and(|b| b.slots[i].bytes == slot.bytes) {
                continue;
            }
            let _ = write!(out, "\x1b[{};{}H", slot.row + 1, slot.column + 1);
            if before.is_some() {
                if slot.column + slot.width >= self.size.0 {
                    out.push_str("\x1b[K");
                } else if slot.width > 0 {
                    let _ = write!(out, "\x1b[{}X", slot.width);
                }
            }
            out.push_str(&slot.bytes);
        }
        if out.is_empty() { out } else { format!("\x1b[?2026h{out}\x1b[?2026l") }
    }
}

const ENTER: &str = "\x1b[?1049h\x1b[?25l\x1b[?7l\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[?1004h";
const LEAVE: &str = "\x1b[0m\x1b[?1004l\x1b[?2004l\x1b[?1006l\x1b[?1000l\x1b[?7h\x1b[?25h\x1b[?1049l";

#[derive(Default)]
struct Next {
    frame: Option<Frame>,
    ended: bool,
}

/// The terminal while the viewer has it. Dropping it, in a panic too, lets the last write end and puts the
/// terminal back.
pub struct Screen {
    next: Arc<(Mutex<Next>, Condvar)>,
    writer: Option<JoinHandle<()>>,
}

impl Screen {
    /// Take the terminal over. gone is called when it can't be written to any more.
    pub fn open(gone: impl FnOnce() + Send + 'static) -> std::io::Result<Screen> {
        crossterm::terminal::enable_raw_mode()?;
        let next = Arc::new((Mutex::new(Next::default()), Condvar::new()));
        let theirs = Arc::clone(&next);
        let writer = std::thread::Builder::new().name("writer".into()).spawn(move || {
            ct_sys::matters(ct_sys::Matters::Now);
            if write(ENTER).and_then(|()| write_frames(&theirs)).is_err() {
                gone();
            }
        });
        let mut screen = Screen { next, writer: None };
        screen.writer = Some(writer?);
        Ok(screen)
    }

    /// Show a frame. One that hasn't been started on is left out for the newest.
    pub fn show(&self, frame: Frame) {
        self.next.0.lock().unwrap_or_else(PoisonError::into_inner).frame = Some(frame);
        self.next.1.notify_one();
    }

    fn end(&mut self) {
        self.next.0.lock().unwrap_or_else(PoisonError::into_inner).ended = true;
        self.next.1.notify_one();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
            let _ = write(LEAVE);
        }
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.end();
    }
}

fn write(s: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(s.as_bytes())?;
    out.flush()
}

fn write_frames(next: &(Mutex<Next>, Condvar)) -> std::io::Result<()> {
    let mut shown: Option<Frame> = None;
    loop {
        let mut state = next.0.lock().unwrap_or_else(PoisonError::into_inner);
        let frame = loop {
            if state.ended {
                return Ok(());
            }
            if let Some(f) = state.frame.take() {
                break f;
            }
            state = next.1.wait(state).unwrap_or_else(PoisonError::into_inner);
        };
        drop(state);
        let bytes = frame.after(shown.as_ref());
        if !bytes.is_empty() {
            write(&bytes)?;
        }
        shown = Some(frame);
    }
}

/// The size of the terminal, in columns and rows, without asking it anything.
#[must_use]
pub fn size() -> (usize, usize) {
    let at = rustix::termios::tcgetwinsize(std::io::stdout()).ok();
    at.filter(|s| s.ws_col > 0 && s.ws_row > 0).map_or((80, 24), |s| (s.ws_col.into(), s.ws_row.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(rows: &[&str]) -> Frame {
        let mut f = Frame { size: (10, 2), slots: vec![] };
        for (i, r) in rows.iter().enumerate() {
            f.put(i / 2, i % 2 * 5, 5, (*r).into());
        }
        f
    }

    #[test]
    fn only_what_changed_is_sent() {
        let one = frame(&["a", "b", "c", "d"]);
        assert_eq!(one.after(Some(&one)), "");
        assert_eq!(frame(&["a", "b", "x", "d"]).after(Some(&one)), "\x1b[?2026h\x1b[2;1H\x1b[5Xx\x1b[?2026l");
        assert_eq!(frame(&["a", "y", "c", "d"]).after(Some(&one)), "\x1b[?2026h\x1b[1;6H\x1b[Ky\x1b[?2026l");
        assert!(frame(&["a", "b"]).after(Some(&one)).contains("\x1b[2J"));
    }
}
