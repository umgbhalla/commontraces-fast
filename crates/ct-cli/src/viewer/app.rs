//! The viewer without its terminal and threads: messages go in, frames and questions come out.

use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ct_core::trace::commas;

use super::list::{List, agent};
use super::pane::{Area, Pane};
use super::term::Frame;
use super::text::{Style, Text};
use super::work::{Msg, Unread};
use crate::env::Env;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    List,
    Reader,
}

pub struct App {
    size: (usize, usize),
    colour: bool,
    pub list: List,
    pub pane: Pane,
    focus: Focus,
    typing: bool,
    help: bool,
    all_found: bool,
    skipped: Vec<String>,
    /// Said at the bottom until the next key.
    note: Option<String>,
    pub ended: bool,
    /// Sessions whose folder and title are to be read, newest first.
    pub unread: Vec<Unread>,
}

/// Where things are on the screen.
struct Layout {
    list: Option<Area>,
    reader: Option<Area>,
}

const WIDE: usize = 100;
/// The rows above the areas, and the one below them.
const ABOVE: usize = 2;
const BELOW: usize = 1;
const GAP: usize = 2;

const KEYS: [(&str, &str); 14] = [
    ("up down, j k", "move"),
    ("space, b", "a page on, a page back"),
    ("g, G", "to the start, to the end"),
    ("enter", "list: open the session.  reader: open a call, a result, or more of a text"),
    ("backspace", "reader: fold it again"),
    ("tab", "to the list, to the reader"),
    ("/", "list: filter by agent, folder and title. every word has to be there"),
    ("esc", "clear the filter, or go back"),
    ("q", "back, and from the list: quit"),
    ("ctrl-c", "quit"),
    ("mouse", "the wheel scrolls, a click picks. hold shift or option to select text"),
    ("?", "these keys"),
    ("", ""),
    ("", "Everything here is as the agents wrote it: nothing has been taken out. It stays on this machine."),
];

fn privacy() -> &'static str {
    if cfg!(target_os = "macos") { "raw, on this Mac" } else { "raw, on this machine" }
}

impl App {
    #[must_use]
    pub fn new(env: &Env, size: (usize, usize)) -> Self {
        let colour = env.var("NO_COLOR").is_none();
        App {
            size,
            colour,
            list: List::new(env),
            pane: Pane::new(colour),
            focus: Focus::List,
            typing: false,
            help: false,
            all_found: false,
            skipped: vec![],
            note: None,
            ended: false,
            unread: vec![],
        }
    }

    /// Whether every place has been looked in.
    #[must_use]
    pub fn all_found(&self) -> bool {
        self.all_found
    }

    fn wide(&self) -> bool {
        self.size.0 >= WIDE
    }

    fn layout(&self) -> Layout {
        let (columns, rows) = self.size;
        let height = rows.saturating_sub(ABOVE + BELOW);
        let whole = Area { column: 0, width: columns, height };
        if !self.wide() {
            let list = self.focus == Focus::List;
            return Layout { list: list.then_some(whole), reader: (!list).then_some(whole) };
        }
        let left = (columns * 45 / 100).min(90);
        let right = Area { column: left + GAP, width: columns - left - GAP, height };
        Layout { list: Some(Area { width: left, ..whole }), reader: Some(right) }
    }

    pub fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => self.key(key),
            Msg::Input(Event::Paste(s)) if self.typing => {
                let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
                self.list.set_filter(format!("{}{s}", self.list.filter));
            }
            Msg::Input(Event::Resize(columns, rows)) => self.size = (columns.into(), rows.into()),
            Msg::Input(Event::Mouse(m)) => {
                let (column, row) = (usize::from(m.column), usize::from(m.row));
                self.mouse(m.kind, column, row);
            }
            Msg::Input(_) => {}
            Msg::Found(found) => self.unread.extend(self.list.add(found)),
            Msg::AllFound(skipped) => (self.all_found, self.skipped) = (true, skipped),
            Msg::Labels(labels) => self.list.label(labels),
            Msg::Read(turn, answer) => self.pane.answer(turn, answer),
            Msg::Stop => self.ended = true,
        }
        // Side by side, the reader shows what is picked.
        if self.wide() || self.focus == Focus::Reader {
            self.open_picked();
        }
    }

    fn open_picked(&mut self) {
        if self.focus == Focus::Reader && self.pane.name.is_some() {
            return; // what is being read stays, whatever the list does
        }
        match self.list.picked() {
            Some((name, _)) if self.pane.name.as_ref() == Some(name) => {}
            Some((name, harness)) => {
                let name = Arc::clone(name);
                self.pane.open(&name, agent(harness));
            }
            None if self.pane.name.is_some() => self.pane.close(),
            None => {}
        }
    }

    fn mouse(&mut self, kind: MouseEventKind, column: usize, row: usize) {
        if self.help {
            return;
        }
        let layout = self.layout();
        let inside = |a: &Area| (a.column..a.column + a.width).contains(&column);
        let on_list = layout.list.is_some_and(|a| inside(&a));
        let on_reader = layout.reader.is_some_and(|a| inside(&a));
        let line = row.checked_sub(ABOVE).filter(|r| row + BELOW < self.size.1 && *r < self.size.1);
        match kind {
            MouseEventKind::ScrollDown if on_list => self.list.step(3),
            MouseEventKind::ScrollUp if on_list => self.list.step(-3),
            MouseEventKind::ScrollDown if on_reader => self.pane.scroll(3),
            MouseEventKind::ScrollUp if on_reader => self.pane.scroll(-3),
            MouseEventKind::Down(MouseButton::Left) => {
                let Some(line) = line else { return };
                if on_list && self.list.pick_row(line) {
                    self.focus = Focus::List;
                } else if on_reader && self.pane.name.is_some() {
                    self.focus = Focus::Reader;
                    self.pane.pick_row(line);
                }
            }
            _ => {}
        }
    }

    fn key(&mut self, key: KeyEvent) {
        self.note = None;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.ended = true;
        } else if self.help {
            self.help = false;
        } else if self.typing {
            self.type_key(key.code, ctrl);
        } else if !ctrl {
            self.command(key.code);
        }
    }

    fn type_key(&mut self, code: KeyCode, ctrl: bool) {
        let mut filter = self.list.filter.clone();
        match code {
            KeyCode::Char('u') if ctrl => filter.clear(),
            KeyCode::Char('w') if ctrl => {
                let end = filter.trim_end().rfind(' ').map_or(0, |i| i + 1);
                filter.truncate(end);
            }
            KeyCode::Char(c) if !ctrl => filter.push(c),
            KeyCode::Backspace if filter.is_empty() => self.typing = false,
            KeyCode::Backspace => {
                filter.pop();
            }
            KeyCode::Enter | KeyCode::Tab => self.typing = false,
            KeyCode::Esc => {
                self.typing = false;
                filter.clear();
            }
            KeyCode::Up => self.list.step(-1),
            KeyCode::Down => self.list.step(1),
            KeyCode::PageUp => self.list.page(-1),
            KeyCode::PageDown => self.list.page(1),
            _ => {}
        }
        self.list.set_filter(filter);
    }

    fn command(&mut self, code: KeyCode) {
        let reader = self.focus == Focus::Reader;
        match code {
            KeyCode::Char('?') => self.help = true,
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = if reader { Focus::List } else { Focus::Reader };
                if !reader {
                    self.enter();
                }
            }
            KeyCode::Char('q') | KeyCode::Esc if reader => self.focus = Focus::List,
            KeyCode::Char('q') => self.ended = true,
            KeyCode::Esc => self.list.set_filter(String::new()),
            KeyCode::Char('/') if !reader => self.typing = true,
            KeyCode::Char('/' | 'n' | 'N') if reader => self.not_yet("Searching in a session"),
            KeyCode::Char('f') => self.not_yet("Following a session"),
            KeyCode::Char('c') => self.not_yet("The cleaned view"),
            KeyCode::Char('[' | ']') => self.not_yet("Going to the next thing you said"),
            KeyCode::Down | KeyCode::Char('j') if reader => self.pane.step(true),
            KeyCode::Up | KeyCode::Char('k') if reader => self.pane.step(false),
            KeyCode::Down | KeyCode::Char('j') => self.list.step(1),
            KeyCode::Up | KeyCode::Char('k') => self.list.step(-1),
            KeyCode::Char(' ') | KeyCode::PageDown if reader => self.pane.page(1),
            KeyCode::Char('b') | KeyCode::PageUp if reader => self.pane.page(-1),
            KeyCode::Char(' ') | KeyCode::PageDown => self.list.page(1),
            KeyCode::Char('b') | KeyCode::PageUp => self.list.page(-1),
            KeyCode::Char(c @ ('g' | 'G')) if reader => self.pane.end(c == 'G'),
            KeyCode::Home | KeyCode::End if reader => self.pane.end(code == KeyCode::End),
            KeyCode::Char(c @ ('g' | 'G')) => self.list.end(c == 'G'),
            KeyCode::Home | KeyCode::End => self.list.end(code == KeyCode::End),
            KeyCode::Enter if reader => self.pane.toggle(),
            KeyCode::Backspace if reader => self.pane.fold(),
            KeyCode::Enter => self.enter(),
            _ => {}
        }
    }

    fn enter(&mut self) {
        let Some((picked, _)) = self.list.picked() else {
            self.focus = Focus::List;
            return;
        };
        if self.pane.name.as_ref() != Some(picked) {
            self.pane.close();
        }
        self.focus = Focus::Reader;
    }

    fn not_yet(&mut self, what: &str) {
        self.note = Some(format!("{what} isn't here yet."));
    }

    /// The screen as it is now. now is in Unix seconds.
    pub fn frame(&mut self, now: f64) -> Frame {
        let (columns, rows) = self.size;
        let layout = self.layout();
        let mut f = Frame { size: self.size, slots: Vec::with_capacity(rows * 3) };
        if rows < ABOVE + BELOW + 1 || columns < 20 {
            f.put(0, 0, columns, Text::of(Style::PLAIN, "too small").cut(columns).line(0, false));
            return f;
        }
        // The label comes first: what is beside it gives way.
        let label = privacy();
        let label_at = columns.saturating_sub(label.len() + 1);
        f.put(0, 0, label_at, self.header().cut(label_at.saturating_sub(2)).line(0, self.colour));
        f.put(0, label_at, columns - label_at, Text::of(Style::BOLD, label).line(label_at, self.colour));
        f.put(1, 0, columns, Text::of(Style::DIM, &"─".repeat(columns)).line(0, self.colour));
        if self.help {
            self.show_help(&mut f);
        } else {
            if let Some(a) = layout.list {
                self.list.place(a.height);
                self.show_list(&mut f, a, now);
            }
            if let Some(a) = layout.reader {
                self.pane.place(a);
                self.show_reader(&mut f, a);
            }
        }
        f.put(rows - 1, 0, columns, self.footer().cut(columns.saturating_sub(1)).line(0, self.colour));
        f
    }

    fn header(&self) -> Text {
        let (all, shown) = (self.list.len(), self.list.count_shown());
        let mut t = Text::of(Style::PLAIN, " ");
        t.add(Style::BOLD, &format!("{} session{}", commas(all as u64), if all == 1 { "" } else { "s" }));
        if !self.all_found {
            t.add(Style::DIM, " so far");
        }
        if self.typing || !self.list.filter.is_empty() {
            t.add(Style::DIM, "   filter: ").add(Style::ACCENT, &self.list.filter);
            t.add(Style::ACCENT, if self.typing { "_" } else { "" });
            t.add(Style::DIM, &format!("   {} fit", commas(shown as u64)));
        }
        if self.all_found && self.list.read < all {
            t.add(Style::DIM, &format!("   reading titles, {} left", commas((all - self.list.read) as u64)));
        }
        if !self.skipped.is_empty() {
            let n = self.skipped.len();
            t.add(Style::BAD, &format!("   {n} database{} can't be read", if n == 1 { "" } else { "s" }));
        }
        t
    }

    fn footer(&self) -> Text {
        if let Some(note) = &self.note {
            return Text::of(Style::PLAIN, &format!(" {note}"));
        }
        let keys = match self.focus {
            _ if self.help => " any key closes this",
            Focus::List if self.typing => " type to filter   enter keeps it   esc clears it",
            Focus::List => " enter opens   / filters   ? keys   q quits",
            Focus::Reader => " enter opens a line   g G ends   ? keys   q back",
        };
        let mut t = Text::of(Style::DIM, keys);
        let reader_shown = self.wide() || self.focus == Focus::Reader;
        if let Some(p) = self.pane.percent().filter(|_| reader_shown && !self.help) {
            t.add(Style::DIM, &format!("   {p}%"));
        }
        t
    }

    fn show_list(&self, f: &mut Frame, a: Area, now: f64) {
        let has_focus = self.focus == Focus::List;
        let mut rows = self.list.rows(now, a.width, a.column, has_focus, self.colour);
        if rows.is_empty() {
            let why = match () {
                () if !self.list.is_empty() => " No session fits the filter.",
                () if self.all_found => " No agent sessions were found on this machine.",
                () => " looking for sessions",
            };
            rows.push(Text::of(Style::DIM, why).cut(a.width).line(a.column, self.colour));
        }
        rows.resize(a.height, "".into());
        for (i, bytes) in rows.into_iter().enumerate() {
            f.put(ABOVE + i, a.column, a.width, bytes);
        }
    }

    fn show_reader(&self, f: &mut Frame, a: Area) {
        let has_focus = self.focus == Focus::Reader;
        let note = self.pane.note().map(|n| Text::of(Style::DIM, n).cut(a.width - 2).line(a.column + 2, self.colour));
        let mark = Text::of(Style::ACCENT, "│").line(a.column, self.colour);
        for (i, (picked, bytes)) in self.pane.rows().enumerate() {
            let bytes = if i == 0 { note.clone().or(bytes) } else { bytes.filter(|_| note.is_none()) };
            let mark = if picked && has_focus && note.is_none() { Arc::clone(&mark) } else { "".into() };
            f.put(ABOVE + i, a.column, 2, mark);
            f.put(ABOVE + i, a.column + 2, a.width - 2, bytes.unwrap_or_else(|| "".into()));
        }
    }

    fn show_help(&self, f: &mut Frame) {
        let (columns, rows) = self.size;
        for i in 0..rows - ABOVE - BELOW {
            let mut t = Text::new();
            if let Some((key, what)) = i.checked_sub(1).and_then(|i| KEYS.get(i)) {
                t.add(Style::PLAIN, "  ").add_cell(Style::BOLD, key, 16).add(Style::PLAIN, what);
            }
            f.put(ABOVE + i, 0, columns, t.cut(columns).line(0, self.colour));
        }
    }
}
