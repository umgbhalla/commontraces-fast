//! One open session: its steps, which of them is picked, and what is on the screen.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::Instant;

use ct_trace::text::has;
use ct_trace::{Part, Picture, SessionInfo, Status, Step, Totals, Turn, What, Who};

use super::list::{Store, lasted};
use super::load::{Answer, Ask};
use super::notes::Notes;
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
    Marked,
}

/// Which steps are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Only {
    #[default]
    All,
    Said,
    Ran,
    Edited,
    Looked,
    Agents,
    Failed,
    Marked,
}

impl Only {
    #[must_use]
    pub fn of(key: char) -> Option<Only> {
        let all =
            [Only::All, Only::Said, Only::Ran, Only::Edited, Only::Looked, Only::Agents, Only::Failed, Only::Marked];
        all.get(key.to_digit(10)? as usize).copied()
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Only::All => "everything",
            Only::Said => "what was said",
            Only::Ran => "commands",
            Only::Edited => "edits",
            Only::Looked => "reads and searches",
            Only::Agents => "agents",
            Only::Failed => "failures",
            Only::Marked => "marked steps",
        }
    }

    fn has(self, step: &Step, notes: &Notes) -> bool {
        match self {
            Only::All => true,
            Only::Said => matches!(step.what, What::Said { .. } | What::Asked { .. }),
            Only::Ran => matches!(step.what, What::Ran { .. } | What::Tool { .. }),
            Only::Edited => is(step, Kind::Edit),
            Only::Looked => matches!(step.what, What::Read { .. } | What::Searched { .. } | What::Web { .. }),
            Only::Agents => is(step, Kind::Agent),
            Only::Failed => is(step, Kind::Failure),
            Only::Marked => notes.contains_key(&step.id),
        }
    }
}

/// What is to be picked when it is there.
#[derive(Clone, Debug)]
pub enum Sought {
    /// The step that started an agent or a run.
    Agent(String),
    Step(String),
}

fn is(step: &Step, kind: Kind) -> bool {
    match kind {
        Kind::Prompt => matches!(step.what, What::Said { who: Who::Person, .. }),
        Kind::Edit => matches!(step.what, What::Edited { .. }),
        Kind::Failure => step.status == Status::Failed,
        Kind::Agent => matches!(step.what, What::Agent { .. } | What::Workflow { .. }),
        // the page knows
        Kind::Marked => false,
    }
}

/// The languages of the code in a step, by the ends of their files' names.
fn languages(step: &Step) -> impl Iterator<Item = &str> {
    let (files, shell) = match &step.what {
        What::Edited { files, .. } => (files.as_slice(), None),
        What::Ran { .. } => (&[][..], Some("sh")),
        _ => (&[][..], None),
    };
    files.iter().map(|f| f.path.rsplit(['/', '.']).next().unwrap_or("")).chain(shell)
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
    /// The steps with code that has no colours yet: the first such line, and the texts it is about.
    waiting: HashMap<usize, (usize, Vec<u64>)>,
    /// The first and the last step on the screen, by their places in shown, and what was at the top then.
    sight: (usize, usize),
    was_at: (usize, usize),
    /// Which way the screen last moved.
    went_down: bool,
    /// Whether code on the screen has no colours yet.
    misses: bool,
    /// How many steps of each language were drawn to make it ready, and how far from the screen they were looked for.
    warmed: HashMap<String, usize>,
    warm_to: usize,
    /// Where the keys that go to a kind of step lead, from the picked one of so many.
    leads: ((usize, usize), Vec<usize>),
    /// Whether this slice of looking ahead has drawn anything: each does, so that it comes to an end.
    has_drawn: bool,
    /// The first line of each drawn step that has the words that are looked for.
    hits: HashMap<usize, usize>,
    /// The step whose line with the words is to be shown when all of it is there.
    reveal: Option<String>,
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
    sought: Option<Sought>,
    /// Many like steps in a row are one line: the first of them that is hidden, and where they end.
    folds: HashMap<usize, usize>,
    /// The runs that were unfolded, by the step that begins them.
    unfolded: HashSet<String>,
    /// How the source says a step stands, where the list knew more.
    own: HashMap<usize, (Status, Option<f64>)>,
    /// The last picked step's place in steps, for when none is shown.
    place: usize,
    /// The step that was picked when the words were looked for.
    searched_at: Option<String>,
    pub only: Only,
    /// Not a session but what one came to.
    pub is_review: bool,
    pub notes: Notes,
    /// The steps with the words in texts that aren't here.
    found: HashSet<String>,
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
            waiting: HashMap::new(),
            sight: (0, 0),
            was_at: (0, 0),
            went_down: true,
            misses: false,
            warmed: HashMap::new(),
            warm_to: 0,
            leads: ((usize::MAX, 0), vec![]),
            has_drawn: false,
            hits: HashMap::new(),
            reveal: None,
            area: (80, 20, 0),
            colour,
            home: home.into(),
            touched: false,
            everything: false,
            raw: None,
            words: String::new(),
            sought: None,
            folds: HashMap::new(),
            unfolded: HashSet::new(),
            own: HashMap::new(),
            place: 0,
            searched_at: None,
            only: Only::All,
            is_review: false,
            notes: Notes::new(),
            found: HashSet::new(),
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
                    if self.steps[i].from != step.from {
                        // it has gone on since it was asked for
                        if self.open.contains(&step.id) {
                            self.ask(Ask::Full(self.steps[i].clone()));
                        }
                        return None;
                    }
                    self.steps[i] = *step;
                    self.own.remove(&i);
                    self.forget(i);
                    self.clamp_top();
                    if self.reveal.is_some() && self.reveal == self.step().map(|s| s.id.clone()) {
                        self.show_hit(false);
                    }
                }
            }
            Answer::Raw(id, records) => {
                if self.step().is_some_and(|s| s.id == id) {
                    self.raw = Some(Raw { lines: laid_out(&records), top: 0 });
                }
            }
            Answer::Found { words, ids, all } => {
                if words == self.words.to_lowercase() {
                    let any = !ids.is_empty();
                    self.found = ids.into_iter().collect();
                    let stayed = self.searched_at.take().is_some_and(|at| self.step().is_some_and(|s| s.id == at));
                    let here = self.step().is_some_and(|s| self.has(s));
                    if stayed && any && !here {
                        let _ = self.next_found(true) || self.next_found(false);
                    }
                    if !any && !self.shown.iter().any(|i| self.has(&self.steps[*i])) {
                        return Some(self.why_none(all).into());
                    }
                }
            }
            Answer::Said(what) => return Some(what).filter(|w| !w.is_empty()),
            Answer::Failed(why) => self.state = State::Failed(why),
        }
        None
    }

    /// Why no step that is shown has the words.
    fn why_none(&self, all: bool) -> &'static str {
        if self.only != Only::All && self.steps.iter().any(|s| self.has(s)) {
            "only steps that aren't shown have these words: 0 shows all"
        } else if all {
            "nothing in this session has these words"
        } else {
            "nothing found, but not all of its long texts were searched"
        }
    }

    /// What is marked in it, as it was written.
    pub fn take_notes(&mut self, notes: Notes) {
        self.notes = notes;
        if self.follows {
            self.choose_shown();
            self.forget_all();
            self.last_in_sight();
        } else {
            let touched = self.touched;
            self.keep_picked(Page::choose_shown);
            self.touched = touched;
        }
    }

    fn part(&mut self, part: Part) {
        let picked = self.step().map(|s| s.id.clone());
        let from_end = self.shown.len() - self.picked.min(self.shown.len());
        let top = self.shown.get(self.top.0).map(|i| self.steps[*i].id.clone());
        match part {
            Part::End { steps, turns } => (self.steps, self.turns) = (steps, turns),
            Part::All { steps, turns, totals } => {
                (self.steps, self.turns, self.totals, self.state) = (steps, turns, totals, State::Ready);
                self.warm_to = 0;
                self.leads.0.1 = 0;
            }
            Part::More { from, steps, turns, totals } => {
                self.steps.truncate(from);
                self.steps.extend(steps);
                (self.turns, self.totals) = (turns, totals);
                self.drawn.retain(|i, _| *i < from);
                self.lines.retain(|i, _| *i < from);
                self.waiting.retain(|i, _| *i < from);
                self.hits.retain(|i, _| *i < from);
                self.own.retain(|i, _| *i < from);
                let (picked, top) = (self.place_of(self.picked), self.place_of(self.top.0));
                self.choose_shown();
                // what came again is cut again
                for s in self.steps.iter().skip(from).filter(|s| s.is_cut() && self.open.contains(&s.id)) {
                    self.ask(Ask::Full(s.clone()));
                }
                if self.follows {
                    self.last_in_sight();
                } else {
                    self.picked = self.at_or_after(picked);
                    self.top.0 = self.at_or_after(top).min(self.picked);
                    self.clamp_top();
                }
                return;
            }
        }
        self.forget_all();
        self.own.clear();
        self.choose_shown();
        if self.follows {
            self.last_in_sight();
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
            self.clamp_top();
        } else {
            // what the harness told the model comes before the first prompt, and is there to scroll up to
            let first = self.shown.iter().position(|i| render::is_prompt(&self.steps[*i])).unwrap_or(0);
            (self.picked, self.top) = (first, (first, usize::from(first > 0)));
            self.settle();
        }
        self.go_sought();
    }

    /// The place in steps of a shown one.
    fn place_of(&self, at: usize) -> usize {
        self.shown.get(at).copied().unwrap_or(self.place)
    }

    /// The first shown step from a place in steps on, or else the last one.
    fn at_or_after(&self, i: usize) -> usize {
        // a step in a fold is where the fold is
        let i = self.folds.iter().find(|(from, to)| (**from..**to).contains(&i)).map_or(i, |f| *f.0);
        self.shown.partition_point(|s| *s < i).min(self.shown.len().saturating_sub(1))
    }

    /// The first line on the screen is one of its step's, whatever has become of that.
    fn clamp_top(&mut self) {
        if self.shown.is_empty() {
            self.top = (0, 0);
            return;
        }
        self.top.0 = self.top.0.min(self.shown.len() - 1);
        self.top.1 = self.top.1.min(self.lines(self.top.0).len().saturating_sub(1));
        self.settle();
    }

    /// What the list knows of the agents: how they stand now, what they were asked, their model and time.
    pub fn learn(&mut self, store: &Store, now: f64) {
        let mut changed = vec![];
        for (i, step) in self.steps.iter_mut().enumerate() {
            let before = step.status;
            let is_agents = matches!(&step.what, What::Workflow { .. })
                || matches!(&step.what, What::Agent { verb, .. } if verb == "started");
            if !is_agents {
                continue;
            }
            let (own, own_took) = *self.own.entry(i).or_insert((step.status, step.took));
            let is_open = matches!(own, Status::Unknown | Status::Running);
            match &mut step.what {
                What::Agent { name, kind, task, model, sessions, .. } => {
                    let Some(s) = sessions.first().and_then(|id| store.get(id)) else { continue };
                    let was = (before, step.took, model.len(), name.len(), task.head.len());
                    // one that was killed is Unknown to the list, and no longer at work
                    step.status = if is_open { s.status } else { own };
                    // an agent's own time says more than how long its start took
                    if step.status != Status::Running {
                        step.took = lasted(s, now).filter(|t| *t > own_took.unwrap_or(0.0)).or(own_took);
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
                    step.status = match own {
                        _ if is_open && now.1 > 0 => Status::Running,
                        Status::Running if self.info.status != Status::Running => Status::Unknown,
                        own => own,
                    };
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

    /// Go to a step, now or when it is read.
    pub fn seek(&mut self, what: Sought) {
        self.sought = Some(what);
        self.go_sought();
    }

    fn go_sought(&mut self) {
        let Some(sought) = &self.sought else { return };
        let is_it = |s: &Step| match (sought, &s.what) {
            (Sought::Step(id), _) => s.id == *id,
            (Sought::Agent(id), What::Agent { verb, sessions, .. }) => verb == "started" && sessions.contains(id),
            (Sought::Agent(id), What::Workflow { run, .. }) => run == id,
            _ => false,
        };
        if let Some(at) = self.steps.iter().position(is_it) {
            self.sought = None;
            if !self.shown.contains(&at) || self.folds.contains_key(&at) {
                self.only = Only::All;
                self.everything |= is_quiet(&self.steps[at]);
                self.unfold(at);
            }
            self.go(self.at_or_after(at));
            self.top = (self.picked, 0);
            self.settle();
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
        let fits = |s: &Step| (self.everything || !is_quiet(s)) && self.only.has(s, &self.notes);
        self.shown = all.filter(|(_, s)| fits(s)).map(|(i, _)| i).collect();
        for i in std::mem::take(&mut self.folds).into_keys() {
            self.forget(i);
        }
        if self.only == Only::All && self.words.is_empty() && !self.is_review {
            self.fold();
        }
    }

    /// Make one line of many like steps in a row. The first few of them stay.
    fn fold(&mut self) {
        const STAY: usize = 3;
        const MANY: usize = 9;
        let mut out = Vec::with_capacity(self.shown.len());
        let mut at = 0;
        while at < self.shown.len() {
            let sort = self.sort(self.shown[at]);
            let mut end = at + 1;
            while sort.is_some() && end < self.shown.len() && self.sort(self.shown[end]) == sort {
                end += 1;
            }
            // what is being done now is seen
            let is_now = end == self.shown.len() && self.info.status == Status::Running;
            if end - at < MANY || is_now || self.unfolded.contains(&self.steps[self.shown[at]].id) {
                out.extend_from_slice(&self.shown[at..end]);
            } else {
                let first = self.shown[at + STAY];
                out.extend_from_slice(&self.shown[at..=at + STAY]);
                self.folds.insert(first, self.shown[end - 1] + 1);
            }
            at = end;
        }
        self.shown = out;
        for i in self.folds.keys().copied().collect::<Vec<_>>() {
            self.forget(i);
        }
    }

    /// What a step has in common with others that it can be folded with. None for one that has to be seen.
    fn sort(&self, i: usize) -> Option<&str> {
        let s = &self.steps[i];
        if s.status == Status::Failed || self.open.contains(&s.id) || self.notes.contains_key(&s.id) {
            return None;
        }
        match &s.what {
            What::Tool { server, name, pictures, .. } if pictures.is_empty() => {
                Some(if server.is_empty() { name } else { server })
            }
            What::Read { pictures, .. } if pictures.is_empty() => Some("\0looked"),
            What::Searched { .. } => Some("\0looked"),
            What::Web { .. } => Some("\0web"),
            What::Context { .. } => Some("\0context"),
            _ => None,
        }
    }

    /// Show all of the run that a step is in.
    fn unfold(&mut self, i: usize) {
        let run = self.folds.iter().find(|(from, to)| (**from..**to).contains(&i)).map(|f| *f.0);
        if let Some(from) = run {
            // the step that begins the run is a few before the fold
            let at = self.shown.partition_point(|s| *s < from);
            let first = at.saturating_sub(3);
            self.unfolded.insert(self.steps[self.shown[first]].id.clone());
        }
        self.choose_shown();
        self.forget_all();
    }

    /// Unfold the picked line. False when it is a step.
    pub fn open_fold(&mut self) -> bool {
        let Some(&i) = self.shown.get(self.picked).filter(|i| self.folds.contains_key(i)) else { return false };
        self.unfold(i);
        self.top.0 = self.top.0.min(self.picked);
        self.go(self.at_or_after(i));
        true
    }

    /// The line that stands for the steps from one place to another.
    fn fold_line(&self, from: usize, to: usize, width: usize) -> Line {
        let mut counts: Vec<(&str, usize)> = vec![];
        let hidden = self.steps[from..to].iter().filter(|s| self.everything || !is_quiet(s));
        for s in hidden {
            let name = match &s.what {
                What::Tool { name, .. } => name,
                What::Read { .. } => "read",
                What::Searched { .. } => "searched",
                What::Web { .. } => "web",
                What::Context { kind, .. } => kind,
                _ => "",
            };
            match counts.iter_mut().find(|c| c.0 == name) {
                Some(c) => c.1 += 1,
                None => counts.push((name, 1)),
            }
        }
        let n: usize = counts.iter().map(|c| c.1).sum();
        counts.sort_by_key(|c| std::cmp::Reverse(c.1));
        let names: Vec<String> = counts
            .iter()
            .map(|c| if c.1 == 1 { c.0.into() } else { format!("{} {}", render::commas(c.1 as u64), c.0) })
            .collect();
        let mut t = Text::of(Style::DIM, "            … ");
        t.add(Style::PLAIN, &format!("{} more like these", render::commas(n as u64)));
        t.add(Style::DIM, "  ").add(Style::DIM, &names.join(", "));
        t.cut(width).into()
    }

    /// Change what is shown, and stay as near as can be.
    fn keep_picked(&mut self, change: impl FnOnce(&mut Page)) {
        self.place = self.place_of(self.picked);
        // it stays on the row of the screen where it is
        let row = if self.shown.is_empty() { 0 } else { self.row() };
        change(self);
        self.forget_all();
        self.top = (0, 0);
        self.go(self.at_or_after(self.place));
        if !self.shown.is_empty() {
            self.top = (self.picked, 0);
            self.move_top(-(row as isize));
        }
    }

    /// The row of the screen that the picked step begins on.
    fn row(&mut self) -> usize {
        let before: usize = (self.top.0..self.picked).map(|at| self.lines(at).len()).sum();
        before.saturating_sub(self.top.1).min(self.area.1.saturating_sub(1))
    }

    /// Show only some of the steps.
    pub fn show_only(&mut self, only: Only) {
        self.raw = None;
        self.keep_picked(|p| {
            p.only = only;
            p.choose_shown();
        });
    }

    /// The steps that a review is about.
    #[must_use]
    pub fn for_review(&self) -> (Vec<Step>, Vec<String>) {
        let steps = self.steps.iter().filter(|s| super::review::matters(s) && !s.aside);
        let starts = self.turns.iter().map(|t| self.steps.get(t.first).map(|s| s.id.clone()).unwrap_or_default());
        (steps.cloned().collect(), starts.collect())
    }

    /// Show what says nothing too, or not any more.
    pub fn toggle_everything(&mut self) {
        self.keep_picked(|p| {
            p.everything = !p.everything;
            p.choose_shown();
        });
    }

    #[must_use]
    pub fn step(&self) -> Option<&Step> {
        self.shown.get(self.picked).map(|i| &self.steps[*i])
    }

    /// Lay it out for a place on the screen.
    pub fn place(&mut self, width: usize, height: usize, column: usize, now: f64) {
        let before = self.area;
        self.area = (width, height, column);
        if (width, column) != (before.0, before.2) {
            self.forget_all();
            self.clamp_top();
        }
        if now - self.now >= 1.0 {
            self.now = now;
            let steps = &self.steps;
            let at_work = self.drawn.keys().filter(|i| steps.get(**i).is_some_and(|s| s.status == Status::Running));
            at_work.copied().collect::<Vec<_>>().into_iter().for_each(|i| self.forget(i));
        }
        if self.lines.len() > 4000 {
            self.forget_all();
        }
        if self.area != before && !self.shown.is_empty() {
            if self.follows {
                self.last_in_sight();
            } else {
                self.show_picked();
            }
        }
    }

    fn forget_all(&mut self) {
        self.drawn.clear();
        self.lines.clear();
        self.waiting.clear();
        self.hits.clear();
    }

    /// Draw a step again. Whether there is an empty line after it may change too.
    fn forget(&mut self, i: usize) {
        self.drawn.remove(&i);
        self.lines.remove(&i);
        self.hits.remove(&i);
        self.waiting.remove(&i);
        if let Some(next) = self.shown.get(self.shown.partition_point(|s| *s <= i)) {
            self.lines.remove(next);
        }
    }

    pub fn set_colours(&mut self, colour: Colours) {
        self.colour = colour;
        self.forget_all();
    }

    /// Whether code on the screen has no colours yet.
    #[must_use]
    pub fn misses(&self) -> bool {
        self.misses
    }

    /// These texts have colours now. True when that changes what is on the screen.
    pub fn coloured(&mut self, keys: &[u64]) -> bool {
        let is_theirs = |w: &(&usize, &(usize, Vec<u64>))| w.1.1.iter().any(|k| keys.contains(k));
        let theirs: Vec<usize> = self.waiting.iter().filter(is_theirs).map(|w| *w.0).collect();
        let (first, last) = self.sight;
        let mut seen = false;
        for i in theirs {
            let at = self.shown.partition_point(|s| *s < i);
            seen |= (first..=last).contains(&at) && self.shown.get(at) == Some(&i);
            self.forget(i);
        }
        seen
    }

    /// Draw what may be on the screen next, so that it is there with its colours. True when the time was too short
    /// for all of it.
    pub fn look_ahead(&mut self, until: Instant) -> bool {
        self.has_drawn = false;
        render::code::ahead(|| self.draw_ahead(until))
    }

    fn draw_ahead(&mut self, until: Instant) -> bool {
        /// How far to look for something, in steps.
        const FAR: usize = 3000;
        if self.raw.is_some() || self.shown.is_empty() {
            return false;
        }
        let n = self.shown.len();
        let (first, last) = (self.sight.0.min(n - 1), self.sight.1.min(n - 1));
        // two screens the way it last went, then two the other way
        for down in [self.went_down, !self.went_down] {
            let from = if down { last + 1 } else { first };
            if !self.draw_from(from, down, 2, until) {
                return true;
            }
        }
        if self.leads.0 != (self.picked, n) {
            let mut leads = vec![];
            for kind in [Kind::Edit, Kind::Failure, Kind::Prompt] {
                let fits = |at: &usize| is(&self.steps[self.shown[*at]], kind);
                leads.extend((self.picked + 1..n.min(self.picked + FAR)).find(fits));
                leads.extend((self.picked.saturating_sub(FAR)..self.picked.min(n)).rev().find(fits));
            }
            self.leads = ((self.picked, n), leads);
        }
        for at in self.leads.1.clone() {
            if !self.draw_from(at, true, 1, until) {
                return true;
            }
        }
        // the first lines of a language take long, so some of each are done before they are needed
        while self.warm_to < FAR.min(n) {
            let d = self.warm_to;
            for at in [first.checked_sub(d + 1), Some(last + d + 1).filter(|at| *at < n)].into_iter().flatten() {
                let i = self.shown[at];
                let new = languages(&self.steps[i]).filter(|l| self.warmed.get(*l).is_none_or(|n| *n < 4));
                let new: Vec<String> = new.map(str::to_owned).collect();
                if new.is_empty() {
                    continue;
                }
                if !self.drawn.contains_key(&i) {
                    if !self.has_time(until) {
                        return true;
                    }
                    self.drawn(i);
                }
                new.into_iter().for_each(|l| *self.warmed.entry(l).or_default() += 1);
            }
            self.warm_to += 1;
        }
        false
    }

    fn has_time(&mut self, until: Instant) -> bool {
        !std::mem::replace(&mut self.has_drawn, true) || Instant::now() < until
    }

    /// Draw so many screens from a step on, or up from the one before it. False when there was no time for all.
    fn draw_from(&mut self, from: usize, down: bool, screens: usize, until: Instant) -> bool {
        let (mut at, mut left) = (from, (screens * self.area.1) as isize);
        while left > 0 && if down { at < self.shown.len() } else { at > 0 } {
            at -= usize::from(!down);
            if !self.lines.contains_key(&self.shown[at]) && !self.has_time(until) {
                return false;
            }
            left -= self.lines(at).len() as isize;
            at += usize::from(down);
        }
        true
    }

    fn drawn(&mut self, i: usize) -> Rc<Vec<Arc<str>>> {
        if let Some(l) = self.drawn.get(&i) {
            return Rc::clone(l);
        }
        let (width, _, column) = self.area;
        if let Some(to) = self.folds.get(&i) {
            let line = self.fold_line(i, *to, width.saturating_sub(2)).text.line(column + 2, self.colour);
            let out = Rc::new(vec![line]);
            self.drawn.insert(i, Rc::clone(&out));
            return out;
        }
        let step = &self.steps[i];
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
        let mut drawn = drawn;
        if let Some(note) = self.notes.get(&step.id) {
            drawn.extend(note_lines(note, look.width));
        }
        let missed = render::code::missed();
        if let Some(first) = drawn.iter().position(|l| l.waits) {
            self.waiting.insert(i, (first, missed));
        }
        let words = self.words.to_lowercase();
        let mut hit = None;
        let line = |(n, mut l): (usize, Line)| {
            if !words.is_empty() {
                let at = places(l.text.as_str(), &words);
                hit = hit.or((!at.is_empty()).then_some(n));
                l.text.mark(&at);
            }
            l.text.line(column + 2, self.colour)
        };
        let out: Rc<Vec<_>> = Rc::new(drawn.into_iter().enumerate().map(line).collect());
        self.hits.extend(hit.map(|n| (i, n)));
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
            self.last_in_sight();
        } else {
            (self.picked, self.top) = (0, (0, 0));
            self.touched = true;
        }
        self.follows = last;
    }

    /// Show the last steps, whatever lies over them.
    fn last_in_sight(&mut self) {
        if !self.shown.is_empty() {
            self.picked = self.shown.len() - 1;
            self.top = self.lowest();
        }
    }

    /// Go to the next of a kind, or the one before. False when there is none.
    pub fn jump(&mut self, kind: Kind, down: bool) -> bool {
        if kind == Kind::Marked {
            return self.jump_to(down, |p, s| p.notes.contains_key(&s.id));
        }
        self.jump_to(down, |_, s| is(s, kind))
    }

    /// Show the line of the picked step with the words. A closed step that has them further down is opened.
    fn show_hit(&mut self, may_open: bool) {
        let Some(&i) = self.shown.get(self.picked) else { return };
        let all = self.lines(self.picked).len();
        let Some(&hit) = self.hits.get(&i) else {
            if may_open && !self.open.contains(&self.steps[i].id) {
                self.reveal = Some(self.steps[i].id.clone());
                self.open.insert(self.steps[i].id.clone());
                self.ask(Ask::Full(self.steps[i].clone()));
                self.forget(i);
                self.show_hit(false);
            }
            return;
        };
        self.reveal = None;
        // the empty line above it counts too
        let line = hit + all - self.drawn(i).len();
        let above = self.area.1 / 3;
        self.top = (self.picked, line.saturating_sub(above));
        self.settle();
    }

    /// Whether a step has the words that are looked for, in what is here of it or in what isn't.
    fn has(&self, step: &Step) -> bool {
        let words = self.words.to_lowercase();
        let noted = self.notes.get(&step.id).is_some_and(|n| has(n, &words));
        noted || self.found.contains(&step.id) || step.any_text(&mut |t| has(t, &words))
    }

    /// The next step with the words that are looked for.
    pub fn next_found(&mut self, down: bool) -> bool {
        let there = !self.words.is_empty() && self.jump_to(down, Page::has);
        if there {
            self.show_hit(true);
        }
        there
    }

    fn jump_to(&mut self, down: bool, fits: impl Fn(&Page, &Step) -> bool) -> bool {
        let fits = |at: &usize| fits(self, &self.steps[self.shown[*at]]);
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

    /// What comes back is a line for the person.
    pub fn look_for(&mut self, words: String) -> Option<&'static str> {
        self.words = words;
        self.found.clear();
        // nothing is folded while there are words
        self.keep_picked(Page::choose_shown);
        if self.words.is_empty() {
            return None;
        }
        // texts that are cut here are looked through where all of them is
        let cut: Vec<Step> = self.steps.iter().filter(|s| s.is_cut() && !self.has(s)).cloned().collect();
        let asked = !cut.is_empty();
        if asked {
            self.ask(Ask::Find(self.words.to_lowercase(), cut));
        }
        let here = self.step().is_some_and(|s| self.has(s));
        if here {
            self.show_hit(true);
        }
        if here || self.next_found(true) || self.next_found(false) {
            return None;
        }
        self.searched_at = self.step().map(|s| s.id.clone());
        Some(if asked { "looking in the long texts" } else { self.why_none(true) })
    }

    /// What is written on the picked step.
    #[must_use]
    pub fn note(&self) -> String {
        self.step().and_then(|s| self.notes.get(&s.id)).cloned().unwrap_or_default()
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
            self.keep_picked(Page::choose_shown);
            return true;
        }
        false
    }

    #[must_use]
    pub fn is_raw(&self) -> bool {
        self.raw.is_some()
    }

    /// Pick the step on a row of the screen. False when there is none.
    pub fn click(&mut self, row: usize) -> bool {
        if self.raw.is_some() || self.shown.is_empty() {
            return false;
        }
        let mut left = row + self.top.1;
        for at in self.top.0..self.shown.len() {
            let n = self.lines(at).len();
            if left < n {
                self.picked = at;
                self.touched = true;
                self.follows = false;
                return true;
            }
            left -= n;
        }
        false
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
        self.misses = false;
        if self.shown.is_empty() {
            return out;
        }
        self.top.0 = self.top.0.min(self.shown.len() - 1);
        let (mut at, mut skip) = self.top;
        let mut wanted = vec![];
        while out.len() < height && at < self.shown.len() {
            let lines = self.lines(at);
            let i = self.shown[at];
            if let Some((first, keys)) = self.waiting.get(&i) {
                // the empty line above it counts too
                let first = first + lines.len() - self.drawn.get(&i).map_or(lines.len(), |d| d.len());
                self.misses |= (skip..skip + height - out.len()).contains(&first) || first < skip;
                wanted.extend_from_slice(keys);
            }
            for l in lines.iter().skip(skip).take(height - out.len()) {
                out.push((at == self.picked && !l.is_empty(), Arc::clone(l)));
            }
            (at, skip) = (at + 1, 0);
        }
        self.sight = (self.top.0, at.saturating_sub(1));
        if self.top != self.was_at {
            self.went_down = self.top > self.was_at;
            self.was_at = self.top;
            render::code::want(&wanted);
        } else if !wanted.is_empty() {
            render::code::want(&wanted);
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

/// A mark, and what is written on it.
fn note_lines(note: &str, width: usize) -> Vec<Line> {
    const INDENT: usize = 12;
    let note = if note.is_empty() { "marked" } else { note };
    let rows = Text::of(Style::ACCENT, note).split(width.saturating_sub(INDENT + 2).max(1));
    let line = |(i, r): (usize, &Text)| {
        let mut t = Text::of(Style::ACCENT.and(Style::BOLD), if i == 0 { "          * " } else { "            " });
        t.append(r);
        Line::from(t.cut(width))
    };
    rows.iter().enumerate().map(line).collect()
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
        assert!(p.look_for("answer 33".into()).is_none() && picked(&p) == "33");
        p.toggle_everything();
        assert_eq!((picked(&p), p.at().1), ("33", 50));
    }

    #[test]
    fn only_some_steps_marks_and_words_that_are_elsewhere() {
        let mut p = page(50);
        p.jump(Kind::Failure, true);
        p.show_only(Only::Failed);
        assert!((0..9).all(|_| p.step().is_some_and(|s| s.status == Status::Failed) || p.jump(Kind::Failure, true)));
        p.take_notes(Notes::from([("20".into(), "why this?".into())]));
        p.show_only(Only::Marked);
        assert_eq!((picked(&p), p.at().1, p.note()), ("20", 1, "why this?".into()));
        assert!(p.rows().iter().any(|r| r.1.contains("why this?")));
        p.show_only(Only::All);
        p.end(false);
        assert!(p.jump(Kind::Marked, true) && picked(&p) == "20");
        assert!(p.look_for("why THIS".into()).is_none() && picked(&p) == "20");
        assert!(p.look_for("nowhere to be seen".into()).is_some());
        p.take(Answer::Found { words: "nowhere to be seen".into(), ids: vec!["33".into()], all: true });
        assert_eq!(picked(&p), "33");
        p.show_only(Only::Marked);
        p.seek(Sought::Step("7".into()));
        assert_eq!((picked(&p), p.only), ("7", Only::All));
    }

    #[test]
    fn many_like_steps_are_one_line() {
        let tool = |i: usize| What::Tool {
            server: "maps".into(),
            name: if i.is_multiple_of(2) { "find".into() } else { "fetch".into() },
            input: "{}".into(),
            output: "".into(),
            pictures: vec![],
        };
        let mut steps: Vec<_> = (0..20).map(|i| Step { status: Status::Done, ..step(i, tool(i)) }).collect();
        steps.push(step(20, said(Who::Agent, "done")));
        let mut p = page(1);
        p.take(Answer::Part(Part::All { steps, turns: vec![], totals: Totals::default() }));
        assert_eq!(p.at().1, 5);
        p.end(true);
        p.walk(false);
        assert!(p.rows().iter().any(|r| r.1.contains("17 more like these")), "{:?}", p.rows());
        p.seek(Sought::Step("9".into()));
        assert_eq!((picked(&p), p.at().1), ("9", 21));
        let mut q = page(1);
        q.take(Answer::Part(Part::All { steps: p.steps.clone(), turns: vec![], totals: Totals::default() }));
        (0..3).for_each(|_| q.walk(true));
        assert!(q.open_fold() && q.at() == (4, 21) && !q.open_fold());
    }

    #[test]
    fn it_stays_at_the_end_and_on_the_screen_when_the_size_changes() {
        let on_screen = |p: &mut Page| p.rows().iter().any(|r| r.0);
        let mut p = page(50);
        p.end(true);
        for (w, h) in [(40, 12), (90, 5), (60, 30)] {
            p.place(w, h, 30, 0.0);
            let lowest = p.lowest();
            assert!(on_screen(&mut p) && p.top == lowest, "{w} {h}");
        }
        p.jump(Kind::Prompt, false);
        for (w, h) in [(40, 12), (90, 5), (60, 30), (20, 3)] {
            p.place(w, h, 0, 0.0);
            assert!(on_screen(&mut p), "{w} {h}");
        }
        // with no step that fits, the place is kept
        let at = picked(&p).to_owned();
        p.show_only(Only::Marked);
        assert!(p.step().is_none());
        p.show_only(Only::All);
        assert_eq!(picked(&p), at);
    }

    #[test]
    fn looking_ahead_comes_to_an_end_and_moves_nothing() {
        let mut p = page(400);
        p.end(true);
        let before = (p.top, p.picked, p.rows());
        let cached = p.lines.len();
        // even with no time at all
        let slices = (0..5000).take_while(|_| p.look_ahead(Instant::now())).count();
        assert!(slices < 4999 && p.lines.len() > cached, "{slices}");
        assert!(before == (p.top, p.picked, p.rows()) && !p.look_ahead(Instant::now()));
        // the page before is there already
        let cached = p.lines.len();
        p.page(-1);
        p.rows();
        assert_eq!(p.lines.len(), cached);
    }

    #[test]
    fn an_open_step_that_comes_again() {
        let long: String = (0..90).map(|i| format!("line {i}\n")).collect();
        let ran = |text: &str| What::Ran {
            command: "x".into(),
            folder: String::new(),
            about: String::new(),
            exit: None,
            output: Body::new(text, 200),
            errors: Body::default(),
            background: false,
        };
        let (to, asked) = std::sync::mpsc::channel();
        let mut p = Page::new(1, Arc::default(), to, "", false.into());
        p.place(80, 10, 0, 0.0);
        let line = |at| vec![ct_trace::Source::Line { at, len: 1 }];
        let one = Step { from: line(1), status: Status::Running, ..step(0, ran(&long)) };
        let all = |s: &Step| Part::All { steps: vec![s.clone()], turns: vec![], totals: Totals::default() };
        p.take(Answer::Part(all(&one)));
        p.toggle();
        let full = Step { what: ran(&long.repeat(3)), ..one.clone() };
        p.take(Answer::Full(full.clone().into()));
        p.scroll(1000);
        p.follows = false;
        // it comes again, cut, with its end
        let done = Step { from: line(2), status: Status::Done, ..one };
        p.take(Answer::Part(Part::More { from: 0, steps: vec![done], turns: vec![], totals: Totals::default() }));
        assert!(!p.rows().is_empty());
        assert_eq!(asked.try_iter().filter(|a| matches!(a, Ask::Full(_))).count(), 2);
        // and an answer about the one before doesn't take its place
        p.take(Answer::Full(full.into()));
        assert_eq!(p.steps[0].status, Status::Done);
    }

    #[test]
    fn words_in_a_closed_step_open_it() {
        let mut p = page(4);
        let text: String = (0..40).map(|i| format!("line {i}\n")).collect();
        let what = What::Read { paths: vec!["a".into()], lines: None, text: text.as_str().into(), pictures: vec![] };
        let mut steps = some(4);
        steps.push(step(4, what));
        p.take(Answer::Part(Part::All { steps, turns: vec![], totals: Totals::default() }));
        assert!(p.look_for("line 33".into()).is_none() && picked(&p) == "4");
        assert!(p.rows().iter().any(|r| r.1.contains("33")), "{:?}", p.rows());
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
