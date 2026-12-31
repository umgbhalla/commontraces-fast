//! The list of sessions: all that a person started, or the ones that one session started.

use std::collections::HashMap;
use std::sync::Arc;

use ct_trace::{Harness, SessionInfo, Status};

use super::render::{Line, tokens};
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
}

#[derive(Default)]
pub struct List {
    pub scope: Scope,
    pub filter: String,
    pub shown: Vec<Arc<SessionInfo>>,
    pub picked: usize,
    top: usize,
    height: usize,
    /// What shown was made of.
    made: Option<(u64, String, Scope)>,
}

pub fn title(s: &SessionInfo) -> &str {
    let agent = s.agent.as_ref().map(|a| if a.name.is_empty() { a.task.as_str() } else { a.name.as_str() });
    agent.filter(|a| !a.is_empty()).unwrap_or(&s.title)
}

fn fits(s: &SessionInfo, words: &[String]) -> bool {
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
    let mut all = String::new();
    for part in [harness, state, archived, &s.title, &s.folder, &s.branch, &s.model, &s.id].into_iter().chain(agent) {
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
                &everything
            }
        };
        self.shown = all.iter().filter(|s| fits(s, &words)).cloned().collect();
        // at the top it stays at the top, and elsewhere on the same session
        let stay = picked.filter(|_| self.picked > 0 && !typed);
        self.picked = stay.and_then(|id| self.shown.iter().position(|s| s.id == id)).unwrap_or(0);
        self.made = Some(now);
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
        let at = self.top + row;
        let there = at < self.shown.len();
        if there {
            self.picked = at;
        }
        there
    }

    pub fn rows(&mut self, store: &Store, home: &str, now: f64, width: usize, height: usize) -> Vec<Line> {
        self.height = height;
        self.top = self.top.min(self.picked).max((self.picked + 1).saturating_sub(height));
        self.top = self.top.min(self.shown.len().saturating_sub(height));
        let rows = self.shown.iter().enumerate().skip(self.top).take(height);
        rows.map(|(i, s)| row(s, store, home, now, width, i == self.picked)).collect()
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

fn row(s: &SessionInfo, store: &Store, home: &str, now: f64, width: usize, picked: bool) -> Line {
    let base = if picked { Style::REVERSE } else { Style::PLAIN };
    let dim = base.and(Style::DIM);
    let mut t = Text::new();
    let (mark, how) = match s.status {
        Status::Running => ("●", Style::GOOD),
        Status::Failed => ("×", Style::BAD),
        Status::Interrupted => ("○", Style::DIM),
        _ => (" ", Style::PLAIN),
    };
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
    let room = width.saturating_sub(used + 1);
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
