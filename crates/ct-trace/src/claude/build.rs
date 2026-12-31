//! Rows put together into steps and turns, in the order they come. A result finds its call, a branch that was left is
//! put aside, and what an API answer took is counted once.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use super::json::{any, key, list, n, s};
use super::row::{Eval, Outcome, Piece, Rec, Told, Usage};
use super::tools;
use crate::text::one_line;
use crate::{Source, Status, Step, Totals, Turn, What};

#[derive(Default)]
pub struct Builder {
    /// The id of the session, which its subagents' ids begin with.
    session: String,
    /// The model of the session: a step only names another.
    pub model: String,
    pub steps: Vec<Step>,
    pub turns: Vec<Turn>,
    /// The first step that was changed or added since this was last asked.
    pub low: usize,
    pub unknown: BTreeMap<String, usize>,
    /// The row each step began with.
    row_of: Vec<u32>,
    rows: Vec<Node>,
    by_uuid: HashMap<u64, u32>,
    calls: HashMap<String, Open>,
    /// REPL calls by the number they were given.
    evals: HashMap<u64, usize>,
    /// The agents that were started, by name and by id, to know whom a message is for.
    agents: HashMap<String, String>,
    /// The harness's list of things to do, by id.
    todo: Vec<(String, String, Status)>,
    used: HashMap<u64, Usage>,
    totals: Totals,
    /// Whether the turn has a time that the harness gave.
    timed: bool,
    last: Option<f64>,
    /// Whether every step so far belongs to an agent's own log, where all rows are sidechains.
    agent: bool,
}

struct Node {
    link: Option<u32>,
    when: Option<f64>,
    side: bool,
    /// Somebody asked something here.
    asked: bool,
    in_tree: bool,
}

struct Open {
    step: usize,
    name: String,
    input: Value,
    done: bool,
}

impl Builder {
    pub fn new(session: &str, model: &str, agent: bool) -> Builder {
        Builder { session: session.into(), model: model.into(), agent, ..Builder::default() }
    }

    pub fn push(&mut self, mut rec: Rec) {
        for kind in rec.unknown.drain(..) {
            *self.unknown.entry(kind).or_default() += 1;
        }
        if self.is_a_copy(&rec) {
            return;
        }
        let row = self.node(&rec);
        if self.model.is_empty() {
            self.model.clone_from(&rec.model);
        }
        if let Some((id, usage)) = rec.usage {
            self.count(id, usage);
        }
        self.last = rec.when.or(self.last);
        let from = Source::Line { at: rec.at, len: rec.len };
        for (i, piece) in std::mem::take(&mut rec.parts).into_iter().enumerate() {
            self.piece(piece, &rec, row, i, &from);
        }
        if let (Some((status, error)), Some(turn)) = (rec.turn, self.turns.last_mut()) {
            turn.status = status;
            turn.error = error;
        } else if let Some(turn) = self.turns.last_mut().filter(|_| !rec.model.is_empty()) {
            // it went on after a failure or a stop
            turn.status = Status::Unknown;
            turn.error.clear();
        }
    }

    /// Some rows are written twice, when a session is resumed: the same id and time, now and then with another parent.
    fn is_a_copy(&self, rec: &Rec) -> bool {
        let old = self.by_uuid.get(&key(&rec.uuid)).filter(|_| !rec.uuid.is_empty());
        old.is_some_and(|old| self.rows[*old as usize].when == rec.when)
    }

    fn node(&mut self, rec: &Rec) -> u32 {
        let row = u32::try_from(self.rows.len()).unwrap_or(u32::MAX);
        let asked = rec.parts.iter().any(|p| matches!(p, Piece::Step { asked: true, .. }));
        let find = |id: Option<u64>| id.and_then(|id| self.by_uuid.get(&id)).copied();
        // a row that hangs nowhere goes on from the one before it, unless it is a first prompt that was typed again
        let before = || self.rows.iter().rposition(|r| r.in_tree).and_then(|r| u32::try_from(r).ok());
        let first = rec.parent.is_none() && rec.logical.is_none() && asked;
        let link = find(rec.parent).or(find(rec.logical)).or_else(|| if first { None } else { before() });
        let in_tree = !rec.uuid.is_empty();
        if in_tree {
            self.by_uuid.entry(key(&rec.uuid)).or_insert(row);
        }
        // what came while the agent was at work can hang beside the main line without having been taken back
        let asked = asked && !rec.queued;
        let link = link.filter(|_| in_tree);
        self.rows.push(Node { link, when: rec.when, side: rec.side && !self.agent, asked, in_tree });
        row
    }

    fn count(&mut self, id: u64, u: Usage) {
        // each row of an answer repeats what it took so far
        let old = self.used.insert(id, u).unwrap_or_default();
        let t = &mut self.totals;
        t.input = (t.input + u.input).saturating_sub(old.input);
        t.cached = (t.cached + u.cached).saturating_sub(old.cached);
        t.output = (t.output + u.output).saturating_sub(old.output);
        t.thinking = (t.thinking + u.thinking).saturating_sub(old.thinking);
    }

    fn piece(&mut self, piece: Piece, rec: &Rec, row: u32, i: usize, from: &Source) {
        match piece {
            Piece::Step { what, asked, status, took } => {
                if asked {
                    self.turn(&what, rec, row, i);
                }
                self.add(step_id(rec, i), what, status, took, rec, row, from);
            }
            Piece::Call { id, name, what, input } => {
                let at = self.steps.len();
                self.add(id.clone(), *what, Status::Unknown, None, rec, row, from);
                self.calls.insert(id, Open { step: at, name, input, done: false });
            }
            Piece::Result(got) => self.result(*got, rec, row, from),
            Piece::Took(took) => {
                if let Some(turn) = self.turns.last_mut() {
                    // a turn that was woken again has more than one of these
                    turn.took = Some(took + turn.took.filter(|_| self.timed).unwrap_or(0.0));
                    self.timed = true;
                    if turn.status == Status::Unknown {
                        turn.status = Status::Done;
                    }
                }
                *self.totals.took.get_or_insert(0.0) += took;
            }
            Piece::Cost(cost) => self.totals.cost = Some(cost),
            Piece::Told(told) => self.told(told, from),
            Piece::Evals(evals) => self.evals(evals, from),
        }
    }

    #[expect(clippy::too_many_arguments, reason = "a step has that many parts")]
    fn add(&mut self, id: String, what: What, status: Status, took: Option<f64>, rec: &Rec, row: u32, from: &Source) {
        let model = if rec.model == self.model { String::new() } else { rec.model.clone() };
        let aside = self.rows.get(row as usize).is_some_and(|r| r.side);
        self.steps.push(Step { id, what, status, started: rec.when, took, model, from: vec![from.clone()], aside });
        self.row_of.push(row);
    }

    fn touch(&mut self, step: usize) {
        self.low = self.low.min(step);
    }

    fn turn(&mut self, what: &What, rec: &Rec, row: u32, i: usize) {
        self.end_turn(rec.when);
        let asked = match what {
            What::Said { text, .. } => one_line(&text.head, 300),
            _ => String::new(),
        };
        // what was put in before the first prompt goes with it, and so does what stands before a prompt in its own row
        let own = self.row_of.iter().rev().take_while(|r| **r == row).count();
        let first = if self.turns.is_empty() { 0 } else { self.steps.len() - own };
        let id = step_id(rec, i);
        self.turns.push(Turn { id, asked, started: rec.when, first, ..Turn::default() });
        self.timed = false;
    }

    /// The last turn is over because another one begins.
    fn end_turn(&mut self, now: Option<f64>) {
        let Some(turn) = self.turns.last_mut() else { return };
        if turn.took.is_none() {
            let end = self.steps.last().and_then(|s| s.started).or(now);
            turn.took = end.zip(turn.started).map(|(b, a)| (b - a).max(0.0));
        }
        if turn.status == Status::Unknown {
            turn.status = Status::Done;
        }
    }

    fn result(&mut self, mut got: Outcome, rec: &Rec, row: u32, from: &Source) {
        let evals = std::mem::take(&mut got.evals);
        let edits = std::mem::take(&mut got.edits);
        let id = got.call.clone();
        let when = rec.when;
        if !self.calls.contains_key(&id) {
            // its call isn't here: the result alone still shows
            let what = What::Tool {
                server: String::new(),
                name: "result".into(),
                input: Default::default(),
                output: Default::default(),
                pictures: vec![],
            };
            let step = self.steps.len();
            self.add(id.clone(), what, Status::Unknown, None, rec, row, from);
            self.calls.insert(id.clone(), Open { step, name: "result".into(), input: Value::Null, done: false });
        }
        let Some(open) = self.calls.get_mut(&id) else { return };
        open.done = true;
        let (at, name, input) = (open.step, open.name.clone(), std::mem::take(&mut open.input));
        self.touch(at);
        let took = got.took;
        if let Some(eval) = n(&got.more, "evalId") {
            self.evals.insert(eval, at);
        }
        if name.starts_with("Task") {
            self.plan(&name, &input, &got.more);
        }
        let step = &mut self.steps[at];
        if step.from.first() != Some(from) {
            step.from.push(from.clone());
        }
        step.took = took.or_else(|| when.zip(step.started).map(|(b, a)| (b - a).max(0.0)));
        step.status = tools::result(&name, &mut step.what, got, &self.session);
        if let What::Agent { verb, name, sessions, .. } = &mut step.what {
            match sessions.first() {
                Some(id) if verb == "started" => {
                    let own = id.rsplit('/').next().unwrap_or(id).to_string();
                    self.agents.extend([(own, id.clone()), (name.clone(), id.clone())]);
                }
                None => sessions.extend(self.agents.get(name).cloned()),
                Some(_) => {}
            }
        }
        if let What::Plan { items, .. } = &mut step.what
            && name.starts_with("Task")
        {
            *items = self.todo.iter().map(|(_, text, status)| (*status, text.clone())).collect();
        }
        // "result": the call of that Poll isn't among these rows
        if matches!(name.as_str(), "Poll" | "result") {
            self.evals(evals, from);
        }
        if !edits.is_empty() {
            let what = What::Edited { files: edits, said: Default::default() };
            self.add(format!("{id}/files"), what, Status::Done, None, rec, row, from);
        }
    }

    /// Keep the list of things to do, which each of these tools changes a little.
    fn plan(&mut self, name: &str, input: &Value, more: &Value) {
        let task = more.get("task").unwrap_or(&Value::Null);
        match name {
            "TaskCreate" => {
                let text = one_line(any(input, &["subject", "description"]), 300);
                self.todo.push((s(task, "id").into(), text, Status::Unknown));
            }
            "TaskUpdate" if s(input, "status") == "deleted" => self.todo.retain(|t| t.0 != s(input, "taskId")),
            "TaskUpdate" => {
                if let Some(t) = self.todo.iter_mut().find(|t| t.0 == s(input, "taskId")) {
                    if !s(input, "status").is_empty() {
                        t.2 = tools::standing(s(input, "status"));
                    }
                    if !s(input, "subject").is_empty() {
                        t.1 = one_line(s(input, "subject"), 300);
                    }
                }
            }
            "TaskList" if more.get("tasks").is_some() => {
                let item =
                    |t: &Value| (s(t, "id").into(), one_line(s(t, "subject"), 300), tools::standing(s(t, "status")));
                self.todo = list(more, "tasks").iter().map(item).collect();
            }
            _ => {}
        }
    }

    /// A command or an agent that had gone on by itself has ended.
    fn told(&mut self, told: Told, from: &Source) {
        let Some(at) = self.calls.get(&told.call).map(|o| o.step) else { return };
        let step = &mut self.steps[at];
        match &mut step.what {
            What::Agent { result, .. } | What::Workflow { result, .. } if !told.result.is_empty() => {
                *result = told.result
            }
            What::Ran { exit, .. } => *exit = exit.or(told.exit),
            _ => {}
        }
        if told.status != Status::Unknown {
            step.status = told.status;
        }
        if !step.from.contains(from) {
            step.from.push(from.clone());
        }
        self.touch(at);
    }

    fn evals(&mut self, evals: Vec<Eval>, from: &Source) {
        for e in evals {
            let Some(at) = self.evals.get(&e.id).copied() else { continue };
            let step = &mut self.steps[at];
            if let What::Ran { output, .. } = &mut step.what {
                *output = e.text;
            }
            step.status = e.status;
            step.took = e.took.or(step.took);
            if !step.from.contains(from) {
                step.from.push(from.clone());
            }
            self.touch(at);
        }
    }

    /// Call this when a batch of rows is in: it finds what is aside, and says how what is open stands.
    pub fn settle(&mut self, running: bool) {
        let aside = self.aside();
        for (i, step) in self.steps.iter_mut().enumerate() {
            let now = aside.get(self.row_of[i] as usize).copied().unwrap_or(false);
            if step.aside != now {
                step.aside = now;
                self.low = self.low.min(i);
            }
        }
        let first = self.turns.last().map_or(0, |t| t.first);
        for open in self.calls.values().filter(|o| !o.done) {
            // a call that has no result when the next turn has begun won't get one
            let status = match (open.step >= first, running) {
                (true, true) => Status::Running,
                (true, false) => Status::Unknown,
                _ => Status::Interrupted,
            };
            if self.steps[open.step].status != status {
                self.steps[open.step].status = status;
                self.low = self.low.min(open.step);
            }
        }
        if self.turns.is_empty() && !self.steps.is_empty() {
            let started = self.steps.iter().find_map(|s| s.started);
            self.turns.push(Turn { id: "start".into(), started, ..Turn::default() });
        }
        if let Some(turn) = self.turns.last_mut() {
            match (running, turn.status) {
                (true, Status::Unknown) => turn.status = Status::Running,
                (false, Status::Running) => turn.status = Status::Unknown,
                _ => {}
            }
            if !self.timed {
                turn.took = self.last.zip(turn.started).map(|(b, a)| (b - a).max(0.0));
            }
        }
    }

    /// Which rows aren't on the way from the last one back to the first, and had something asked in them: a prompt
    /// that was taken back. Other branches are results of calls made at the same time, and belong where they are.
    fn aside(&self) -> Vec<bool> {
        let mut on = vec![false; self.rows.len()];
        let mut at = self.rows.iter().rposition(|r| r.in_tree && !r.side);
        while let Some(i) = at.filter(|i| !on[*i]) {
            on[i] = true;
            at = self.rows[i].link.map(|l| l as usize);
        }
        // the row where each branch left the main line
        let mut top: Vec<usize> = (0..self.rows.len()).collect();
        let mut left = vec![false; self.rows.len()];
        for (i, r) in self.rows.iter().enumerate().filter(|(i, r)| r.in_tree && !on[*i]) {
            if let Some(l) = r.link.map(|l| l as usize).filter(|l| !on[*l]) {
                top[i] = top[l];
            }
            left[top[i]] |= r.asked;
        }
        self.rows.iter().enumerate().map(|(i, r)| r.side || (r.in_tree && !on[i] && left[top[i]])).collect()
    }

    pub fn totals(&self) -> Totals {
        self.totals.clone()
    }
}

/// The same whenever and however much of the session is read.
fn step_id(rec: &Rec, i: usize) -> String {
    match (rec.uuid.is_empty(), i) {
        (true, _) => format!("@{}", rec.at),
        (false, 0) => rec.uuid.clone(),
        _ => format!("{}/{i}", rec.uuid),
    }
}
