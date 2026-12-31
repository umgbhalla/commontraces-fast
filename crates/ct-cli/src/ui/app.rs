//! What is on the screen, and what each key does. It reads no files: the threads in load.rs do.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Instant;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ct_trace::{Harness, Homes, SessionInfo, Status, What};

use super::list::{List, Scope, Store, model, title};
use super::load::{self, Answer, Ask, Msg, Pen};
use super::notes::Change;
use super::page::{Kind, Only, Page, Sought, State, pictures};
use super::render::{Look, money, tokens, took, turn_line};
use super::review::{Subject, origin};
use crate::guard::safely;
use crate::viewer::term::{Frame, Moving};
use crate::viewer::text::{Colours, Style, Text};

const ABOVE: usize = 2;
const BELOW: usize = 1;
/// From this many columns on, the turns are beside the steps.
const WIDE: usize = 110;

enum Screen {
    List(Box<List>),
    Page(Box<Page>),
}

/// A line that is being typed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Typing {
    Filter,
    Words,
    Note,
}

pub struct App {
    size: (usize, usize),
    colour: Colours,
    home: String,
    homes: Homes,
    changed: bool,
    /// To the thread that keeps the notes.
    pen: Sender<Pen>,
    /// The page and the step that a note is being written on.
    note_on: Option<(u64, String)>,
    to: Sender<Msg>,
    pub store: Store,
    trouble: BTreeMap<&'static str, Vec<String>>,
    /// The harnesses that have been looked for on the disk.
    looked: Vec<Harness>,
    /// The list, and what was opened from it, the last one on the screen.
    screens: Vec<Screen>,
    pages: u64,
    typing: Option<(Typing, String)>,
    help: bool,
    note: Option<String>,
    pub ended: bool,
}

impl App {
    #[must_use]
    pub fn new(
        homes: Homes,
        pen: Sender<Pen>,
        home: &str,
        to: Sender<Msg>,
        size: (usize, usize),
        colour: Colours,
    ) -> App {
        App {
            size,
            colour,
            home: home.into(),
            homes,
            changed: true,
            pen,
            note_on: None,
            to,
            store: Store::default(),
            trouble: BTreeMap::new(),
            looked: vec![],
            screens: vec![Screen::List(Box::default())],
            pages: 0,
            typing: None,
            help: false,
            note: None,
            ended: false,
        }
    }

    /// Whether everything has been looked for once.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.looked.len() == 2
    }

    #[must_use]
    pub fn shows_list(&self) -> bool {
        matches!(self.screens.last(), Some(Screen::List(_)))
    }

    /// The page on the screen, for tests and measuring.
    #[must_use]
    pub fn open_page(&self) -> Option<&Page> {
        match self.screens.last() {
            Some(Screen::Page(p)) => Some(p),
            _ => None,
        }
    }

    /// Whether all of the open session is there.
    #[must_use]
    pub fn is_whole(&self) -> bool {
        self.open_page().is_some_and(|p| p.state != State::Reading)
    }

    /// Whether there is a time on the screen that goes on.
    #[must_use]
    pub fn is_at_work(&self) -> bool {
        self.open_page().is_some_and(Page::is_at_work)
    }

    /// Whether code on the screen has no colours yet.
    #[must_use]
    pub fn misses(&self) -> bool {
        !self.help && self.open_page().is_some_and(Page::misses)
    }

    /// Whether anything on the screen may have changed since this was last asked.
    pub fn is_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// Make ready what may be on the screen next. True when there is more to do than there was time for.
    pub fn look_ahead(&mut self, until: Instant) -> bool {
        let Some(Screen::Page(p)) = self.screens.last_mut() else { return false };
        safely(|| p.look_ahead(until)).unwrap_or(false)
    }

    pub fn handle(&mut self, msg: Msg) {
        self.changed |= !matches!(msg, Msg::Colours);
        if let Err(bug) = safely(|| self.take(msg)) {
            self.broke(bug);
        }
    }

    /// A bug costs the session that is open.
    fn broke(&mut self, bug: String) {
        if let Some(Screen::Page(p)) = self.screens.last_mut() {
            (p.steps, p.turns) = (vec![], vec![]);
            let info = Arc::clone(&p.info);
            let ask = std::sync::mpsc::channel().0;
            **p = Page::new(p.number, info, ask, &self.home, self.colour);
            p.state = State::Failed(bug);
        } else {
            self.note = Some(bug);
        }
    }

    fn take(&mut self, msg: Msg) {
        match msg {
            Msg::Input(Event::Key(k)) if k.kind != KeyEventKind::Release => self.key(k),
            Msg::Input(Event::Paste(s)) => {
                if let Some((_, text)) = &mut self.typing {
                    text.extend(s.chars().map(|c| if c.is_control() { ' ' } else { c }));
                    self.typed();
                }
            }
            Msg::Input(Event::Resize(columns, rows)) => self.size = (columns.into(), rows.into()),
            Msg::Input(Event::Mouse(m)) => self.mouse(m.kind, usize::from(m.column), usize::from(m.row)),
            Msg::Input(_) => {}
            Msg::Listed(harness, listed, looked) => {
                self.trouble.insert(harness.name(), listed.trouble);
                if looked && !self.looked.contains(&harness) {
                    self.looked.push(harness);
                }
                self.store.put(harness, listed.sessions);
                if let Some(Screen::Page(p)) = self.screens.last_mut() {
                    p.learn(&self.store, crate::listing::now());
                }
            }
            Msg::Page(number, answer) => {
                let page = self.screens.iter_mut().find_map(|s| match s {
                    Screen::Page(p) if p.number == number => Some(p),
                    _ => None,
                });
                let Some(p) = page else { return };
                let is_part = matches!(*answer, Answer::Part(_) | Answer::Full(_));
                if let Some(said) = p.take(*answer) {
                    self.note = Some(said);
                }
                if is_part {
                    p.learn(&self.store, crate::listing::now());
                }
            }
            Msg::Noted(_, Err(why)) => self.note = Some(why),
            Msg::Noted(session, Ok(notes)) => {
                self.store.mark(&session, notes.len());
                for s in &mut self.screens {
                    if let Screen::Page(p) = s
                        && p.info.id == session
                        && !p.is_review
                    {
                        p.take_notes(notes.clone());
                    }
                }
            }
            Msg::Marks(marks) => self.store.marks(marks),
            Msg::Dark(dark) => {
                self.colour.dark = Some(dark);
                for s in &mut self.screens {
                    if let Screen::Page(p) = s {
                        p.set_colours(self.colour);
                    }
                }
            }
            Msg::Colours => {
                let keys = super::render::code::news();
                let last = self.screens.len().saturating_sub(1);
                for (i, s) in self.screens.iter_mut().enumerate() {
                    if let Screen::Page(p) = s {
                        self.changed |= p.coloured(&keys) && i == last;
                    }
                }
            }
            Msg::Stop => self.ended = true,
        }
    }

    fn open(&mut self, info: &Arc<SessionInfo>) {
        self.tell_shown(false);
        self.pages += 1;
        let ask = load::open(&self.homes, info, self.pages, &self.to);
        let page = Page::new(self.pages, Arc::clone(info), ask, &self.home, self.colour);
        self.screens.push(Screen::Page(page.into()));
        let _ = self.pen.send(Pen::Read(info.id.clone()));
    }

    fn tell_shown(&self, shown: bool) {
        if let Some(Screen::Page(p)) = self.screens.last() {
            p.ask(Ask::Shown(shown));
        }
    }

    fn close(&mut self) {
        if self.screens.len() > 1 {
            // a long session takes a while to be forgotten
            if let Some(Screen::Page(p)) = self.screens.pop() {
                let Page { steps, .. } = *p;
                std::thread::spawn(move || drop(steps));
            }
            self.tell_shown(true);
            // it wasn't told what happened while it was covered
            if let Some(Screen::Page(p)) = self.screens.last_mut() {
                p.learn(&self.store, crate::listing::now());
            }
        } else {
            self.ended = true;
        }
    }

    fn mouse(&mut self, kind: MouseEventKind, column: usize, row: usize) {
        if self.help || self.typing.is_some() {
            return;
        }
        let left = self.left();
        let line = row.checked_sub(ABOVE).filter(|_| row + BELOW < self.size.1);
        match (self.screens.last_mut(), kind) {
            (Some(Screen::List(l)), MouseEventKind::ScrollDown) => l.step(3),
            (Some(Screen::List(l)), MouseEventKind::ScrollUp) => l.step(-3),
            (Some(Screen::List(l)), MouseEventKind::Down(MouseButton::Left)) => {
                let before = l.picked;
                if line.is_some_and(|r| l.click(r)) && l.picked == before {
                    self.enter();
                }
            }
            (Some(Screen::Page(p)), MouseEventKind::ScrollDown) => p.scroll(3),
            (Some(Screen::Page(p)), MouseEventKind::ScrollUp) => p.scroll(-3),
            (Some(Screen::Page(p)), MouseEventKind::Down(MouseButton::Left)) => {
                let Some(row) = line else { return };
                if column < left {
                    let first = first_turn(p, self.size.1.saturating_sub(ABOVE + BELOW));
                    p.go_turn(first + row);
                    return;
                }
                let before = p.at();
                if p.click(row) && p.at() == before {
                    self.enter();
                }
            }
            _ => {}
        }
    }

    fn key(&mut self, k: KeyEvent) {
        self.note = None;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.ended = true;
        } else if self.help {
            self.help = false;
        } else if self.typing.is_some() {
            self.type_key(k.code, ctrl);
        } else if ctrl {
            match k.code {
                KeyCode::Char('d') => self.move_page(1),
                KeyCode::Char('u') => self.move_page(-1),
                _ => {}
            }
        } else if k.code == KeyCode::Char('?') {
            self.help = true;
        } else if self.shows_list() {
            self.list_key(k.code);
        } else {
            self.page_key(k.code);
        }
    }

    fn move_page(&mut self, by: isize) {
        match self.screens.last_mut() {
            Some(Screen::List(l)) => l.page(by),
            Some(Screen::Page(p)) => p.page(by),
            None => {}
        }
    }

    fn type_key(&mut self, code: KeyCode, ctrl: bool) {
        let Some((what, mut text)) = self.typing.take() else { return };
        match code {
            KeyCode::Enter => return self.end_typing(what, text),
            KeyCode::Esc => {
                if what == Typing::Filter {
                    self.set_filter(String::new());
                }
                return;
            }
            KeyCode::Up | KeyCode::Down if what == Typing::Filter => {
                if let Some(Screen::List(l)) = self.screens.last_mut() {
                    l.step(if code == KeyCode::Up { -1 } else { 1 });
                }
            }
            KeyCode::Char('u') if ctrl => text.clear(),
            KeyCode::Char('w') if ctrl => {
                let end = text.trim_end().rfind(' ').map_or(0, |i| i + 1);
                text.truncate(end);
            }
            KeyCode::Char(c) if !ctrl => text.push(c),
            KeyCode::Backspace if text.is_empty() => return,
            KeyCode::Backspace => drop(text.pop()),
            _ => {}
        }
        self.typing = Some((what, text));
        self.typed();
    }

    fn typed(&mut self) {
        if let Some((Typing::Filter, text)) = &self.typing {
            self.set_filter(text.clone());
        }
    }

    fn set_filter(&mut self, filter: String) {
        if let Some(Screen::List(l)) = self.screens.last_mut() {
            l.filter = filter;
        }
    }

    fn end_typing(&mut self, what: Typing, text: String) {
        let Some(Screen::Page(p)) = self.screens.last_mut() else { return };
        match what {
            Typing::Filter => {}
            Typing::Note => {
                let Some((_, step)) = self.note_on.take().filter(|n| n.0 == p.number) else { return };
                let change = Change::Write(text.trim().to_owned());
                let _ = self.pen.send(Pen::Change(p.info.id.clone(), step, change));
            }
            Typing::Words => self.note = p.look_for(text).map(str::to_owned),
        }
    }

    fn list_key(&mut self, code: KeyCode) {
        let deep = self.screens.len() > 1;
        let Some(Screen::List(l)) = self.screens.last_mut() else { return };
        l.refresh(&self.store);
        match code {
            KeyCode::Down | KeyCode::Char('j') => l.step(1),
            KeyCode::Up | KeyCode::Char('k') => l.step(-1),
            KeyCode::PageDown | KeyCode::Char(' ') => l.page(1),
            KeyCode::PageUp | KeyCode::Char('b') => l.page(-1),
            KeyCode::Home | KeyCode::Char('g') => l.step(isize::MIN / 2),
            KeyCode::End | KeyCode::Char('G') => l.step(isize::MAX / 2),
            KeyCode::Char('/') => self.typing = Some((Typing::Filter, l.filter.clone())),
            KeyCode::Char('a') if !deep => {
                l.scope = if l.scope == Scope::Main { Scope::All } else { Scope::Main };
                l.picked = 0;
            }
            KeyCode::Char('s') => self.agents_of_picked(),
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.enter(),
            KeyCode::Esc if !l.filter.is_empty() => l.filter.clear(),
            KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') if deep => self.close(),
            KeyCode::Char('q') => self.close(),
            _ => {}
        }
    }

    /// List the sessions that the picked one started, or the open one.
    fn agents_of_picked(&mut self) {
        let id = match self.screens.last() {
            Some(Screen::List(l)) => l.session().map(|s| s.id.clone()),
            Some(Screen::Page(p)) => Some(p.info.id.clone()),
            None => None,
        };
        let Some(id) = id else { return };
        if self.store.children(&id).is_empty() {
            self.note = Some("it started no agents".into());
        } else {
            self.list_of(Scope::Of(id, None));
        }
    }

    fn list_of(&mut self, scope: Scope) {
        self.tell_shown(false);
        let mut list = List::of(scope);
        if let Some(p) = self.open_page() {
            list.runs = p.runs();
        }
        self.screens.push(Screen::List(list.into()));
    }

    /// What the open session came to, on a page of its own.
    fn review(&mut self) {
        let Some(p) = self.open_page() else { return };
        let info = Arc::clone(&p.info);
        if p.state != State::Ready || info.harness.is_none() || p.is_review {
            self.note = Some("there is nothing to sum up yet".into());
            return;
        }
        let mut agents = vec![];
        let mut next = vec![info.id.clone()];
        while let Some(id) = next.pop() {
            for s in self.store.children(&id) {
                next.push(s.id.clone());
                agents.push(Arc::clone(s));
            }
        }
        let (steps, starts) = p.for_review();
        let n = p.totals.clone();
        let worked: f64 = p.turns.iter().filter_map(|t| t.took).sum();
        let mut facts = vec![format!("{} at work", took(worked))];
        if n.input + n.output > 0 {
            facts.push(format!(
                "{} tokens in, {} of them cached, {} out",
                tokens(n.input),
                tokens(n.cached),
                tokens(n.output)
            ));
        }
        facts.extend(n.cost.or(info.cost).map(money));
        let number = self.pages + 1;
        let (ask, page) = std::sync::mpsc::channel();
        let subject = Subject {
            page,
            turns: p.turns.clone(),
            notes: p.notes.clone(),
            info: Arc::clone(&info),
            facts: facts.join("   "),
            steps,
            starts,
            agents,
        };
        p.ask(Ask::Review(number, subject.into()));
        self.pages = number;
        self.tell_shown(false);
        let mut page = Page::new(number, info, ask, &self.home, self.colour);
        page.is_review = true;
        page.follows = false;
        self.screens.push(Screen::Page(page.into()));
    }

    /// From a line of a review to the step it is about.
    fn go_to(&mut self, session: &str, step: &str) {
        let below = self.screens.len().checked_sub(2).and_then(|i| self.screens.get(i));
        if matches!(below, Some(Screen::Page(p)) if p.info.id == session) {
            self.close();
        } else if let Some(s) = self.store.get(session).cloned() {
            self.open(&s);
        } else {
            self.note = Some("that session isn't there any more".into());
            return;
        }
        if let Some(Screen::Page(p)) = self.screens.last_mut() {
            p.seek(Sought::Step(step.to_owned()));
        }
    }

    /// Go to the session that started this one, at the step that did.
    fn up(&mut self) {
        let Some(info) = self.open_page().map(|p| Arc::clone(&p.info)) else { return };
        let Some(parent) = info.parent.as_ref().and_then(|id| self.store.get(id)).cloned() else {
            self.note = Some("no other session started this one".into());
            return;
        };
        let sought = info.agent.as_ref().and_then(|a| a.run.clone()).unwrap_or_else(|| info.id.clone());
        let is_parent = |s: &Screen| matches!(s, Screen::Page(p) if p.info.id == parent.id);
        if let Some(at) = self.screens.iter().rposition(is_parent) {
            while self.screens.len() > at + 1 {
                self.close();
            }
        } else {
            self.close();
            self.open(&parent);
        }
        if let Some(Screen::Page(p)) = self.screens.last_mut() {
            p.seek(Sought::Agent(sought));
        }
    }

    fn page_key(&mut self, code: KeyCode) {
        let Some(Screen::Page(p)) = self.screens.last_mut() else { return };
        let jump = match code {
            KeyCode::Char(']') => Some((Kind::Prompt, true)),
            KeyCode::Char('[') => Some((Kind::Prompt, false)),
            KeyCode::Char('e') => Some((Kind::Edit, true)),
            KeyCode::Char('E') => Some((Kind::Edit, false)),
            KeyCode::Char('f') => Some((Kind::Failure, true)),
            KeyCode::Char('F') => Some((Kind::Failure, false)),
            KeyCode::Char('a') => Some((Kind::Agent, true)),
            KeyCode::Char('A') => Some((Kind::Agent, false)),
            KeyCode::Char('\'') => Some((Kind::Marked, true)),
            KeyCode::Char('"') => Some((Kind::Marked, false)),
            _ => None,
        };
        if let Some((kind, down)) = jump {
            if !p.jump(kind, down) {
                let what = match kind {
                    Kind::Prompt => "prompt",
                    Kind::Edit => "edit",
                    Kind::Failure => "failure",
                    Kind::Agent => "agent",
                    Kind::Marked => "marked step",
                };
                self.note = Some(format!("no {what} {} here", if down { "after" } else { "before" }));
            }
            return;
        }
        match code {
            KeyCode::Down | KeyCode::Char('j') => p.walk(true),
            KeyCode::Up | KeyCode::Char('k') => p.walk(false),
            KeyCode::PageDown | KeyCode::Char(' ') => p.page(1),
            KeyCode::PageUp | KeyCode::Char('b') => p.page(-1),
            KeyCode::Home | KeyCode::Char('g') => p.end(false),
            KeyCode::End | KeyCode::Char('G') => p.end(true),
            KeyCode::Char('J') => p.go_turn(p.turn() + 1),
            KeyCode::Char('K') => p.go_turn(p.turn().saturating_sub(1)),
            KeyCode::Char('o') => {
                if !p.open_fold() {
                    p.toggle();
                }
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => self.enter(),
            KeyCode::Char('r') => p.ask_raw(),
            KeyCode::Char('.') => p.toggle_everything(),
            KeyCode::Char('i') => match p.step().filter(|s| !pictures(s).is_empty()).cloned() {
                Some(s) => p.ask(Ask::Picture(s, 0)),
                None => self.note = Some("there is no picture in this step".into()),
            },
            KeyCode::Char('s') => self.agents_of_picked(),
            KeyCode::Char('u') => self.up(),
            KeyCode::Char('v') => self.review(),
            KeyCode::Char('m') if !p.is_review => {
                if let Some(s) = p.step() {
                    let _ = self.pen.send(Pen::Change(p.info.id.clone(), s.id.clone(), Change::Mark));
                }
            }
            KeyCode::Char('c') if !p.is_review => {
                if let Some(s) = p.step() {
                    self.note_on = Some((p.number, s.id.clone()));
                    self.typing = Some((Typing::Note, p.note()));
                }
            }
            KeyCode::Char(c @ '0'..='7') => {
                if let Some(only) = Only::of(c) {
                    p.show_only(only);
                }
            }
            KeyCode::Char('/') => self.typing = Some((Typing::Words, String::new())),
            KeyCode::Char('n') => found(p.next_found(true), &mut self.note),
            KeyCode::Char('N') => found(p.next_found(false), &mut self.note),
            KeyCode::Esc | KeyCode::Left | KeyCode::Char('q' | 'h') => {
                let over = p.back();
                if !over && p.only != Only::All {
                    p.show_only(Only::All);
                } else if !over {
                    self.close();
                }
            }
            _ => {}
        }
    }

    /// Open what is picked: a session, an agent, or more of a step.
    fn enter(&mut self) {
        // what was typed or listed since the last frame counts
        if let Some(Screen::List(l)) = self.screens.last_mut() {
            l.refresh(&self.store);
        }
        if let Some(Screen::Page(p)) = self.screens.last_mut()
            && !p.is_raw()
            && p.open_fold()
        {
            return;
        }
        if let Some((session, step)) = self.open_page().and_then(Page::step).and_then(|s| origin(&s.id))
            && self.open_page().is_some_and(|p| p.is_review && !p.is_raw())
        {
            let (session, step) = (session.to_owned(), step.to_owned());
            return self.go_to(&session, &step);
        }
        let step = match self.screens.last() {
            Some(Screen::List(l)) => {
                if let Some(s) = l.session().cloned() {
                    self.open(&s);
                }
                return;
            }
            Some(Screen::Page(p)) if !p.is_raw() => p.step().map(|s| (p.info.id.clone(), s.what.clone())),
            _ => None,
        };
        match step {
            Some((_, What::Agent { sessions, .. })) if !sessions.is_empty() => {
                let known: Vec<_> = sessions.iter().filter_map(|id| self.store.get(id)).cloned().collect();
                match known.as_slice() {
                    [] => self.toggle(),
                    [one] => self.open(&Arc::clone(one)),
                    _ => self.list_of(Scope::These(sessions)),
                }
            }
            Some((id, What::Workflow { run, .. })) if !self.store.children(&id).is_empty() => {
                self.list_of(Scope::Of(id, Some(run)));
            }
            Some(_) => self.toggle(),
            None => {}
        }
    }

    fn toggle(&mut self) {
        if let Some(Screen::Page(p)) = self.screens.last_mut() {
            p.toggle();
        }
    }

    pub fn frame(&mut self, now: f64) -> Frame {
        safely(|| self.draw(now)).unwrap_or_else(|bug| {
            self.broke(bug);
            self.draw(now)
        })
    }

    /// How many columns the turns take.
    fn left(&self) -> usize {
        let turns = self.open_page().is_some_and(|p| p.turns.len() > 1 && !p.is_raw());
        if turns && self.size.0 >= WIDE { (self.size.0 * 3 / 10).clamp(33, 52) } else { 0 }
    }

    fn draw(&mut self, now: f64) -> Frame {
        let (columns, rows) = self.size;
        let mut f = Frame { size: self.size, slots: Vec::with_capacity(rows * 3), moving: None };
        if rows < ABOVE + BELOW + 1 || columns < 20 {
            f.put(0, 0, columns, Text::of(Style::PLAIN, "too small").cut(columns).line(0, false));
            return f;
        }
        let height = rows - ABOVE - BELOW;
        if let Some(Screen::List(l)) = self.screens.last_mut() {
            l.refresh(&self.store);
        }
        let (left, right) = self.header(now);
        let mut right = right;
        let at = columns.saturating_sub(right.width() + 1);
        f.put(0, 0, at, left.cut(at.saturating_sub(2)).line(0, self.colour));
        f.put(0, at, columns - at, right.line(at, self.colour));
        f.put(1, 0, columns, Text::of(Style::DIM, &"─".repeat(columns)).line(0, self.colour));
        if self.help {
            self.show_help(&mut f, height);
        } else {
            self.show(&mut f, height, now);
        }
        f.put(rows - 1, 0, columns, self.footer().cut(columns - 1).line(0, self.colour));
        f
    }

    fn show(&mut self, f: &mut Frame, height: usize, now: f64) {
        let (columns, left) = (self.size.0, self.left());
        let colour = self.colour;
        match self.screens.last_mut() {
            Some(Screen::List(l)) => {
                let mut lines: Vec<Arc<str>> = l
                    .rows(&self.store, &self.home, now, columns, height)
                    .into_iter()
                    .map(|l| l.text.line(0, colour))
                    .collect();
                if lines.is_empty() {
                    let what = if self.looked.len() < 2 { "looking for sessions" } else { "no session fits" };
                    lines.push(Text::of(Style::DIM, &format!("  {what}")).line(0, colour));
                }
                for row in 0..height {
                    f.put(ABOVE + row, 0, columns, lines.get(row).cloned().unwrap_or_default());
                }
            }
            Some(Screen::Page(p)) => {
                p.place(columns - left, height, left, now);
                let rows = p.rows();
                let turns = if left > 0 { outline(p, left, height, colour, now) } else { vec![] };
                let why = match &p.state {
                    State::Failed(why) => Some(Text::of(Style::BAD, why)),
                    State::Reading if rows.is_empty() => Some(Text::of(Style::DIM, "reading")),
                    State::Ready if rows.is_empty() => Some(Text::of(Style::DIM, "nothing in it")),
                    _ => None,
                };
                let slot = f.slots.len();
                for row in 0..height {
                    if left > 0 {
                        f.put(ABOVE + row, 0, left, turns.get(row).cloned().unwrap_or_default());
                    }
                    let (picked, line) = rows.get(row).cloned().unwrap_or_default();
                    let mark = if picked { Text::of(Style::ACCENT, "▌").line(left, colour) } else { "".into() };
                    f.put(ABOVE + row, left, 2, mark);
                    let line = why
                        .as_ref()
                        .filter(|_| row == 1)
                        .map_or(line, |w| w.clone().cut(columns).line(left + 2, colour));
                    f.put(ABOVE + row, left + 2, columns - left - 2, line);
                }
                if left == 0 {
                    f.moving = Some(Moving { top: ABOVE, rows: height, slot, each: 2 });
                }
            }
            None => {}
        }
    }

    fn header(&self, now: f64) -> (Text, Text) {
        let mut t = Text::of(Style::PLAIN, " ");
        match self.screens.last() {
            Some(Screen::List(l)) => {
                let (main, others) = self.store.count();
                let s = |n: usize| if n == 1 { "" } else { "s" };
                match &l.scope {
                    Scope::Main => {
                        t.add(Style::BOLD, &format!("{} session{}", commas(main), s(main)));
                        t.add(Style::DIM, &format!("   {} agents under them", commas(others)));
                    }
                    Scope::All => {
                        t.add(Style::BOLD, &format!("{} sessions, agents too", commas(main + others)));
                    }
                    Scope::These(_) => {
                        t.add(Style::BOLD, &format!("{} agents", commas(l.shown.len())));
                    }
                    Scope::Of(id, _) => {
                        t.add(Style::BOLD, &format!("{} agents", commas(l.shown.len())));
                        t.add(Style::DIM, " of ").add(Style::PLAIN, self.store.get(id).map_or("", |s| title(s)));
                    }
                }
                if self.looked.len() < 2 {
                    t.add(Style::DIM, "   looking");
                }
                if !l.filter.is_empty() {
                    t.add(Style::DIM, "   with ").add(Style::ACCENT, &l.filter);
                    t.add(Style::DIM, &format!("   {}", commas(l.shown.len())));
                }
                // a harness that has no sessions because of it; ct doctor tells of the rest
                let trouble = self.trouble.iter().find(|(h, t)| !t.is_empty() && !self.store.has(h));
                let right = trouble.map_or_else(Text::new, |(_, t)| Text::of(Style::BAD, &t[0]));
                (t, right)
            }
            Some(Screen::Page(p)) => {
                let s = &p.info;
                if self.screens.len() > 2 {
                    t.add(Style::DIM, &"< ".repeat(self.screens.len() - 2));
                }
                let folder = s.folder.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
                t.add(Style::DIM, folder).add(Style::DIM, " / ").add(Style::BOLD, title(s));
                (t, self.facts(p, now))
            }
            None => (t, Text::new()),
        }
    }

    /// What stands at the right over a session.
    fn facts(&self, p: &Page, now: f64) -> Text {
        let s = &p.info;
        let mut t = Text::new();
        let status = self.store.get(&s.id).map_or(s.status, |k| k.status);
        t.add(Style::DIM, s.harness.map_or("", Harness::name));
        if !s.model.is_empty() {
            t.add(Style::DIM, " ").add(Style::CODE, model(&s.model));
        }
        match status {
            Status::Running => t.add(Style::GOOD, "  running"),
            Status::Failed => t.add(Style::BAD, "  failed"),
            Status::Interrupted => t.add(Style::DIM, "  stopped"),
            _ => &mut t,
        };
        if self.size.0 >= 100 {
            // a review says it on its page
            if let Some(start) = s.started.filter(|_| !p.is_review) {
                // the time it was at work, not the days it lay open
                let worked: f64 = p.turns.iter().filter_map(|t| t.took).sum();
                let end = if status == Status::Running { now } else { s.updated };
                let all = if worked > 0.0 { worked } else { (end - start).max(0.0) };
                t.add(Style::DIM, "  ").add(Style::DIM, &took(all));
            }
            if let Some(n) = s.tokens {
                t.add(Style::DIM, &format!("  {} tokens", tokens(n)));
            }
            if let Some(c) = p.totals.cost.or(s.cost) {
                t.add(Style::DIM, "  ").add(Style::DIM, &money(c));
            }
            let n = self.store.children(&s.id).len();
            if n > 0 {
                t.add(Style::DIM, &format!("  {n} agent{}", if n == 1 { "" } else { "s" }));
            }
        }
        t
    }

    fn footer(&self) -> Text {
        if let Some((what, text)) = &self.typing {
            let mut t = Text::of(
                Style::DIM,
                match what {
                    Typing::Filter => " only with: ",
                    Typing::Words => " look for: ",
                    Typing::Note => " note: ",
                },
            );
            t.add(Style::ACCENT, text).add(Style::ACCENT, "_");
            return t;
        }
        if let Some(note) = &self.note {
            return Text::of(Style::PLAIN, &format!(" {note}"));
        }
        if self.help {
            return Text::of(Style::DIM, " any key closes this");
        }
        match self.screens.last() {
            Some(Screen::Page(p)) if p.is_raw() => Text::of(Style::DIM, " as it was written   r closes it"),
            Some(Screen::Page(p)) => {
                let (at, all) = p.at();
                let mut t = Text::of(Style::DIM, &format!(" {} of {}", commas(at.min(all)), commas(all)));
                if p.state == State::Reading {
                    t.add(Style::DIM, ", still reading");
                }
                if p.follows {
                    t.add(Style::GOOD, "   at the end");
                }
                if p.only != Only::All {
                    t.add(Style::DIM, "   only ").add(Style::ACCENT, p.only.name()).add(Style::DIM, ", 0 shows all");
                }
                if p.is_review {
                    t.add(Style::DIM, "   enter opens a diff, or goes to the step   J K next, before   q back");
                } else if p.words.is_empty() {
                    t.add(
                        Style::DIM,
                        "   enter opens   [ ] prompts   e edits   f failures   a agents   v review   ? keys   q back",
                    );
                } else {
                    t.add(Style::DIM, "   /").add(Style::ACCENT, &p.words);
                    t.add(Style::DIM, "   n N next, before   esc ends it");
                }
                t
            }
            Some(Screen::List(_)) if self.screens.len() > 1 => {
                Text::of(Style::DIM, " enter opens   s its agents   / filters   q back")
            }
            _ => Text::of(Style::DIM, " enter opens   / filters   s its agents   a agents too   ? keys   q quits"),
        }
    }

    fn show_help(&self, f: &mut Frame, height: usize) {
        let keys: &[(&str, &str)] = if self.shows_list() {
            &[
                ("up down, j k", "move"),
                ("space b, g G", "a page on or back, the first, the last"),
                ("enter", "open the session"),
                ("s", "the agents it started"),
                ("a", "all sessions by themselves, agents too, or only yours"),
                ("/", "only the ones with these words: agent, folder, title, model, branch, running, archived, marked"),
                ("esc", "clear the filter"),
                ("q", "back, or quit"),
                ("", ""),
                ("●", "running"),
            ]
        } else {
            &[
                ("up down, j k", "the step before, the next one"),
                ("space b, g G", "a page on or back, the start, the end"),
                ("enter", "more of a step, or into the agent it started"),
                ("o", "more of a step, whatever it is"),
                ("r", "the step's record as it was written"),
                ("i", "open its picture"),
                ("v", "review: what was asked, every file with one diff, what failed"),
                ("m c", "mark a step, write a note on it"),
                ("' \"", "the next marked step, the one before"),
                ("1 2 3 4", "only what was said, commands, edits, reads"),
                ("5 6 7 0", "only agents, failures, marked steps; everything"),
                ("[ ]", "the prompt before, the next prompt"),
                ("e E", "the next edit, the one before"),
                ("f F", "the next failure, the one before"),
                ("a A", "the next agent, the one before"),
                ("J K", "the next turn, the one before"),
                ("s", "all agents of this session"),
                ("u", "up to the session that started this one"),
                ("/ n N", "look for words, the next place, the one before"),
                (".", "show the harness's bookkeeping too"),
                ("q", "back"),
            ]
        };
        for row in 0..height {
            let line = row.checked_sub(1).and_then(|i| keys.get(i)).map(|(k, what)| {
                let mut t = Text::of(Style::PLAIN, "  ");
                t.add_cell(Style::ACCENT, k, 16).add(Style::PLAIN, what);
                t.cut(self.size.0).line(0, self.colour)
            });
            f.put(ABOVE + row, 0, self.size.0, line.unwrap_or_default());
        }
    }
}

fn found(there: bool, note: &mut Option<String>) {
    if !there {
        *note = Some("no more of these".into());
    }
}

/// The first turn that is shown beside the steps.
fn first_turn(p: &Page, height: usize) -> usize {
    p.turn().saturating_sub(height / 2).min(p.turns.len().saturating_sub(height))
}

/// The turns, for the side of the screen.
fn outline(p: &Page, width: usize, height: usize, colour: Colours, now: f64) -> Vec<Arc<str>> {
    let (here, first) = (p.turn(), first_turn(p, height));
    let look = Look { width: width - 3, open: false, folder: "", home: "", now };
    let rows = p.turns.iter().enumerate().skip(first).take(height);
    rows.map(|(i, t)| {
        let mark = if i == here { "▌" } else { " " };
        let mut line = Text::of(Style::ACCENT, mark);
        line.append(&turn_line(t, i + 1, &look).text);
        line.line(0, colour)
    })
    .collect()
}

fn commas(n: usize) -> String {
    super::render::commas(n as u64)
}
