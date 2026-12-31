//! The list of sessions: all that a person started, or the ones that one session started.

use std::collections::HashMap;
use std::sync::Arc;

use ct_trace::{AgentInfo, Harness, SessionInfo, Status};

use super::render::{Line, tokens, took};
use crate::sources::age;
use crate::viewer::text::{Style, Text};

/// Every session that is known.
#[derive(Default)]
pub struct Store {
    by_harness: HashMap<Harness, Vec<Arc<SessionInfo>>>,
    by_id: HashMap<String, Arc<SessionInfo>>,
    /// The sessions that each one started, the first one first.
    children: HashMap<String, Vec<Arc<SessionInfo>>>,
    /// The ones a person started, the newest first.
    main: Vec<Arc<SessionInfo>>,
    /// How many marks each session has.
    marks: HashMap<String, usize>,
    /// Goes up with every change.
    pub version: u64,
}

impl Store {
    pub fn put(&mut self, harness: Harness, sessions: Vec<SessionInfo>) {
        self.by_harness.insert(harness, sessions.into_iter().map(Arc::new).collect());
        let all = || self.by_harness.values().flatten();
        self.by_id = all().map(|s| (s.id.clone(), Arc::clone(s))).collect();
        self.children.clear();
        self.main.clear();
        for s in self.by_harness.values().flatten() {
            // one whose parent is gone is still to be found
            match s.parent.as_ref().filter(|p| self.by_id.contains_key(*p)) {
                Some(p) => self.children.entry(p.clone()).or_default().push(Arc::clone(s)),
                None if s.agent.is_none() => self.main.push(Arc::clone(s)),
                None => {}
            }
        }
        self.main.sort_by(|a, b| b.updated.total_cmp(&a.updated));
        for c in self.children.values_mut() {
            c.sort_by(|a, b| a.started.unwrap_or(a.updated).total_cmp(&b.started.unwrap_or(b.updated)));
        }
        self.version += 1;
    }

    pub fn marks(&mut self, marks: HashMap<String, usize>) {
        self.marks = marks;
        self.version += 1;
    }

    pub fn mark(&mut self, id: &str, marks: usize) {
        if self.marks.get(id).copied().unwrap_or(0) != marks {
            self.marks.insert(id.to_owned(), marks);
            self.version += 1;
        }
    }

    fn is_marked(&self, id: &str) -> bool {
        self.marks.get(id).is_some_and(|n| *n > 0)
    }

    #[must_use]
    pub fn has(&self, harness: &str) -> bool {
        self.by_harness.iter().any(|(h, all)| h.name() == harness && !all.is_empty())
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Arc<SessionInfo>> {
        self.by_id.get(id)
    }

    #[must_use]
    pub fn children(&self, id: &str) -> &[Arc<SessionInfo>] {
        self.children.get(id).map_or(&[], Vec::as_slice)
    }

    #[must_use]
    pub fn count(&self) -> (usize, usize) {
        (self.main.len(), self.by_id.len() - self.main.len())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Scope {
    /// What a person started.
    #[default]
    Main,
    /// Everything, by itself.
    All,
    /// What a session started, all of it or only one run.
    Of(String, Option<String>),
    /// These ones.
    These(Vec<String>),
}

impl Scope {
    /// Whether it is about the agents of one session, which are shown by run and phase.
    fn is_agents(&self) -> bool {
        matches!(self, Scope::Of(..) | Scope::These(_))
    }
}

/// A row of the list: a session by its place in shown, or a heading over the ones that follow.
enum Row {
    Session(usize),
    Heading(String),
}

#[derive(Default)]
pub struct List {
    pub scope: Scope,
    pub filter: String,
    pub shown: Vec<Arc<SessionInfo>>,
    pub picked: usize,
    /// The names of the workflow runs, where they are known.
    pub runs: HashMap<String, String>,
    rows: Vec<Row>,
    top: usize,
    height: usize,
    /// What shown was made of.
    made: Option<(u64, String, Scope)>,
}

pub fn title(s: &SessionInfo) -> &str {
    let agent = s.agent.as_ref().map(|a| if a.name.is_empty() { a.task.as_str() } else { a.name.as_str() });
    agent.filter(|a| !a.is_empty()).unwrap_or(&s.title)
}

fn fits(s: &SessionInfo, marked: bool, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let harness = s.harness.map_or("", Harness::name);
    let state = match s.status {
        Status::Running => "running",
        Status::Failed => "failed",
        _ => "",
    };
    let agent = s.agent.as_ref().map(|a| [a.name.as_str(), &a.kind, &a.phase]).unwrap_or_default();
    let archived = if s.archived { "archived" } else { "" };
    let marked = if marked { "marked" } else { "" };
    let mut all = String::new();
    for part in
        [harness, state, archived, marked, &s.title, &s.folder, &s.branch, &s.model, &s.id].into_iter().chain(agent)
    {
        all += part;
        all.push('\n');
    }
    let all = all.to_lowercase();
    words.iter().all(|w| all.contains(w))
}

impl List {
    #[must_use]
    pub fn of(scope: Scope) -> List {
        List { scope, ..List::default() }
    }

    pub fn refresh(&mut self, store: &Store) {
        let now = (store.version, self.filter.clone(), self.scope.clone());
        if self.made.as_ref() == Some(&now) {
            return;
        }
        let picked = self.shown.get(self.picked).map(|s| s.id.clone());
        let typed = self.made.as_ref().is_some_and(|m| m.1 != self.filter);
        let words: Vec<String> = self.filter.to_lowercase().split_whitespace().map(str::to_owned).collect();
        let mut everything;
        let all = match &self.scope {
            Scope::Main => &store.main,
            Scope::All => {
                everything = store.by_id.values().cloned().collect::<Vec<_>>();
                everything.sort_by(|a, b| b.updated.total_cmp(&a.updated));
                &everything
            }
            Scope::Of(id, run) => {
                everything = store.children(id).to_vec();
                everything.retain(|s| run.is_none() || s.agent.as_ref().is_some_and(|a| a.run == *run));
                by_phase(&mut everything);
                &everything
            }
            Scope::These(ids) => {
                everything = ids.iter().filter_map(|id| store.get(id)).cloned().collect();
                &everything
            }
        };
        self.shown = all.iter().filter(|s| fits(s, store.is_marked(&s.id), &words)).cloned().collect();
        // at the top it stays at the top, and elsewhere on the same session
        let stay = picked.filter(|_| self.picked > 0 && !typed);
        self.picked = stay.and_then(|id| self.shown.iter().position(|s| s.id == id)).unwrap_or(0);
        self.made = Some(now);
        self.rows = vec![];
        let mut last = None;
        for (i, s) in self.shown.iter().enumerate() {
            if self.scope.is_agents() {
                let (run, phase) = s.agent.as_ref().map_or((None, ""), |a| (a.run.as_ref(), &*a.phase));
                if last.is_some_and(|l| l != (run, phase)) || (last.is_none() && run.is_some()) {
                    let name = run.map_or("started by itself", |r| self.runs.get(r).unwrap_or(r));
                    let phase = if phase.is_empty() { String::new() } else { format!("  {phase}") };
                    self.rows.push(Row::Heading(format!("{name}{phase}")));
                }
                last = Some((run, phase));
            }
            self.rows.push(Row::Session(i));
        }
    }

    #[must_use]
    pub fn session(&self) -> Option<&Arc<SessionInfo>> {
        self.shown.get(self.picked)
    }

    pub fn step(&mut self, by: isize) {
        self.picked = self.picked.saturating_add_signed(by).min(self.shown.len().saturating_sub(1));
    }

    pub fn page(&mut self, by: isize) {
        self.step(by * self.height.saturating_sub(1).max(1) as isize);
    }

    pub fn click(&mut self, row: usize) -> bool {
        let at = self.rows.get(self.top + row);
        if let Some(Row::Session(i)) = at {
            self.picked = *i;
        }
        matches!(at, Some(Row::Session(_)))
    }

    pub fn rows(&mut self, store: &Store, home: &str, now: f64, width: usize, height: usize) -> Vec<Line> {
        self.height = height;
        let at = self.rows.iter().position(|r| matches!(r, Row::Session(i) if *i == self.picked)).unwrap_or(0);
        // the heading over the first one comes with it
        let above = at.saturating_sub(usize::from(at > 0 && matches!(self.rows[at - 1], Row::Heading(_))));
        self.top = self.top.min(above).max((at + 1).saturating_sub(height));
        self.top = self.top.min(self.rows.len().saturating_sub(height));
        let one = |r: &Row| match r {
            Row::Heading(h) => Text::of(Style::BOLD, " ").add(Style::BOLD, h).clone().cut(width).into(),
            Row::Session(i) if self.scope.is_agents() => agent(&self.shown[*i], store, now, width, *i == self.picked),
            Row::Session(i) => row(&self.shown[*i], store, home, now, width, *i == self.picked),
        };
        self.rows.iter().skip(self.top).take(height).map(one).collect()
    }
}

/// "2 agents", with how many of them are at work.
fn agents(store: &Store, s: &SessionInfo) -> String {
    let all = store.children(&s.id);
    let n = all.len().max(s.children);
    let at_work = all.iter().filter(|c| c.status == Status::Running).count();
    match (n, at_work) {
        (0, _) => String::new(),
        (n, 0) => format!("{n} agent{}", if n == 1 { "" } else { "s" }),
        (n, w) => format!("{w}/{n} agents"),
    }
}

/// A folder's name with the one it is in, the end of it when that is long.
fn place(home: &str, folder: &str) -> String {
    let short = crate::viewer::catalog::short(home, folder);
    let short = short.strip_prefix("~/").unwrap_or(&short);
    let mut parts: Vec<&str> = short.rsplit('/').take(2).collect();
    parts.reverse();
    parts.join("/")
}

/// The model without the words every model of its maker has.
#[must_use]
pub fn model(name: &str) -> &str {
    let name = name.strip_prefix("claude-").unwrap_or(name);
    // a date at its end
    match name.rsplit_once('-') {
        Some((before, date)) if date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()) => before,
        _ => name,
    }
}

/// The runs in the order they began, and in each its phases in the order they did.
fn by_phase(all: &mut [Arc<SessionInfo>]) {
    let key = |s: &SessionInfo| s.agent.as_ref().map(|a| (a.run.clone(), a.phase.clone())).unwrap_or_default();
    let mut first: HashMap<(Option<String>, String), usize> = HashMap::new();
    let mut runs: HashMap<Option<String>, usize> = HashMap::new();
    for (i, s) in all.iter().enumerate() {
        let k = key(s);
        runs.entry(k.0.clone()).or_insert(i);
        first.entry(k).or_insert(i);
    }
    all.sort_by_cached_key(|s| {
        let k = key(s);
        (runs[&k.0], first[&k])
    });
}

/// The mark for how a session stands.
fn mark(status: Status) -> (&'static str, Style) {
    match status {
        Status::Running => ("●", Style::GOOD),
        Status::Failed => ("×", Style::BAD),
        Status::Interrupted => ("○", Style::DIM),
        _ => (" ", Style::PLAIN),
    }
}

/// How long a session was at it, or is.
#[must_use]
pub fn lasted(s: &SessionInfo, now: f64) -> Option<f64> {
    let end = if s.status == Status::Running { now } else { s.updated };
    s.started.map(|start| (end - start).max(0.0))
}

/// An agent among the others of its session: the folder is the same for all, and what it was asked is what matters.
fn agent(s: &SessionInfo, store: &Store, now: f64, width: usize, picked: bool) -> Line {
    let base = if picked { Style::REVERSE } else { Style::PLAIN };
    let dim = base.and(Style::DIM);
    let (sign, how) = mark(s.status);
    let mut t = Text::new();
    t.add(base, " ").add(base.and(how), sign).add(base, " ");
    t.add_cell(dim, &age(now, s.updated), 5);
    t.add_cell(dim, &lasted(s, now).map(took).unwrap_or_default(), 9);
    let none = AgentInfo::default();
    let a = s.agent.as_ref().unwrap_or(&none);
    let right = [
        (if width >= 100 { 16 } else { 0 }, a.kind.strip_prefix("workflow-subagent").unwrap_or(&a.kind).to_owned()),
        (if width >= 80 { 18 } else { 0 }, model(&s.model).to_owned()),
        (if width >= 90 { 8 } else { 0 }, s.tokens.map(tokens).unwrap_or_default()),
        (if width >= 74 { 13 } else { 0 }, agents(store, s)),
    ];
    let room = width.saturating_sub(18 + right.iter().map(|r| r.0).sum::<usize>());
    let mut what = Text::of(base, title(s));
    // what a workflow asks begins with the same words from the harness for every agent
    if !a.task.is_empty() && a.task != title(s) && !a.task.starts_with("[Workflow harness") {
        what.add(dim, "  ").add(dim, &a.task);
    }
    let mut what = what.cut(room.saturating_sub(1));
    let rest = room.saturating_sub(what.width());
    t.append(&what).add(base, &" ".repeat(rest));
    for (w, what) in right.iter().filter(|r| r.0 > 0) {
        t.add_cell(dim, what, w - 1).add(base, " ");
    }
    t.cut(width).into()
}

fn row(s: &SessionInfo, store: &Store, home: &str, now: f64, width: usize, picked: bool) -> Line {
    let base = if picked { Style::REVERSE } else { Style::PLAIN };
    let dim = base.and(Style::DIM);
    let mut t = Text::new();
    let (mark, how) = mark(s.status);
    t.add(base, " ").add(base.and(how), mark).add(base, " ");
    t.add_cell(dim, &age(now, s.updated), 5);
    t.add_cell(base.and(Style::CODE), s.harness.map_or("", Harness::name), 8);
    let folder = if width >= 160 {
        34
    } else if width >= 110 {
        24
    } else {
        16
    };
    let place = place(home, &s.folder);
    // the end of a long one says more
    let long = place.chars().count().saturating_sub(folder - 2);
    let place = if long > 0 { format!("…{}", place.chars().skip(long + 1).collect::<String>()) } else { place };
    t.add_cell(base, &place, folder);
    let right: [(usize, String); 4] = [
        (if width >= 130 { 22 } else { 0 }, s.branch.clone()),
        (if width >= 100 { 18 } else { 0 }, model(&s.model).to_owned()),
        (if width >= 90 { 8 } else { 0 }, s.tokens.map(tokens).unwrap_or_default()),
        (if width >= 74 { 13 } else { 0 }, agents(store, s)),
    ];
    let used = 3 + 5 + 8 + folder + right.iter().map(|r| r.0).sum::<usize>();
    let mut room = width.saturating_sub(used + 1);
    if store.is_marked(&s.id) {
        t.add(base.and(Style::ACCENT), "* ");
        room = room.saturating_sub(2);
    }
    let title = title(s);
    if title.is_empty() {
        t.add_cell(dim, "nothing said yet", room);
    } else {
        t.add_cell(if s.archived { dim } else { base }, title, room);
    }
    t.add(base, " ");
    for (w, what) in right.iter().filter(|r| r.0 > 0) {
        t.add_cell(dim, what, w - 1).add(base, " ");
    }
    t.cut(width).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(id: &str, parent: Option<&str>, run: Option<&str>, phase: &str, at: f64) -> SessionInfo {
        let agent = parent.map(|_| AgentInfo {
            name: format!("agent {id}"),
            run: run.map(str::to_owned),
            phase: phase.into(),
            ..AgentInfo::default()
        });
        SessionInfo {
            id: id.into(),
            title: format!("title {id}"),
            parent: parent.map(str::to_owned),
            agent,
            started: Some(at),
            updated: at + 60.0,
            ..SessionInfo::default()
        }
    }

    fn texts(l: &mut List, store: &Store, height: usize) -> Vec<String> {
        l.refresh(store);
        l.rows(store, "/home/ann", 1000.0, 80, height).iter().map(|r| r.text.as_str().trim().to_owned()).collect()
    }

    #[test]
    fn agents_are_under_their_session_by_run_and_phase() {
        let mut store = Store::default();
        let all = vec![
            one("p", None, None, "", 0.0),
            one("a", Some("p"), None, "", 1.0),
            one("b", Some("p"), Some("r"), "look", 2.0),
            one("c", Some("p"), Some("r"), "check", 3.0),
            one("d", Some("p"), Some("r"), "look", 4.0),
            one("lost", Some("gone"), None, "", 5.0),
        ];
        store.put(Harness::Claude, all);
        assert_eq!(store.count(), (1, 5));
        let mut main = List::default();
        assert!(texts(&mut main, &store, 9)[0].contains("title p") && main.shown.len() == 1);
        let mut l = List::of(Scope::Of("p".into(), None));
        l.runs.insert("r".into(), "review".into());
        let rows = texts(&mut l, &store, 9);
        let ids: Vec<_> = l.shown.iter().map(|s| &*s.id).collect();
        assert_eq!(ids, ["a", "b", "d", "c"]);
        assert_eq!((&*rows[1], &*rows[4]), ("review  look", "review  check"));
        l.step(9);
        let rows = texts(&mut l, &store, 2);
        assert!(rows[0] == "review  check" && rows[1].contains("agent c"), "{rows:?}");
        l.filter = "agent d".into();
        texts(&mut l, &store, 9);
        assert_eq!(l.session().unwrap().id, "d");
    }

    #[test]
    fn the_picked_session_stays_picked() {
        let mut store = Store::default();
        store.put(Harness::Codex, vec![one("a", None, None, "", 1.0), one("b", None, None, "", 2.0)]);
        let mut l = List::default();
        l.refresh(&store);
        l.step(1);
        store.put(Harness::Claude, vec![one("c", None, None, "", 3.0)]);
        l.refresh(&store);
        assert_eq!((l.picked, &*l.session().unwrap().id), (2, "a"));
    }
}
