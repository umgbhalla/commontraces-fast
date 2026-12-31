//! One open session: its steps, which of them is picked, and what is on the screen.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Sender;

use ct_trace::{Part, Picture, SessionInfo, Status, Step, Totals, Turn, What, Who};

use super::list::{Store, lasted};
use super::load::{Answer, Ask};
use super::render::{self, Line, Look};
use crate::viewer::text::{Colours, Style, Text};

/// The pictures of a step, in the order Trace::picture counts them.
#[must_use]
pub fn pictures(step: &Step) -> &[Picture] {
    match &step.what {
        What::Said { pictures, .. } | What::Read { pictures, .. } | What::Tool { pictures, .. } => pictures,
        _ => &[],
    }
}

/// What a person can jump to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Prompt,
    Edit,
    Failure,
    Agent,
}

fn is(step: &Step, kind: Kind) -> bool {
    match kind {
        Kind::Prompt => matches!(step.what, What::Said { who: Who::Person, .. }),
        Kind::Edit => matches!(step.what, What::Edited { .. }),
        Kind::Failure => step.status == Status::Failed,
        Kind::Agent => matches!(step.what, What::Agent { .. } | What::Workflow { .. }),
    }
}

/// Whether a step is hidden until everything is asked for: it says nothing to a person.
fn is_quiet(step: &Step) -> bool {
    match &step.what {
        What::Bookkeeping { .. } => true,
        What::Thought { text } => text.is_empty(),
        _ => false,
    }
}

#[derive(Debug, PartialEq)]
pub enum State {
    Reading,
    Ready,
    Failed(String),
}

/// A step's records, laid out.
struct Raw {
    lines: Vec<String>,
    top: usize,
}

pub struct Page {
    /// Tells this one from the others that are open.
    pub number: u64,
    pub info: Arc<SessionInfo>,
    pub steps: Vec<Step>,
    pub turns: Vec<Turn>,
    pub totals: Totals,
    pub state: State,
    ask: Sender<Ask>,
    /// The places in steps of the ones that are shown.
    shown: Vec<usize>,
    /// Places in shown, and in the lines of the first one.
    top: (usize, usize),
    pub picked: usize,
    open: HashSet<String>,
    /// Each step as it is drawn, by its place in steps.
    drawn: HashMap<usize, Rc<Vec<Arc<str>>>>,
    /// The same with the empty line above it, when it has one.
    lines: HashMap<usize, Rc<Vec<Arc<str>>>>,
    /// The steps with code that has no colours yet, and how far the colours were then.
    waiting: HashSet<usize>,
    colours_turn: u64,
    /// Columns, rows, and the first column on the screen.
    area: (usize, usize, usize),
    colour: Colours,
    home: String,
    /// Stay at the end while more comes.
    pub follows: bool,
    /// Whether a key has been pressed: then it isn't moved to another place any more.
    touched: bool,
    pub everything: bool,
    raw: Option<Raw>,
    pub words: String,
    /// The agent whose step is to be picked when it is there.
    sought: Option<String>,
    now: f64,
}

impl Page {
    #[must_use]
    pub fn new(number: u64, info: Arc<SessionInfo>, ask: Sender<Ask>, home: &str, colour: Colours) -> Page {
        Page {
            number,
            follows: info.status == Status::Running,
            info,
            steps: vec![],
            turns: vec![],
            totals: Totals::default(),
            state: State::Reading,
            ask,
            shown: vec![],
            top: (0, 0),
            picked: 0,
            open: HashSet::new(),
            drawn: HashMap::new(),
            lines: HashMap::new(),
            waiting: HashSet::new(),
            colours_turn: 0,
            area: (80, 20, 0),
            colour,
            home: home.into(),
            touched: false,
            everything: false,
            raw: None,
            words: String::new(),
            sought: None,
            now: 0.0,
        }
    }

    pub fn ask(&self, ask: Ask) {
        let _ = self.ask.send(ask);
    }

    /// Take an answer in. What comes back is a line for the person.
    pub fn take(&mut self, answer: Answer) -> Option<String> {
        match answer {
            Answer::Info(info) => {
                self.info = Arc::from(info);
            }
            Answer::Part(part) => self.part(part),
            Answer::Full(step) => {
                if let Some(i) = self.steps.iter().rposition(|s| s.id == step.id) {
                    self.steps[i] = *step;
                    self.forget(i);
                }
            }
            Answer::Raw(id, records) => {
                if self.step().is_some_and(|s| s.id == id) {
                    self.raw = Some(Raw { lines: laid_out(&records), top: 0 });
                }
            }
            Answer::Said(what) => return Some(what).filter(|w| !w.is_empty()),
            Answer::Failed(why) => self.state = State::Failed(why),
        }
        None
    }

    fn part(&mut self, part: Part) {
        let picked = self.step().map(|s| s.id.clone());
        let from_end = self.shown.len() - self.picked.min(self.shown.len());
        let top = self.shown.get(self.top.0).map(|i| self.steps[*i].id.clone());
        match part {
            Part::End { steps, turns } => (self.steps, self.turns) = (steps, turns),
            Part::All { steps, turns, totals } => {
                (self.steps, self.turns, self.totals, self.state) = (steps, turns, totals, State::Ready);
            }
            Part::More { from, steps, turns, totals } => {
                self.steps.truncate(from);
                self.steps.extend(steps);
                (self.turns, self.totals) = (turns, totals);
                self.drawn.retain(|i, _| *i < from);
                self.lines.retain(|i, _| *i < from);
                self.waiting.retain(|i| *i < from);
                self.choose_shown();
                if self.follows {
                    self.end(true);
                } else {
                    self.picked = self.picked.min(self.shown.len().saturating_sub(1));
                    self.top.0 = self.top.0.min(self.picked);
                }
                return;
            }
        }
        self.forget_all();
        self.choose_shown();
        if self.follows {
            self.end(true);
        } else if self.touched {
            // everything is there now: stay where the person is
            let at = |id: Option<String>| {
                let id = id?;
                self.shown.iter().position(|i| self.steps[*i].id == id)
            };
            let (picked, top) = (at(picked), at(top));
            // a step can have another id when all is read
            self.picked = picked.unwrap_or(self.shown.len().saturating_sub(from_end));
            self.top = (top.unwrap_or(self.picked), if top.is_some() { self.top.1 } else { 0 });
        } else {
            // what the harness told the model comes before the first prompt, and is there to scroll up to
            let first = self.shown.iter().position(|i| render::is_prompt(&self.steps[*i])).unwrap_or(0);
            (self.picked, self.top) = (first, (first, usize::from(first > 0)));
            self.settle();
        }
        self.go_sought();
    }

    /// What the list knows of the agents: how they stand now, what they were asked, their model and time.
    pub fn learn(&mut self, store: &Store, now: f64) {
        let mut changed = vec![];
        for (i, step) in self.steps.iter_mut().enumerate() {
            let before = step.status;
            match &mut step.what {
                What::Agent { verb, name, kind, task, model, sessions, .. } if verb == "started" => {
                    let Some(s) = sessions.first().and_then(|id| store.get(id)) else { continue };
                    let was = (before, step.took, model.len(), name.len(), task.head.len());
                    if matches!(before, Status::Unknown | Status::Running) && s.status != Status::Unknown {
                        step.status = s.status;
                    }
                    // an agent's own time says more than how long its start took
                    if step.status != Status::Running {
                        step.took = lasted(s, now).filter(|t| *t > step.took.unwrap_or(0.0)).or(step.took);
                    }
                    if !s.model.is_empty() {
                        model.clone_from(&s.model);
                    }
                    if let Some(a) = &s.agent {
                        if name.is_empty() {
                            name.clone_from(&a.name);
                        }
                        if kind.is_empty() {
                            kind.clone_from(&a.kind);
                        }
                        if task.is_empty() && a.task != *name {
                            *task = a.task.as_str().into();
                        }
                    }
                    if was != (step.status, step.took, model.len(), name.len(), task.head.len()) {
                        changed.push(i);
                    }
                }
                What::Workflow { run, agents, .. } => {
                    let of = |s: &&Arc<SessionInfo>| s.agent.as_ref().is_some_and(|a| a.run.as_ref() == Some(run));
                    let all: Vec<_> = store.children(&self.info.id).iter().filter(of).collect();
                    let now = (all.len(), all.iter().filter(|s| s.status == Status::Running).count());
                    if now.1 > 0 && step.status == Status::Unknown {
                        step.status = Status::Running;
                    }
                    if now != *agents || before != step.status {
                        *agents = now;
                        changed.push(i);
                    }
                }
                _ => {}
            }
        }
        changed.into_iter().for_each(|i| self.forget(i));
    }

    /// The names of the workflow runs in it.
    #[must_use]
    pub fn runs(&self) -> HashMap<String, String> {
        let named = |s: &Step| match &s.what {
            What::Workflow { name, run, .. } if !name.is_empty() => Some((run.clone(), name.clone())),
            _ => None,
        };
        self.steps.iter().filter_map(named).collect()
    }

    /// Go to the step that started an agent, now or when it is read.
    pub fn seek(&mut self, agent: String) {
        self.sought = Some(agent);
        self.go_sought();
    }

    fn go_sought(&mut self) {
        let Some(id) = &self.sought else { return };
        let run = id.rsplit('/').next().unwrap_or(id);
        let is_it = |s: &Step| match &s.what {
            What::Agent { verb, sessions, .. } => verb == "started" && sessions.contains(id),
            What::Workflow { run: r, .. } => r == run,
            _ => false,
        };
        if let Some(at) = self.shown.iter().position(|i| is_it(&self.steps[*i])) {
            self.sought = None;
            self.go(at);
        } else if self.state == State::Ready {
            self.sought = None;
        }
    }

    /// Whether something on the screen is still at work, and its time goes on.
    #[must_use]
    pub fn is_at_work(&self) -> bool {
        self.drawn.keys().any(|i| self.steps.get(*i).is_some_and(|s| s.status == Status::Running))
    }

    fn choose_shown(&mut self) {
        let all = self.steps.iter().enumerate();
        self.shown = all.filter(|(_, s)| self.everything || !is_quiet(s)).map(|(i, _)| i).collect();
    }

    /// Show what says nothing too, or not any more.
    pub fn toggle_everything(&mut self) {
        let at = self.shown.get(self.picked).copied().unwrap_or(0);
        self.everything = !self.everything;
        self.forget_all();
        self.choose_shown();
        self.go(self.shown.partition_point(|i| *i < at));
    }

    #[must_use]
    pub fn step(&self) -> Option<&Step> {
        self.shown.get(self.picked).map(|i| &self.steps[*i])
    }

    /// Lay it out for a place on the screen.
    pub fn place(&mut self, width: usize, height: usize, column: usize, now: f64) {
        if (width, column) != (self.area.0, self.area.2) {
            self.forget_all();
            self.top.1 = 0;
        }
        let taller = height != self.area.1;
        self.area = (width, height, column);
        if now - self.now >= 1.0 {
            self.now = now;
            let steps = &self.steps;
            let at_work = self.drawn.keys().filter(|i| steps.get(**i).is_some_and(|s| s.status == Status::Running));
            at_work.copied().collect::<Vec<_>>().into_iter().for_each(|i| self.forget(i));
        }
        let turn = render::colours_turn();
        if turn != self.colours_turn {
            self.colours_turn = turn;
            for i in std::mem::take(&mut self.waiting) {
                self.forget(i);
            }
        }
        if self.lines.len() > 4000 {
            self.forget_all();
        }
        if taller && self.follows {
            self.end(true);
        }
    }

    fn forget_all(&mut self) {
        self.drawn.clear();
        self.lines.clear();
        self.waiting.clear();
    }

    /// Draw a step again. Whether there is an empty line after it may change too.
    fn forget(&mut self, i: usize) {
        self.drawn.remove(&i);
        self.lines.remove(&i);
        if let Some(next) = self.shown.get(self.shown.partition_point(|s| *s <= i)) {
            self.lines.remove(next);
        }
    }

    pub fn set_colours(&mut self, colour: Colours) {
        self.colour = colour;
        self.forget_all();
    }

    /// Whether code that was drawn has no colours yet.
    #[must_use]
    pub fn waits(&self) -> bool {
        !self.waiting.is_empty()
    }

    fn drawn(&mut self, i: usize) -> Rc<Vec<Arc<str>>> {
        if let Some(l) = self.drawn.get(&i) {
            return Rc::clone(l);
        }
        let step = &self.steps[i];
        let (width, _, column) = self.area;
        let look = Look {
            width: width.saturating_sub(2),
            open: self.open.contains(&step.id),
            folder: &self.info.folder,
            home: &self.home,
            now: self.now,
        };
        // a bug in drawing one step costs that step
        let drawn = crate::guard::safely(|| render::step(step, &look))
            .unwrap_or_else(|bug| vec![Line::from(Text::of(Style::BAD, &bug).cut(look.width))]);
        if drawn.iter().any(|l| l.waits) {
            self.waiting.insert(i);
        }
        let words = self.words.to_lowercase();
        let line = |mut l: Line| {
            if !words.is_empty() {
                l.text.mark(&places(l.text.as_str(), &words));
            }
            l.text.line(column + 2, self.colour)
        };
        let out: Rc<Vec<_>> = Rc::new(drawn.into_iter().map(line).collect());
        self.drawn.insert(i, Rc::clone(&out));
        out
    }

    /// The lines of one shown step, with an empty one above it where that is easier to read.
    fn lines(&mut self, at: usize) -> Rc<Vec<Arc<str>>> {
        let i = self.shown[at];
        if let Some(l) = self.lines.get(&i) {
            return Rc::clone(l);
        }
        let mut out = self.drawn(i);
        if let Some(before) = at.checked_sub(1).map(|b| self.shown[b]) {
            let above = self.drawn(before).len() > 1;
            if render::apart(&self.steps[before], above, &self.steps[i], out.len() > 1) {
                out = Rc::new(std::iter::once(Arc::from("")).chain(out.iter().cloned()).collect());
            }
        }
        self.lines.insert(i, Rc::clone(&out));
        out
    }

    /// The lowest place the top can be at.
    fn lowest(&mut self) -> (usize, usize) {
        let mut left = self.area.1;
        for at in (0..self.shown.len()).rev() {
            let n = self.lines(at).len();
            if n >= left {
                return (at, n - left);
            }
            left -= n;
        }
        (0, 0)
    }

    fn settle(&mut self) {
        if self.shown.len() - self.top.0.min(self.shown.len()) <= self.area.1 {
            self.top = self.top.min(self.lowest());
        }
    }

    pub fn scroll(&mut self, by: isize) {
        if let Some(raw) = &mut self.raw {
            raw.top = raw.top.saturating_add_signed(by).min(raw.lines.len().saturating_sub(self.area.1));
            return;
        }
        if self.shown.is_empty() {
            return;
        }
        self.move_top(by);
        // what is picked stays on the screen
        let (first, last) = self.in_sight();
        self.picked = self.picked.clamp(first, last);
        let lowest = self.lowest();
        self.follows = by > 0 && self.top == lowest;
        self.touched = true;
    }

    fn move_top(&mut self, by: isize) {
        let mut left = by.unsigned_abs();
        while left > 0 {
            if by > 0 {
                let rest = self.lines(self.top.0).len() - self.top.1;
                if left < rest {
                    self.top.1 += left;
                    break;
                }
                if self.top.0 + 1 >= self.shown.len() {
                    break;
                }
                left -= rest;
                self.top = (self.top.0 + 1, 0);
            } else if left <= self.top.1 {
                self.top.1 -= left;
                break;
            } else if self.top.0 == 0 {
                self.top.1 = 0;
                break;
            } else {
                left -= self.top.1 + 1;
                let n = self.lines(self.top.0 - 1).len();
                self.top = (self.top.0 - 1, n - 1);
            }
        }
        self.settle();
    }

    /// The first and the last step on the screen that begin on it, or else the one that fills it.
    fn in_sight(&mut self) -> (usize, usize) {
        let mut row = self.lines(self.top.0).len() - self.top.1;
        let mut last = self.top.0;
        while row < self.area.1 && last + 1 < self.shown.len() {
            last += 1;
            row += self.lines(last).len();
        }
        let first = if self.top.1 > 0 && last > self.top.0 { self.top.0 + 1 } else { self.top.0 };
        (first, last)
    }

    /// How many lines of the picked step are below the screen.
    fn below(&mut self) -> usize {
        let mut rows = 0;
        for at in self.top.0..=self.picked {
            rows += self.lines(at).len();
        }
        (rows - self.top.1).saturating_sub(self.area.1)
    }

    fn show_picked(&mut self) {
        let height = self.area.1;
        if self.picked < self.top.0
            || (self.picked == self.top.0 && self.top.1 > 0)
            || self.picked > self.top.0 + height
        {
            self.top = (self.picked, 0);
            // from far away it comes with a little of what was before it
            self.move_top(-((height / 4) as isize));
        } else {
            let (below, n) = (self.below(), self.lines(self.picked).len());
            if below > 0 {
                if n >= height {
                    self.top = (self.picked, 0);
                } else {
                    self.move_top(below as isize);
                }
            }
        }
        self.settle();
    }

    fn go(&mut self, at: usize) {
        self.touched = true;
        self.follows = false;
        if self.shown.is_empty() {
            return;
        }
        self.picked = at.min(self.shown.len() - 1);
        self.show_picked();
    }

    /// The next step or the one before. One that doesn't fit is gone through first.
    pub fn walk(&mut self, down: bool) {
        if self.raw.is_some() {
            return self.scroll(if down { 1 } else { -1 });
        }
        if self.shown.is_empty() {
            return;
        }
        let some = (self.area.1 / 3).max(1);
        let below = self.below();
        if down && below > 0 {
            self.move_top(below.min(some) as isize);
            self.touched = true;
        } else if !down && self.picked == self.top.0 && self.top.1 > 0 {
            self.move_top(-(self.top.1.min(some) as isize));
            self.follows = false;
        } else if down && self.picked + 1 >= self.shown.len() {
            self.follows = true;
        } else {
            self.go(if down { self.picked + 1 } else { self.picked.saturating_sub(1) });
        }
    }

    pub fn page(&mut self, by: isize) {
        self.scroll(by * self.area.1.saturating_sub(2).max(1) as isize);
    }

    pub fn end(&mut self, last: bool) {
        if let Some(raw) = &mut self.raw {
            raw.top = if last { raw.lines.len().saturating_sub(self.area.1) } else { 0 };
            return;
        }
        if self.shown.is_empty() {
            return;
        }
        if last {
            self.picked = self.shown.len() - 1;
            self.top = self.lowest();
        } else {
            (self.picked, self.top) = (0, (0, 0));
            self.touched = true;
        }
        self.follows = last;
    }

    /// Go to the next of a kind, or the one before. False when there is none.
    pub fn jump(&mut self, kind: Kind, down: bool) -> bool {
        self.jump_to(down, |s| is(s, kind))
    }

    /// The next step with the words that are looked for.
    pub fn next_found(&mut self, down: bool) -> bool {
        let words = self.words.to_lowercase();
        !words.is_empty() && self.jump_to(down, |s| has(s, &words))
    }

    fn jump_to(&mut self, down: bool, fits: impl Fn(&Step) -> bool) -> bool {
        let fits = |at: &usize| fits(&self.steps[self.shown[*at]]);
        let found = if down {
            (self.picked + 1..self.shown.len()).find(fits)
        } else {
            (0..self.picked.min(self.shown.len())).rev().find(fits)
        };
        if let Some(at) = found {
            self.go(at);
            // it stands at the top, so that what follows from it is on the screen
            self.top = (at, 0);
            self.settle();
        }
        found.is_some()
    }

    pub fn look_for(&mut self, words: String) -> bool {
        self.words = words;
        self.forget_all();
        let here = self.step().is_some_and(|s| has(s, &self.words.to_lowercase()));
        self.words.is_empty() || here || self.next_found(true) || self.next_found(false)
    }

    /// Open the picked step or close it. All of its texts are asked for.
    pub fn toggle(&mut self) {
        let Some(step) = self.step().cloned() else { return };
        let i = self.shown[self.picked];
        if !self.open.remove(&step.id) {
            self.open.insert(step.id.clone());
            self.ask(Ask::Full(step));
        }
        self.forget(i);
        self.touched = true;
        self.follows = false;
        if self.top.0 == self.picked {
            self.top.1 = 0;
        }
        self.show_picked();
    }

    pub fn ask_raw(&mut self) {
        if self.raw.take().is_none()
            && let Some(step) = self.step().cloned()
        {
            self.ask(Ask::Raw(step));
        }
    }

    /// Close what lies over the steps. False when nothing did.
    pub fn back(&mut self) -> bool {
        if self.raw.take().is_some() {
            return true;
        }
        if !self.words.is_empty() {
            self.words.clear();
            self.forget_all();
            return true;
        }
        false
    }

    #[must_use]
    pub fn is_raw(&self) -> bool {
        self.raw.is_some()
    }

    pub fn click(&mut self, row: usize) {
        if self.raw.is_some() || self.shown.is_empty() {
            return;
        }
        let mut left = row + self.top.1;
        for at in self.top.0..self.shown.len() {
            let n = self.lines(at).len();
            if left < n {
                self.picked = at;
                self.touched = true;
                self.follows = false;
                return;
            }
            left -= n;
        }
    }

    /// Which turn the picked step is in.
    #[must_use]
    pub fn turn(&self) -> usize {
        let at = self.shown.get(self.picked).copied().unwrap_or(0);
        self.turns.partition_point(|t| t.first <= at).saturating_sub(1)
    }

    /// Go to a turn.
    pub fn go_turn(&mut self, n: usize) {
        let Some(t) = self.turns.get(n) else { return };
        let at = self.shown.partition_point(|i| *i < t.first);
        self.go(at);
        self.top = (self.picked, 0);
        self.settle();
    }

    /// Where it is: the picked step, and how many there are.
    #[must_use]
    pub fn at(&self) -> (usize, usize) {
        (self.picked + 1, self.shown.len())
    }

    /// The rows on the screen: whether the step is picked, and what is in it.
    pub fn rows(&mut self) -> Vec<(bool, Arc<str>)> {
        let (width, height, column) = self.area;
        if let Some(raw) = &self.raw {
            let some = raw.lines.iter().skip(raw.top).take(height);
            return some
                .map(|l| (false, Text::of(Style::PLAIN, l).cut(width.saturating_sub(2)).line(column + 2, self.colour)))
                .collect();
        }
        let mut out = Vec::with_capacity(height);
        if self.shown.is_empty() {
            return out;
        }
        self.top.0 = self.top.0.min(self.shown.len() - 1);
        let (mut at, mut skip) = self.top;
        while out.len() < height && at < self.shown.len() {
            let lines = self.lines(at);
            for l in lines.iter().skip(skip).take(height - out.len()) {
                out.push((at == self.picked && !l.is_empty(), Arc::clone(l)));
            }
            (at, skip) = (at + 1, 0);
        }
        out
    }
}

fn places(text: &str, words: &str) -> Vec<std::ops::Range<usize>> {
    let low = text.to_lowercase();
    if low.len() != text.len() {
        return vec![]; // its places are others
    }
    low.match_indices(words).map(|(i, w)| i..i + w.len()).collect()
}

/// Whether a step has these words, which are in lower case, anywhere in what is kept of it.
fn has(step: &Step, words: &str) -> bool {
    format!("{:?}", step.what).to_lowercase().contains(words)
}

/// Records with a line for each value.
fn laid_out(records: &[String]) -> Vec<String> {
    let mut out = vec![];
    for (i, r) in records.iter().enumerate() {
        if i > 0 {
            out.push(String::new());
        }
        let text = ct_core::json::loads(r)
            .map_or_else(|_| r.clone(), |v| ct_core::json::dumps(&v, ct_core::json::Style::PLAIN.indented(2)));
        for line in text.lines() {
            // a long text is broken where it breaks its lines
            let parts = if line.len() > 200 { line.split("\\n").collect() } else { vec![line] };
            let far = line.len() - line.trim_start().len() + 2;
            for (n, p) in parts.into_iter().enumerate() {
                let mut rest = if n == 0 { p.to_owned() } else { " ".repeat(far) + p };
                while rest.chars().count() > 160 {
                    let at = rest.char_indices().nth(160).map_or(rest.len(), |(i, _)| i);
                    let more = rest.split_off(at);
                    out.push(rest);
                    rest = " ".repeat(far) + &more;
                }
                out.push(rest);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ct_trace::Body;

    fn step(id: usize, what: What) -> Step {
        let status = if id % 7 == 6 { Status::Failed } else { Status::Done };
        Step {
            id: id.to_string(),
            what,
            status,
            started: None,
            took: None,
            model: String::new(),
            from: vec![],
            aside: false,
        }
    }

    fn said(who: Who, text: &str) -> What {
        What::Said { who, text: Body::from(text), pictures: vec![] }
    }

    fn some(n: usize) -> Vec<Step> {
        let what = |i: usize| match i % 5 {
            0 => said(Who::Person, "please do this"),
            1 => What::Bookkeeping { kind: "mode".into() },
            _ => said(Who::Agent, &format!("the answer {i}\n\nin two parts")),
        };
        (0..n).map(|i| step(i, what(i))).collect()
    }

    fn page(n: usize) -> Page {
        let mut p = Page::new(1, Arc::default(), std::sync::mpsc::channel().0, "/home/ann", false.into());
        p.place(80, 12, 0, 0.0);
        p.take(Answer::Part(Part::All { steps: some(n), turns: vec![], totals: Totals::default() }));
        p
    }

    fn picked(p: &Page) -> &str {
        &p.step().unwrap().id
    }

    #[test]
    fn moving_and_jumping() {
        let mut p = page(50);
        assert_eq!((picked(&p), p.at()), ("0", (1, 40)));
        assert_eq!(p.rows().len(), 12);
        assert!(p.jump(Kind::Prompt, true) && picked(&p) == "5");
        assert!(p.jump(Kind::Failure, true) && picked(&p) == "13"); // 6 is bookkeeping, which isn't shown
        assert!(!p.jump(Kind::Edit, true) && picked(&p) == "13");
        p.end(true);
        assert!(p.follows && picked(&p) == "49" && p.rows().len() == 12);
        (0..200).for_each(|_| p.walk(false));
        assert_eq!((picked(&p), p.top), ("0", (0, 0)));
        (0..200).for_each(|_| p.walk(true));
        assert!(p.follows && picked(&p) == "49");
        p.scroll(-10_000);
        assert_eq!((picked(&p) == "49", p.top, p.follows), (false, (0, 0), false));
        assert!(p.look_for("answer 33".into()) && picked(&p) == "33");
        p.toggle_everything();
        assert_eq!((picked(&p), p.at().1), ("33", 50));
    }

    #[test]
    fn a_session_that_goes_on() {
        let mut p = page(20);
        p.end(true);
        let more = |from: usize, n: usize| {
            Answer::Part(Part::More { from, steps: some(n).split_off(from), turns: vec![], totals: Totals::default() })
        };
        p.take(more(18, 30));
        assert_eq!((picked(&p), p.at().1), ("29", 24));
        p.jump(Kind::Prompt, false);
        let before = (picked(&p).to_owned(), p.rows());
        p.take(more(29, 60));
        assert_eq!((picked(&p).to_owned(), p.rows()), before);
    }

    #[test]
    fn a_step_longer_than_the_screen_is_gone_through() {
        let mut p = Page::new(1, Arc::default(), std::sync::mpsc::channel().0, "", false.into());
        p.place(80, 10, 0, 0.0);
        let long: String = (0..60).map(|i| format!("- line {i}\n")).collect();
        let steps = vec![step(0, said(Who::Agent, &long)), step(1, said(Who::Agent, "done"))];
        p.take(Answer::Part(Part::All { steps, turns: vec![], totals: Totals::default() }));
        p.walk(true);
        assert_eq!(picked(&p), "0");
        let mut n = 1;
        while picked(&p) == "0" && n < 100 {
            p.walk(true);
            n += 1;
        }
        assert!(p.lines(0).len() < 10 || n > 5, "{n}");
        assert_eq!(picked(&p), "1");
    }
}
