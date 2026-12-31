//! The viewer without its terminal and threads: messages go in, frames and questions come out.

use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ct_core::trace::{commas, how_big};

use super::find::{Find, Found};
use super::list::{List, agent};
use super::pane::{Area, Pane};
use super::search::Query;
use super::term::{Frame, Moving};
use super::text::{Style, Text};
use super::tree::Change;
use super::work::{Answer, Ask, Msg};
use crate::env::Env;
use crate::guard::safely;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    List,
    Reader,
}

/// A search in every session.
struct Everywhere {
    words: String,
    found: Found,
}

pub struct App {
    size: (usize, usize),
    colour: bool,
    /// Whether the terminal is asked to move rows that are on the screen.
    scrolls: bool,
    pub list: List,
    pub pane: Pane,
    focus: Focus,
    typing: bool,
    /// What is being typed to look for: in the open session, or from the list in all of them.
    words: Option<String>,
    /// What every session was looked through for. Only the ones that have it are listed.
    everywhere: Option<Everywhere>,
    /// The number of that search.
    searches: u64,
    pub finds: Vec<Find>,
    help: bool,
    /// Whether what the list shows has been checked, at least the newest of it.
    trusted: bool,
    /// Whether every file and folder has been checked, and whether there was a catalog to start from.
    checked: bool,
    first_run: bool,
    waiting: Vec<&'static str>,
    skipped: Vec<String>,
    /// Said at the bottom until the next key.
    note: Option<String>,
    pub ended: bool,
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

/// Each fits beside its key in 80 columns.
const KEYS: [(&str, &str); 20] = [
    ("up down, j k", "move"),
    ("space, b", "a page on, a page back"),
    ("g, G", "to the start, to the end"),
    ("enter", "list: open the session.  reader: open a call or a long text"),
    ("backspace", "reader: fold it again"),
    ("/", "reader: look for words in the session, in one text at a time"),
    ("n, N", "reader: on to the next place with them, back to the one before"),
    ("[, ]", "reader: back to what you said before this, or on"),
    ("c", "reader: as it would be shared, private values taken out"),
    ("f", "reader: stay at the end as more is said, or stop"),
    ("tab", "to the list, to the reader"),
    ("/", "list: filter by agent, folder and title, on every word"),
    ("s", "list: only the sessions in which these words were said"),
    ("esc", "end the search, clear the filter, or go back"),
    ("q", "back, and from the list: quit"),
    ("ctrl-c", "quit"),
    ("mouse", "the wheel scrolls, a click picks. shift or option selects"),
    ("?", "these keys"),
    ("", "Quotes and \\ are found in texts and calls, not in packed JSON."),
    ("", "Only the cleaned view is clean. Nothing leaves this machine."),
];

impl App {
    #[must_use]
    pub fn new(env: &Env, size: (usize, usize)) -> Self {
        let colour = env.var("NO_COLOR").is_none();
        App {
            size,
            colour,
            scrolls: env.var("CT_SCROLL_REGIONS") != Some("off"),
            list: List::new(env),
            pane: Pane::new(colour),
            focus: Focus::List,
            typing: false,
            words: None,
            everywhere: None,
            searches: 0,
            finds: vec![],
            help: false,
            trusted: false,
            checked: false,
            first_run: false,
            waiting: vec![],
            skipped: vec![],
            note: None,
            ended: false,
        }
    }

    /// Whether everything that the first screen shows has been checked.
    #[must_use]
    pub fn is_checked(&self) -> bool {
        self.checked
    }

    /// What stands over sessions, so that nobody takes one for clean that isn't.
    fn privacy(&self) -> &'static str {
        let mac = cfg!(target_os = "macos");
        match self.pane.cleaned() {
            Some(_) if self.wide() => "list raw, session cleaned",
            Some(_) if self.focus == Focus::Reader && mac => "cleaned, on this Mac",
            Some(_) if self.focus == Focus::Reader => "cleaned, on this machine",
            _ if mac => "raw, on this Mac",
            _ => "raw, on this machine",
        }
    }

    /// How far the search in all sessions has come, while there is one.
    #[must_use]
    pub fn searched(&self) -> Option<&Found> {
        self.everywhere.as_ref().map(|e| &e.found)
    }

    /// Whether the list is on the screen.
    #[must_use]
    pub fn shows_list(&self) -> bool {
        self.wide() || self.focus == Focus::List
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

    /// Take a message in. False when the screen stays as it is.
    pub fn handle(&mut self, msg: Msg) -> bool {
        safely(|| self.take(msg)).unwrap_or_else(|bug| self.broke(bug))
    }

    /// The session that is open is the likeliest to have done it.
    fn broke(&mut self, bug: String) -> bool {
        if !self.pane.broke(bug.clone()) {
            self.note = Some(bug);
        }
        true
    }

    fn take(&mut self, msg: Msg) -> bool {
        match msg {
            // while following, the rows that were added are asked for, and are what is shown
            Msg::Read(turn, answer @ Answer::Grown { .. }) => {
                self.pane.answer(turn, answer);
                return !self.pane.follows();
            }
            Msg::Waiting(waiting) if waiting == self.waiting => return false,
            Msg::Labels(labels) => return self.list.label(labels),
            Msg::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => self.key(key),
            Msg::Input(Event::Paste(s)) if self.typing => {
                let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
                self.list.set_filter(format!("{}{s}", self.list.filter));
            }
            Msg::Input(Event::Paste(s)) if self.words.is_some() => {
                let s = s.lines().next().unwrap_or_default();
                self.words = self.words.take().map(|w| w + s);
            }
            Msg::Input(Event::Resize(columns, rows)) => self.size = (columns.into(), rows.into()),
            Msg::Input(Event::Mouse(m)) => {
                let (column, row) = (usize::from(m.column), usize::from(m.row));
                self.mouse(m.kind, column, row);
            }
            Msg::Input(_) => {}
            Msg::Catalog(c) => self.list.start(c),
            Msg::NoCatalog => (self.first_run, self.trusted) = (true, true),
            Msg::Newest => self.trusted = true,
            Msg::Changes(changes) => {
                if self.everywhere.is_some() {
                    let now = |c: &Change| if let Change::Now(row) = c { Some(Arc::clone(&row.name)) } else { None };
                    self.finds.push(Find::Changed(changes.iter().filter_map(now).collect()));
                }
                self.list.change(changes);
            }
            Msg::Found(mut found) => {
                let Some(e) = self.everywhere.as_mut().filter(|_| found.search == self.searches) else { return false };
                self.list.found(std::mem::take(&mut found.new), &std::mem::take(&mut found.lost));
                e.found = found;
            }
            Msg::Checked => {
                (self.checked, self.trusted) = (true, true);
                self.list.hold();
            }
            Msg::Waiting(waiting) => self.waiting = waiting,
            Msg::Skipped(skipped) => self.skipped = skipped,
            Msg::Read(turn, answer) => self.pane.answer(turn, answer),
            Msg::Stop => self.ended = true,
        }
        true
    }

    /// Side by side, the reader shows what is picked.
    fn open_picked(&mut self) {
        let asked = self.focus == Focus::Reader;
        if !self.trusted || (asked && self.pane.name.is_some()) || !(asked || self.wide()) {
            return; // what is being read stays, whatever the list does
        }
        match self.list.picked() {
            Some((name, _)) if self.pane.name.as_ref() == Some(&name) => {}
            Some((name, harness)) => {
                self.pane.open(&name, agent(harness));
                if let Some(e) = &self.everywhere {
                    self.pane.look_for(&e.words);
                }
                self.pane.asks.push(Ask::Near(self.list.near()));
            }
            None if self.pane.name.is_some() => self.pane.close(),
            None => {}
        }
    }

    fn mouse(&mut self, kind: MouseEventKind, column: usize, row: usize) {
        if self.help {
            return;
        }
        self.list.refresh();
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
        self.list.refresh();
        (self.note, self.pane.said) = (None, None);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            self.ended = true;
        } else if self.help {
            self.help = false;
        } else if self.typing {
            self.type_key(key.code, ctrl);
        } else if let Some(words) = self.words.take() {
            self.type_words(words, key.code, ctrl);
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

    fn type_words(&mut self, mut words: String, code: KeyCode, ctrl: bool) {
        match code {
            KeyCode::Enter if self.focus == Focus::List => return self.search_everywhere(words),
            KeyCode::Enter => return self.pane.search_for(&words),
            KeyCode::Esc => return,
            KeyCode::Backspace if words.is_empty() => return,
            KeyCode::Char('u') if ctrl => words.clear(),
            KeyCode::Char(c) if !ctrl => words.push(c),
            KeyCode::Backspace => {
                words.pop();
            }
            _ => {}
        }
        self.words = Some(words);
    }

    /// Look for words in every session. Without any, list them all again.
    fn search_everywhere(&mut self, words: String) {
        self.searches += 1;
        let search = self.searches;
        let Some(query) = Query::new(&words).map(Arc::new) else {
            if self.everywhere.take().is_some() {
                self.finds.push(Find::Stop { search });
                self.list.only_found(false);
                self.pane.stop_search();
            }
            return;
        };
        self.finds.push(Find::Start { search, query, sessions: self.list.everything() });
        self.everywhere = Some(Everywhere { words, found: Found::default() });
        self.list.only_found(true);
        self.pane.close();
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
            KeyCode::Esc if reader && self.pane.searches() => self.pane.stop_search(),
            KeyCode::Char('q') | KeyCode::Esc if reader => self.focus = Focus::List,
            KeyCode::Char('q') => self.ended = true,
            KeyCode::Esc if self.everywhere.is_some() => self.search_everywhere(String::new()),
            KeyCode::Esc => self.list.set_filter(String::new()),
            KeyCode::Char('s') if !reader && self.checked => self.words = Some(String::new()),
            KeyCode::Char('s') if !reader => {
                self.note = Some("Still looking for sessions. s works when all are listed.".into())
            }
            KeyCode::Char('/') if !reader => self.typing = true,
            KeyCode::Char('/') if reader => self.words = Some(String::new()),
            KeyCode::Char(c @ ('n' | 'N')) if reader => self.pane.next_hit(c == 'n'),
            KeyCode::Char('f') => self.pane.follow(),
            KeyCode::Char('c') if reader || self.wide() => {
                self.open_picked(); // it may have been picked by the key just before
                self.pane.clean();
            }
            KeyCode::Char('c') => self.note = Some("Open a session first. c then shows it cleaned.".into()),
            KeyCode::Char(c @ ('[' | ']')) => self.pane.mine(c == ']'),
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
        if self.pane.name.as_ref() != Some(&picked) {
            self.pane.close();
        }
        self.focus = Focus::Reader;
        self.open_picked(); // the next key is for it
    }

    /// The screen as it is now. now is in Unix seconds.
    pub fn frame(&mut self, now: f64) -> Frame {
        safely(|| self.draw(now)).unwrap_or_else(|bug| {
            self.broke(bug);
            self.draw(now)
        })
    }

    fn draw(&mut self, now: f64) -> Frame {
        self.list.refresh();
        self.open_picked();
        let (columns, rows) = self.size;
        let layout = self.layout();
        let mut f = Frame { size: self.size, slots: Vec::with_capacity(rows * 3), moving: None };
        if rows < ABOVE + BELOW + 1 || columns < 20 {
            f.put(0, 0, columns, Text::of(Style::PLAIN, "too small").cut(columns).line(0, false));
            return f;
        }
        // The label comes first: what is beside it gives way.
        let label = self.privacy();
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
        if self.scrolls && !self.help && !self.wide() {
            let (slot, rows) = (3, rows - ABOVE - BELOW);
            f.moving = Some(Moving { top: ABOVE, rows, slot, each: (f.slots.len() - slot) / rows });
        }
        f.put(rows - 1, 0, columns, self.footer().cut(columns.saturating_sub(1)).line(0, self.colour));
        f
    }

    fn header(&self) -> Text {
        let (all, shown) = (self.list.len(), self.list.count_shown());
        let mut t = Text::of(Style::PLAIN, " ");
        t.add(Style::BOLD, &format!("{} session{}", commas(all as u64), if all == 1 { "" } else { "s" }));
        match () {
            () if self.checked && self.waiting.is_empty() => {
                if self.shows_list() {
                    t.add(Style::DIM, "   live");
                }
            }
            () if self.checked || self.first_run => {
                t.add(Style::DIM, " so far");
            }
            () => {
                t.add(Style::DIM, "   checking");
            }
        }
        if !self.waiting.is_empty() {
            let mut names: Vec<&str> = self.waiting.iter().map(|w| agent(w)).collect();
            names.dedup();
            t.add(Style::DIM, &format!(", still reading {}", names.join(", ")));
        }
        if self.typing || !self.list.filter.is_empty() {
            t.add(Style::DIM, "   filter: ").add(Style::ACCENT, &self.list.filter);
            t.add(Style::ACCENT, if self.typing { "_" } else { "" });
            t.add(Style::DIM, &format!("   {} fit", commas(shown as u64)));
        }
        if let Some(e) = &self.everywhere {
            let f = &e.found;
            t.add(Style::DIM, "   said: ").add(Style::ACCENT, &e.words);
            t.add(Style::DIM, &format!("   in {}", commas(self.list.count_found() as u64)));
            if f.ended {
                t.add(Style::DIM, &format!("   {} searched", how_big(f.all)));
            } else {
                t.add(Style::DIM, &format!("   {} of {} searched", how_big(f.done), how_big(f.all)));
            }
            if f.failed > 0 {
                let them = if f.failed == 1 { "session" } else { "sessions" };
                t.add(Style::BAD, &format!("   {} {them} can't be read", commas(f.failed as u64)));
            }
        }
        if self.checked && self.list.left() > 0 {
            t.add(Style::DIM, &format!("   reading titles, {} left", commas(self.list.left() as u64)));
        }
        if !self.skipped.is_empty() {
            let n = self.skipped.len();
            t.add(Style::BAD, &format!("   {n} database{} can't be read", if n == 1 { "" } else { "s" }));
        }
        t
    }

    fn footer(&self) -> Text {
        if let Some(words) = &self.words {
            let all = self.focus == Focus::List;
            let mut t = Text::of(Style::DIM, if all { " look in all sessions for: " } else { " look for: " });
            t.add(Style::ACCENT, words).add(Style::ACCENT, "_");
            t.add(Style::DIM, "   enter looks, esc doesn't. a capital letter makes capitals matter");
            return t;
        }
        if let Some(note) = self.note.as_ref().or(self.pane.said.as_ref()) {
            return Text::of(Style::PLAIN, &format!(" {note}"));
        }
        let keys = match self.focus {
            _ if self.help => " any key closes this",
            Focus::List if self.typing => " type to filter   enter keeps it   esc clears it",
            Focus::List => " enter opens   / filters   s looks in all of them   ? keys   q quits",
            Focus::Reader if self.pane.cleaned().is_some() => " c shows it raw   ? keys",
            Focus::Reader => " enter opens a line   g G ends   ? keys   q back",
        };
        let mut t = Text::of(Style::DIM, keys);
        if let Some((words, at, all, more)) = self.pane.found().filter(|_| self.focus == Focus::Reader && !self.help) {
            t = Text::of(Style::DIM, " /");
            t.add(Style::ACCENT, words);
            t.add(Style::DIM, &format!("   {} of {}", commas(at as u64), commas(all as u64)));
            t.add(Style::DIM, if more { ", counting" } else { "" }).add(Style::DIM, "   n N next, back   esc ends it");
        }
        let reader_shown = self.wide() || self.focus == Focus::Reader;
        if let Some(s) = self.pane.cleaned().filter(|_| reader_shown && !self.help) {
            // what is wrong comes first, where it isn't cut
            t.add(Style::BAD, if s.gitleaks { "" } else { "   gitleaks is turned off" });
            let rows = if s.left == 1 { "row" } else { "rows" };
            if s.left > 0 {
                t.add(Style::BAD, &format!("   {} {rows} may still have a secret", commas(s.left as u64)));
            }
            if let Err(why) = &s.model
                && !why.contains("isn't installed")
            {
                t.add(Style::BAD, &format!("   names may still be in it: {why}"));
            }
            let values = if s.replaced == 1 { "value" } else { "values" };
            t.add(Style::DIM, &format!("   {} {values} taken out", commas(s.replaced as u64)));
            // a model that isn't there is no trouble, but one that stopped is
            match &s.model {
                Ok(()) => t.add(Style::DIM, ", names too"),
                Err(why) if why.contains("isn't installed") => t.add(Style::DIM, ", names not looked for"),
                Err(_) => &mut t,
            };
        }
        if let Some(p) = self.pane.percent().filter(|_| reader_shown && !self.help) {
            t.add(Style::DIM, &format!("   {p}%"));
            if self.pane.count() > 0 {
                t.add(Style::DIM, &format!(" of {} rows", commas(self.pane.count() as u64)));
            }
            if self.pane.gone {
                t.add(Style::BAD, "   its file is gone");
            } else if self.pane.new_below() > 0 {
                t.add(Style::ACCENT, &format!("   {} new below", commas(self.pane.new_below() as u64)));
            } else if self.pane.follows() && self.pane.cleaned().is_none() {
                t.add(Style::DIM, "   following");
            }
        }
        t
    }

    fn show_list(&self, f: &mut Frame, a: Area, now: f64) {
        let has_focus = self.focus == Focus::List;
        let mut rows = vec![];
        if self.trusted {
            rows = self.list.rows(now, a.width, a.column, has_focus, self.colour);
        }
        if rows.is_empty() {
            let why = match () {
                () if !self.trusted => " checking the sessions there were last time",
                () if self.everywhere.as_ref().is_some_and(|e| !e.found.ended) => " looking through what was said",
                () if self.everywhere.is_some() => " No session that fits has these words in it.",
                () if !self.list.is_empty() => " No session fits the filter.",
                () if self.checked && self.waiting.is_empty() => " No agent sessions were found on this machine.",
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

#[cfg(test)]
mod tests {
    use super::super::catalog::{Catalog, Row, Stamp, bytes};
    use super::super::session::{Label, Title};
    use super::super::tree::Change;
    use super::*;

    fn row(n: i64, title: &str) -> Row {
        let label = Label { folder: Some("/w".into()), title: Title::Text(title.into()) };
        let stamp = Stamp { mtime: (1000 - n) * 1_000_000_000, size: 300, ..Stamp::default() };
        Row { name: format!("/s/{n}.jsonl").into(), source: 9, stamp, in_database: false, label }
    }

    fn text(f: &Frame) -> String {
        f.slots.iter().map(|s| format!("{}\n", s.bytes)).collect()
    }

    /// When the check takes too long, the newest are shown as soon as they are checked, and the header says that the
    /// rest is being checked. What the check finds doesn't move what is picked.
    #[test]
    fn a_late_check() {
        let env = Env::of("/home/m", &[("NO_COLOR", "1")]);
        let mut app = App::new(&env, (90, 20));
        let rows: Vec<Row> = (0..40).map(|n| row(n, &format!("title {n}."))).collect();
        let all = bytes(1, "/home/m", |_| "codex", &rows.iter().collect::<Vec<_>>(), &[], &[]).unwrap();
        let path = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(path.path(), all).unwrap();
        app.handle(Msg::Catalog(Catalog::load(path.path(), 1).unwrap().into()));
        // nothing that hasn't been looked at is shown
        let s = text(&app.frame(1000.0));
        assert!(s.contains("checking") && !s.contains("title 0."), "{s}");
        app.handle(Msg::Changes(vec![Change::Gone(Arc::clone(&rows[1].name))]));
        app.handle(Msg::Newest);
        let s = text(&app.frame(1000.0));
        assert!(s.contains("39 sessions") && s.contains("checking") && s.contains("title 0."), "{s}");
        assert!(!s.contains("title 1."), "{s}");
        for _ in 0..3 {
            app.key(KeyEvent::from(KeyCode::Down));
        }
        assert_eq!(app.list.picked().unwrap().0, rows[4].name);
        let new: Vec<Change> = (0..5).map(|n| Change::Now(row(-10 - n, "late"))).collect();
        app.handle(Msg::Changes(new));
        app.handle(Msg::Changes(vec![Change::Gone(Arc::clone(&rows[2].name))]));
        app.handle(Msg::Checked);
        let s = text(&app.frame(1000.0));
        assert!(s.contains("43 sessions") && !s.contains("checking") && s.contains("late"), "{s}");
        assert_eq!(app.list.picked().unwrap().0, rows[4].name);
        // when it goes, the one in its place is picked
        app.handle(Msg::Changes(vec![Change::Gone(Arc::clone(&rows[4].name))]));
        app.frame(1000.0);
        assert_eq!(app.list.picked().unwrap().0, rows[5].name);
    }

    /// The catalog and what is newer are filtered and ordered as one list.
    #[test]
    fn one_order_and_one_filter() {
        let env = Env::of("/home/m", &[]);
        let rows: Vec<Row> = (0..300).map(|n| row(n, &format!("T{} Word{}", n % 7, n % 11))).collect();
        let all = bytes(1, "/home/m", |_| "codex", &rows.iter().step_by(2).collect::<Vec<_>>(), &[], &[]).unwrap();
        let path = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(path.path(), all).unwrap();
        let mut list = List::new(&env);
        list.start(Catalog::load(path.path(), 1).unwrap().into());
        list.change(rows.iter().skip(1).step_by(2).cloned().map(Change::Now).collect());
        list.place(1000);
        list.refresh();
        for filter in ["", "word3", "t2 WORD5", "w t1 codex", "codex /w", "none", "\n"] {
            list.set_filter(filter.into());
            let words: Vec<String> = filter.to_lowercase().split_whitespace().map(str::to_owned).collect();
            let fits = |r: &&Row| {
                let Title::Text(t) = &r.label.title else { return false };
                words.iter().all(|w| format!("codex /w {t}").to_lowercase().contains(w.as_str()))
            };
            let want: Vec<_> = rows.iter().filter(fits).map(|r| Arc::clone(&r.name)).collect();
            assert_eq!(list.names(), want, "{filter:?}");
        }
    }
}
