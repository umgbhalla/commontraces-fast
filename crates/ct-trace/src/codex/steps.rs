//! Puts the records of a thread together into steps and turns.
//!
//! A rollout says most things twice: as the model's own records (response_item: a call, its output, a message) and as
//! what Codex made of them (event_msg: finished items with exit codes, times and diffs; in older logs events of their
//! own). The finished item wins, and the model's records are added to its step as sources. What has no item, as every
//! command before April 2026, is made from the model's records alone.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde::Deserialize;
use serde_json::Value;
use serde_json::value::RawValue;

use super::calls::{self, text};
use super::db::Other;
use super::items::{self, Command, Keep, Made, field, kind_of, made, parts, written};
use crate::text::one_line;
use crate::{Source, Status, Step, Totals, Turn, What, Who};

mod tools;

#[derive(Deserialize)]
struct Line<'a> {
    #[serde(borrow, default)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(borrow, default, rename = "type")]
    kind: Option<Cow<'a, str>>,
    #[serde(default)]
    ordinal: Option<i64>,
    #[serde(borrow, default)]
    payload: Option<&'a RawValue>,
}

/// An event that says an item has ended.
#[derive(Deserialize)]
struct Ended<'a> {
    #[serde(borrow, default)]
    turn_id: Option<Cow<'a, str>>,
    #[serde(borrow)]
    item: &'a RawValue,
    #[serde(default)]
    started_at_ms: Option<f64>,
    #[serde(default)]
    completed_at_ms: Option<f64>,
}

#[derive(Deserialize)]
struct Kind<'a> {
    #[serde(borrow, default, rename = "type")]
    kind: Cow<'a, str>,
}

/// The type of a record. It is nearly always written first, and then the rest needn't be read for it.
fn type_of(raw: &str) -> Cow<'_, str> {
    if let Some(rest) = raw.strip_prefix("{\"type\":\"")
        && let Some(end) = rest.find(['"', '\\']).filter(|e| rest.as_bytes()[*e] == b'"')
    {
        return Cow::Borrowed(&rest[..end]);
    }
    serde_json::from_str::<Kind>(raw).map(|k| k.kind).unwrap_or_default()
}

/// Where a record is from, and when it was written.
#[derive(Clone)]
struct At {
    source: Source,
    time: Option<f64>,
    ordinal: Option<i64>,
}

/// A call that was made, by its id.
struct Call {
    step: usize,
    name: String,
    ids: Vec<String>,
    /// It only looks again at what an earlier call began, and has that one's step.
    more: bool,
    /// There is a finished item for it, which knows better than its output.
    item: bool,
    /// A script for code mode that is still running.
    script: bool,
    /// Something that has a step of its own happened in the script.
    inner: bool,
}

/// Something that was said or thought, and that may come a second time.
struct Said {
    step: usize,
    role: &'static str,
    text: String,
    item: bool,
    record: usize,
}

/// How many records apart the two tellings of one thing are at most, when their texts aren't the same.
const NEAR: usize = 4;

#[derive(Default)]
pub struct Builder {
    keep: Keep,
    /// Who talks in the person's place: the person, or for a subagent another agent.
    who: Who,
    pub steps: Vec<Step>,
    pub turns: Vec<Turn>,
    /// The first step that has changed since somebody took them.
    pub changed: usize,
    pub totals: Totals,
    pub tokens: Option<u64>,
    pub model: String,
    pub effort: String,
    pub folder: String,
    pub branch: String,
    pub unknown: BTreeMap<String, usize>,
    /// The base64 of each step's pictures. Only kept when all of the texts are.
    pub data: HashMap<String, Vec<String>>,
    by_id: HashMap<String, usize>,
    calls: HashMap<String, Call>,
    /// Calls without an output yet.
    open: Vec<String>,
    /// Commands whose item has come: what is still said of them after that says nothing new.
    ended: HashSet<usize>,
    /// Commands and scripts that go on after their call, by the number Codex gave them.
    sessions: HashMap<String, usize>,
    /// Commands read from scripts, whose items may come after the script has ended.
    from_scripts: HashMap<String, usize>,
    said: VecDeque<Said>,
    /// The last message of the agent that was told twice, its text, and when that was.
    last_said: Option<(usize, String, usize)>,
    thought: Option<Said>,
    /// The step of the last compaction, which records of it that step has, and when it was.
    compacted: Option<(usize, Vec<&'static str>, usize)>,
    /// The step that started each agent, by the thread's id.
    started: HashMap<String, usize>,
    others: HashMap<String, Other>,
    paths: HashMap<String, String>,
    records: usize,
    turn: String,
    /// Whether turns are said to start and end. Else a turn starts with each thing the person says.
    has_turns: bool,
    /// A fork begins with what was said before it, in another thread.
    inherited: bool,
    forked_at: Option<u64>,
}

/// The time in an id of the kind Codex uses, in milliseconds.
fn time_in(id: &str) -> Option<u64> {
    let hex: String = id.get(..13)?.replace('-', "");
    (id.len() == 36 && id.as_bytes()[14] == b'7').then(|| u64::from_str_radix(&hex, 16).ok())?
}

/// 2026-01-31T10:11:12.345Z in Unix seconds.
pub fn seconds(stamp: &str) -> Option<f64> {
    let n = |from: usize, to: usize| stamp.get(from..to)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    // Days since 1970, with years that start in March so that a leap day comes last.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = y * 365 + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (m * 153 + 2) / 5 + d - 719_469;
    let whole = days * 86_400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)?;
    let part = stamp.get(19..).unwrap_or_default().trim_end_matches('Z');
    Some(whole as f64 + part.parse::<f64>().unwrap_or(0.0))
}

impl Builder {
    pub fn new(who: Who, keep: Keep) -> Builder {
        Builder { who, keep, ..Builder::default() }
    }

    /// Tell it of threads that this one may speak of.
    pub fn know(&mut self, others: Vec<Other>) {
        for o in others {
            if !o.path.is_empty() {
                self.paths.insert(o.path.clone(), o.id.clone());
            }
            self.others.insert(o.id.clone(), o);
        }
    }

    pub fn knows(&self, id: &str) -> bool {
        self.others.contains_key(id)
    }

    // ---- records ----

    /// A line of a rollout.
    pub fn line(&mut self, at: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.records += 1;
        let mut at = At { source: Source::Line { at, len: bytes.len() as u64 }, time: None, ordinal: None };
        // Text that isn't quite UTF-8 is still worth reading.
        let bytes = String::from_utf8_lossy(bytes);
        let Ok(line) = serde_json::from_str::<Line>(&bytes) else {
            return self.not_known("unreadable line", &bytes, &at);
        };
        at.time = line.timestamp.as_deref().and_then(seconds);
        at.ordinal = line.ordinal;
        let kind = line.kind.as_deref().unwrap_or_default();
        // The oldest logs have the model's records bare.
        let raw = line.payload.map_or(&*bytes, RawValue::get);
        let known = match kind {
            "event_msg" => self.event(raw, &at),
            "response_item" => self.response(raw, &at),
            "compacted" => {
                let v: Value = serde_json::from_str(raw).unwrap_or_default();
                self.compaction("line", text(&v, "message"), &at);
                true
            }
            "turn_context" => {
                self.context(raw);
                true
            }
            "session_meta" => {
                self.meta(raw);
                self.bookkeeping(kind, &at);
                true
            }
            "realtime_item" => {
                self.note(&type_of(raw).replace('_', " "), "", Status::Done, &at);
                true
            }
            "world_state" | "inter_agent_communication_metadata" | "retained_context" => {
                self.bookkeeping(kind, &at);
                true
            }
            // What each answer cost. token_count has the sum.
            "token_usage_record" => true,
            _ if line.payload.is_none() => self.response(raw, &at) || self.bare(raw, &at),
            _ => false,
        };
        if !known {
            let inner = if line.payload.is_some() { type_of(raw) } else { Cow::Borrowed("") };
            let name = [kind, &inner].iter().filter(|n| !n.is_empty()).copied().collect::<Vec<_>>().join("/");
            self.not_known(if name.is_empty() { "no type" } else { &name }, raw, &at);
        }
    }

    /// The first line of the oldest logs, and their records of state.
    fn bare(&mut self, raw: &str, at: &At) -> bool {
        let v: Value = serde_json::from_str(raw).unwrap_or_default();
        let known = v.get("record_type").is_some() || (v.get("id").is_some() && v.get("timestamp").is_some());
        if known {
            self.bookkeeping("session_meta", at);
        }
        known
    }

    fn meta(&mut self, raw: &str) {
        let v: Value = serde_json::from_str(raw).unwrap_or_default();
        if self.records == 1 && !text(&v, "forked_from_id").is_empty() {
            self.forked_at = time_in(text(&v, "id"));
        }
        self.folder = Some(text(&v, "cwd")).filter(|c| !c.is_empty()).unwrap_or(&self.folder).into();
        if let Some(git) = v.get("git") {
            self.branch = text(git, "branch").into();
        }
    }

    fn context(&mut self, raw: &str) {
        #[derive(Deserialize)]
        struct Context<'a> {
            #[serde(borrow, default)]
            model: Option<Cow<'a, str>>,
            #[serde(borrow, default)]
            effort: Option<Cow<'a, str>>,
        }
        let Ok(c) = serde_json::from_str::<Context>(raw) else { return };
        if let Some(m) = c.model.filter(|m| *m != self.model) {
            self.model = m.into();
        }
        if let Some(e) = c.effort.filter(|e| *e != self.effort) {
            self.effort = e.into();
        }
    }

    fn event(&mut self, raw: &str, at: &At) -> bool {
        let kind = type_of(raw);
        if kind == "token_count" {
            self.count(raw);
            return true;
        }
        if kind == "item_completed" {
            let Ok(e) = serde_json::from_str::<Ended>(raw) else { return false };
            return self.item(e.turn_id.as_deref(), e.item.get(), (e.started_at_ms, e.completed_at_ms), at);
        }
        let v: Value = serde_json::from_str(raw).unwrap_or_default();
        let id = text(&v, "call_id").to_string();
        match &*kind {
            "task_started" | "turn_started" => self.turn_starts(&v, at),
            "task_complete" | "turn_complete" => self.turn_ends(&v, Status::Done, at),
            "turn_aborted" => {
                self.turn_ends(&v, Status::Interrupted, at);
                let reason = text(&v, "reason").replace('_', " ");
                self.note("interrupted", &reason, Status::Interrupted, at);
            }
            "agent_message" => {
                let what = What::Said { who: Who::Agent, text: self.keep.said(text(&v, "message")), pictures: vec![] };
                self.said("assistant", None, text(&v, "message"), Made::new(what), at);
            }
            "user_message" => {
                let mut all = vec![serde_json::json!({"type": "text", "text": text(&v, "message")})];
                let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
                all.extend(list("images").iter().map(|u| serde_json::json!({"type": "image", "image_url": u})));
                all.extend(list("local_images").iter().map(|p| serde_json::json!({"type": "local_image", "path": p})));
                let v = serde_json::json!({"content": all});
                if let Some(m) = made("userMessage", &v, self.who, self.keep) {
                    self.person_said(None, m, at);
                }
            }
            "agent_reasoning" | "agent_reasoning_raw_content" => self.thought(None, text(&v, "text"), true, at),
            "exec_command_end" => {
                if let Ok(c) = Command::deserialize(&v) {
                    self.command_ended(id, &c, (None, None), at);
                }
            }
            "patch_apply_end" => {
                let mut m = made("fileChange", &v, self.who, self.keep);
                if let Some(m) = &mut m
                    && v.get("success").and_then(Value::as_bool) == Some(false)
                {
                    m.status = Status::Failed;
                    if let What::Edited { said, .. } = &mut m.what {
                        *said = self.keep.output(text(&v, "stderr"));
                    }
                }
                m.into_iter().for_each(|m| self.finished(id.clone(), m, (None, None), at));
            }
            "mcp_tool_call_end" => {
                let mut flat = v.get("invocation").cloned().unwrap_or_default();
                if let Value::Object(o) = &mut flat {
                    o.extend(["result", "duration"].map(|k| (k.to_string(), v.get(k).cloned().unwrap_or_default())));
                }
                let failed = v.get("result").is_some_and(|r| r.get("Err").is_some());
                if let Some(mut m) = made("mcpToolCall", &flat, self.who, self.keep) {
                    m.status = if failed { Status::Failed } else { m.status };
                    self.finished(id, m, (None, None), at);
                }
            }
            "web_search_end" => self.finished(id, Made::new(items::web(&v, self.keep)), (None, None), at),
            "view_image_tool_call" => {
                self.finished(id, Made::new(items::viewed(text(&v, "path"))), (None, None), at);
            }
            "image_generation_end" => {
                if let Some(m) = made("imageGeneration", &v, self.who, self.keep) {
                    self.finished(id, m, (None, None), at);
                }
            }
            "sub_agent_activity" => {
                if let Some(m) = made("subAgentActivity", &v, self.who, self.keep) {
                    self.finished(text(&v, "event_id").into(), m, (None, None), at);
                }
            }
            "context_compacted" => self.compaction("event", "", at),
            "error" | "stream_error" => self.note("error", text(&v, "message"), Status::Failed, at),
            "warning" | "guardian_warning" | "deprecation_notice" => {
                let said = [text(&v, "message"), text(&v, "summary")].concat();
                self.note("warning", &said, Status::Done, at);
            }
            "background_event" => self.note("note", text(&v, "message"), Status::Done, at),
            "entered_review_mode" | "exited_review_mode" => {
                let item = if kind.starts_with("entered") { "enteredReviewMode" } else { "exitedReviewMode" };
                if let Some(m) = made(item, &v, self.who, self.keep) {
                    self.push(None, m, at);
                }
            }
            "thread_goal_updated" => {
                let goal = v.get("goal").unwrap_or(&v);
                let said = format!("{}: {}", text(goal, "status"), text(goal, "objective"));
                self.note("goal", &said, Status::Done, at);
            }
            "thread_rolled_back" => {
                let n = v.get("num_turns").and_then(Value::as_u64).unwrap_or(1);
                self.note("taken back", &format!("{n} turns"), Status::Done, at);
            }
            "plan_update" => self.push(
                None,
                Made::new(What::Plan { items: calls::plan(&v), text: text(&v, "explanation").into() }),
                at,
            ),
            // The beginnings and pieces of what is told again when it has ended, and the harness's own affairs.
            "item_started" | "agent_reasoning_section_break" => {}
            k if ["_begin", "_delta", "_request"].iter().any(|end| k.ends_with(end)) => {}
            "thread_settings_applied"
            | "session_configured"
            | "thread_name_updated"
            | "raw_response_item"
            | "mcp_startup_update"
            | "mcp_startup_complete"
            | "shutdown_complete" => self.bookkeeping(&kind, at),
            _ => return false,
        }
        true
    }

    fn response(&mut self, raw: &str, at: &At) -> bool {
        let kind = type_of(raw).into_owned();
        if matches!(kind.as_str(), "additional_tools" | "configuration_update" | "compaction" | "ghost_snapshot") {
            self.bookkeeping(&kind, at);
            return true;
        }
        let v: Value = serde_json::from_str(raw).unwrap_or_default();
        match kind.as_str() {
            "message" => self.message(&v, at),
            "reasoning" => {
                let part = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
                let all: Vec<Value> = part("summary").into_iter().chain(part("content")).collect();
                let all: Vec<&str> = all.iter().map(|s| text(s, "text")).filter(|t| !t.is_empty()).collect();
                let id = Some(text(&v, "id")).filter(|i| !i.is_empty());
                self.thought(id, &all.join("\n\n"), false, at);
            }
            "function_call" | "custom_tool_call" | "local_shell_call" | "tool_search_call" => self.call(&kind, &v, at),
            "function_call_output" | "custom_tool_call_output" | "tool_search_output" => self.output(&v, at),
            "web_search_call" => {
                let id = Some(text(&v, "id")).filter(|i| !i.is_empty());
                self.web(id, items::web(&v, self.keep), at);
            }
            "image_generation_call" => {
                let id = text(&v, "id").to_string();
                match self.by_id.get(&id) {
                    Some(&step) => self.source(step, at),
                    None => made("imageGeneration", &v, self.who, self.keep)
                        .into_iter()
                        .for_each(|m| self.push(Some(id.clone()), m, at)),
                }
            }
            "agent_message" => self.agent_message(&v, at),
            _ => return false,
        }
        true
    }

    /// An item that has ended. raw is its JSON, from a rollout or from the database.
    fn item(&mut self, turn: Option<&str>, raw: &str, ms: (Option<f64>, Option<f64>), at: &At) -> bool {
        if let Some(t) = turn {
            self.turn = t.into();
        }
        let first = type_of(raw);
        if first.eq_ignore_ascii_case("commandExecution")
            && let Ok(c) = serde_json::from_str::<Command>(raw)
        {
            self.command_ended(c.id.clone().into_owned(), &c, ms, at);
            return true;
        }
        let Ok(v) = serde_json::from_str::<Value>(raw) else { return false };
        let kind = kind_of(&v);
        let Some(m) = made(&kind, &v, self.who, self.keep) else {
            self.not_known(&format!("item {kind}"), raw, at);
            return true;
        };
        let id = text(&v, "id");
        // item-7 is only one of its turn.
        let id = if id.starts_with("item") || id.is_empty() { format!("{}/{id}", self.turn) } else { id.into() };
        match kind.as_str() {
            "reasoning" => {
                let all = match &m.what {
                    What::Thought { text } => [text.head.as_str(), &text.tail].concat(),
                    _ => String::new(),
                };
                self.thought(Some(&id), &all, true, at);
            }
            "agentMessage" => {
                let said = Some(text(&v, "text").to_string()).filter(|t| !t.is_empty());
                let said = said.unwrap_or_else(|| parts(v.get("content")).0);
                self.said("assistant", Some(&id), &said, m, at);
                if let Some(q) = items::asked(&v) {
                    self.push(Some(format!("{id}?")), Made::new(q), at);
                }
            }
            "userMessage" => self.person_said(Some(&id), m, at),
            "contextCompaction" => {
                self.compaction("item", "", at);
                if let Some(step) = self.compacted.as_ref().map(|c| c.0) {
                    self.rename(step, &id);
                }
            }
            "plan" => self.finished(format!("{}/plan", self.turn), m, ms, at),
            _ => self.finished(id, m, ms, at),
        }
        true
    }

    /// An item of the database.
    pub fn stored(&mut self, item: &super::db::Item) {
        self.records += 1;
        let seconds = |ms: i64| ms as f64 / 1000.0;
        let time = item.ended.or(item.started).map(seconds);
        let at = At { source: Source::Item { ordinal: item.ordinal }, time, ordinal: Some(item.ordinal) };
        let ms = (item.started.map(|n| n as f64), item.ended.map(|n| n as f64));
        if !self.item(Some(&item.turn), &item.json, ms, &at) {
            self.not_known("unreadable item", &item.json, &at);
        }
    }

    // ---- steps ----

    fn touch(&mut self, step: usize) {
        self.changed = self.changed.min(step);
    }

    fn source(&mut self, step: usize, at: &At) {
        self.touch(step);
        if !self.steps[step].from.contains(&at.source) {
            self.steps[step].from.push(at.source.clone());
        }
    }

    fn push(&mut self, id: Option<String>, m: Made, at: &At) {
        let id = id.filter(|i| !i.is_empty() && !self.by_id.contains_key(i)).unwrap_or_else(|| match &at.source {
            _ if at.ordinal.is_some() => format!("@{}", at.ordinal.unwrap_or_default()),
            Source::Line { at, .. } => format!("at {at}"),
            Source::Item { ordinal } => format!("@{ordinal}"),
        });
        // One record can be two steps.
        let id = if self.by_id.contains_key(&id) { format!("{id}+{}", self.steps.len()) } else { id };
        if self.keep == Keep::All {
            self.data.insert(id.clone(), m.data);
        }
        let step = self.steps.len();
        self.touch(step);
        self.by_id.insert(id.clone(), step);
        let started = m.took.and_then(|t| Some(at.time? - t)).or(at.time);
        self.steps.push(Step {
            id,
            what: m.what,
            status: m.status,
            started,
            took: m.took,
            model: String::new(),
            from: vec![at.source.clone()],
            aside: self.inherited,
        });
        self.agent_step(step, at);
    }

    /// Keep what a step's pictures are made of. One record can have only the name of a file, and the other its bytes.
    fn pictures(&mut self, step: usize, data: Vec<String>) {
        if self.keep == Keep::All && data.iter().any(|d| !d.is_empty()) {
            self.data.insert(self.steps[step].id.clone(), data);
        }
    }

    /// Give a step what a better record says, and leave it where it is.
    fn replace(&mut self, step: usize, m: Made, at: &At) {
        self.source(step, at);
        self.pictures(step, m.data);
        let s = &mut self.steps[step];
        s.status = m.status;
        s.took = m.took.or_else(|| Some((at.time? - s.started?).max(0.0)));
        s.what = match (std::mem::replace(&mut s.what, What::Bookkeeping { kind: String::new() }), m.what) {
            (
                What::Agent { verb, name, kind, task, model, sessions, result },
                What::Agent { name: n, sessions: i, .. },
            ) => {
                if let ([id], true) = (i.as_slice(), n.starts_with('/')) {
                    self.paths.insert(n.clone(), id.clone());
                }
                let name = if name.is_empty() { n } else { name };
                let sessions = if i.is_empty() { sessions } else { i };
                What::Agent { verb, name, kind, task, model, sessions, result }
            }
            (What::Ran { about, .. }, What::Ran { command, folder, exit, output, errors, background, .. }) => {
                What::Ran { command, folder, about, exit, output, errors, background }
            }
            (_, new) => new,
        };
        self.agent_step(step, at);
    }

    fn note(&mut self, kind: &str, said: &str, status: Status, at: &At) {
        let what = What::Note { kind: kind.into(), text: self.keep.said(said) };
        self.push(None, Made { status, ..Made::new(what) }, at);
    }

    fn bookkeeping(&mut self, kind: &str, at: &At) {
        self.push(None, Made::new(What::Bookkeeping { kind: kind.replace('_', " ") }), at);
    }

    fn not_known(&mut self, kind: &str, raw: &str, at: &At) {
        *self.unknown.entry(kind.into()).or_default() += 1;
        let what = What::Unknown { kind: kind.into(), text: self.keep.output(raw) };
        self.push(None, Made { status: Status::Unknown, ..Made::new(what) }, at);
    }

    /// The log ends in the middle of something.
    pub fn cut_off(&mut self, why: &str) {
        let at = At { source: Source::Line { at: 0, len: 0 }, time: None, ordinal: None };
        self.note("cut off", why, Status::Failed, &at);
        if let Some(s) = self.steps.last_mut() {
            s.from.clear();
        }
    }

    /// Something that has ended, with an id that its call may have too.
    fn finished(&mut self, id: String, m: Made, ms: (Option<f64>, Option<f64>), at: &At) {
        self.ended_as(id, m, None, ms, at);
    }

    /// A command that has ended. Its script is known by it, since the two have other ids.
    fn command_ended(&mut self, id: String, c: &Command, ms: (Option<f64>, Option<f64>), at: &At) {
        let command = calls::command(&c.command);
        self.ended_as(id, c.made(self.keep), Some(&command), ms, at);
    }

    fn ended_as(&mut self, id: String, m: Made, command: Option<&str>, ms: (Option<f64>, Option<f64>), at: &At) {
        for id in &self.open {
            if let Some(c) = self.calls.get_mut(id).filter(|c| c.script) {
                let step = c.step;
                match (&self.steps[step].what, command) {
                    // The step was made from the script and is this very command: the item takes it over.
                    (What::Ran { command: a, .. }, Some(b)) if a == b && self.from_scripts.contains_key(a) => {
                        c.item = true;
                    }
                    _ if c.item => {}
                    _ => {
                        c.inner = true;
                        self.steps[step].what = What::Bookkeeping { kind: "script".into() };
                        self.changed = self.changed.min(step);
                    }
                }
            }
        }
        let took = m.took.or_else(|| Some((ms.1? - ms.0?) / 1000.0));
        let m = Made { took, ..m };
        let step = self.by_id.get(&id).copied().or_else(|| self.from_scripts.remove(command?));
        if command.is_some() {
            self.ended.insert(step.unwrap_or(self.steps.len()));
        }
        if let Some(step) = step {
            if let Some(c) = self.calls.get_mut(&id) {
                c.item = true;
            }
            self.replace(step, m, at);
        } else {
            self.push(Some(id), m, at);
        }
        if let (Some(ms), Some(s)) = (ms.0, step.or(self.steps.len().checked_sub(1))) {
            self.steps[s].started = Some(ms / 1000.0);
        }
    }

    // ---- what was said and thought ----

    fn message(&mut self, v: &Value, at: &At) {
        let (said, pictures, data) = parts(v.get("content"));
        let id = Some(text(v, "id")).filter(|i| !i.is_empty());
        match text(v, "role") {
            "assistant" => {
                let (said, plan) = without_plan(&said);
                if let Some(plan) = plan {
                    let id = format!("{}/plan", self.turn);
                    let m = Made::new(What::Plan { items: vec![], text: self.keep.said(plan) });
                    match self.by_id.get(&id) {
                        Some(&step) => self.source(step, at),
                        None => self.push(Some(id), m, at),
                    }
                    if said.trim().is_empty() {
                        return;
                    }
                }
                let what = What::Said { who: Who::Agent, text: self.keep.said(&said), pictures };
                self.told("assistant", id, &said, false, Made { data, ..Made::new(what) }, at);
            }
            "user" => {
                if let Some(rest) = said.trim_start().strip_prefix("<subagent_notification>") {
                    return self.notification(rest, at);
                }
                // Only the harness starts with a tag here and has no finished item that says a person did.
                let kind = items::context_kind(&said);
                if let Some(kind) = kind {
                    let what = What::Context { kind, text: self.keep.said(&said) };
                    return self.push(None, Made::new(what), at);
                }
                let what = What::Said { who: self.who, text: self.keep.said(&said), pictures };
                self.told("user", id, &said, false, Made { data, ..Made::new(what) }, at);
            }
            role => {
                let kind = items::context_kind(&said).or_else(|| Some(items::tag_of(&said)?.replace(['_', '-'], " ")));
                let kind = kind.unwrap_or_else(|| if role.is_empty() { "message".into() } else { role.into() });
                self.push(None, Made::new(What::Context { kind, text: self.keep.said(&said) }), at);
            }
        }
    }

    fn said(&mut self, role: &'static str, id: Option<&str>, said: &str, m: Made, at: &At) {
        self.told(role, id, said, true, m, at);
    }

    fn person_said(&mut self, id: Option<&str>, m: Made, at: &At) {
        let said = match &m.what {
            What::Said { text, .. } => [text.head.as_str(), &text.tail].concat(),
            _ => return self.push(id.map(String::from), m, at),
        };
        self.told("user", id, &said, true, m, at);
    }

    /// Something said, as the model's record or as a finished item. The second telling joins the first.
    fn told(&mut self, role: &'static str, id: Option<&str>, said: &str, item: bool, m: Made, at: &At) {
        let known = id.and_then(|i| self.by_id.get(i).copied());
        let key = said.trim();
        let same =
            |s: &&Said| s.role == role && s.item != item && (Some(s.step) == known || starts_alike(&s.text, key));
        let near = |s: &&Said| s.role == role && s.item != item && self.records - s.record <= NEAR;
        let first = self.said.iter().rev().find(same).or_else(|| self.said.iter().rev().find(near));
        let first = first.map(|s| s.step).or(known);
        // The model's record of one message can come two times too.
        let again = self.last_said.as_ref().filter(|(_, text, record)| {
            let near = self.records - record <= 3 * NEAR;
            !item && role == "assistant" && near && !key.is_empty() && *text == beginning(key)
        });
        let first = first.or(again.map(|(step, ..)| *step));
        let Some(step) = first else {
            self.push(id.map(String::from), m, at);
            let step = self.steps.len() - 1;
            self.said.push_back(Said { step, role, text: beginning(key), item, record: self.records });
            if self.said.len() > 32 {
                self.said.pop_front();
            }
            return self.person_asked(step, role, at);
        };
        self.said.retain(|s| s.step != step);
        if role == "assistant" {
            self.last_said = Some((step, beginning(key), self.records));
        }
        if item {
            self.replace(step, m, at);
            self.steps[step].took = None;
            if let Some(id) = id {
                self.rename(step, id);
            }
        } else {
            self.pictures(step, m.data);
            self.source(step, at);
        }
    }

    /// The finished item's id is the one the database has too.
    fn rename(&mut self, step: usize, id: &str) {
        if !self.by_id.contains_key(id) {
            let old = std::mem::replace(&mut self.steps[step].id, id.into());
            self.by_id.remove(&old);
            self.by_id.insert(id.into(), step);
            if let Some(d) = self.data.remove(&old) {
                self.data.insert(id.into(), d);
            }
        }
    }

    /// Something the person said begins a turn where the log doesn't, and is what the turn is about.
    fn person_asked(&mut self, step: usize, role: &str, at: &At) {
        let What::Said { who, text, .. } = &self.steps[step].what else { return };
        if role != "user" {
            return;
        }
        let asked = if *who == Who::Person { one_line(&text.head, 300) } else { String::new() };
        if !self.has_turns {
            self.end_open(Status::Done, at);
            self.turns.push(Turn {
                id: self.steps[step].id.clone(),
                started: at.time,
                status: Status::Done,
                first: if self.turns.is_empty() { 0 } else { step },
                ..Turn::default()
            });
        }
        if let Some(t) = self.turns.last_mut().filter(|t| t.asked.is_empty()) {
            t.asked = asked;
        }
    }

    fn thought(&mut self, id: Option<&str>, said: &str, item: bool, at: &At) {
        let m = Made::new(What::Thought { text: self.keep.said(said) });
        let known = id.and_then(|i| self.by_id.get(i).copied());
        let same = self.thought.as_ref().filter(|t| t.item != item).filter(|t| {
            Some(t.step) == known
                || (!t.text.is_empty() && !said.is_empty() && (t.text.contains(said) || said.contains(&t.text)))
        });
        if let Some(step) = known.or(same.map(|t| t.step)) {
            if item {
                // An item comes again and again with more in it. The last one has all.
                let before = self.steps[step].from.iter().position(|s| *s == at.source);
                self.replace(step, m, at);
                self.steps[step].took = None;
                if known.is_some() && before.is_none() {
                    self.forget_older(step);
                }
                if let Some(id) = id {
                    self.rename(step, id);
                }
                self.thought = Some(Said { step, role: "", text: said.into(), item, record: self.records });
            } else {
                self.source(step, at);
                if let Some(t) = &mut self.thought {
                    // The next record of the model is told against what is new since.
                    t.record = self.records;
                }
            }
            return;
        }
        self.push(id.map(String::from), m, at);
        let step = self.steps.len() - 1;
        self.thought = Some(Said { step, role: "", text: said.into(), item, record: self.records });
    }

    /// Of a thought that was told many times only the first record and the last are kept as its sources.
    fn forget_older(&mut self, step: usize) {
        let from = &mut self.steps[step].from;
        if from.len() > 4 {
            from.drain(1..from.len() - 2);
        }
    }

    fn compaction(&mut self, record: &'static str, said: &str, at: &At) {
        if let Some((step, has, when)) = &mut self.compacted
            && !has.contains(&record)
            && self.records - *when < 40
        {
            let step = *step;
            has.push(record);
            if !said.is_empty() {
                self.steps[step].what = What::Compacted { text: self.keep.said(said) };
            }
            return self.source(step, at);
        }
        self.push(None, Made::new(What::Compacted { text: self.keep.said(said) }), at);
        self.compacted = Some((self.steps.len() - 1, vec![record], self.records));
    }

    // ---- turns ----

    fn turn_starts(&mut self, v: &Value, at: &At) {
        self.has_turns = true;
        self.end_open(Status::Interrupted, at);
        self.turn = text(v, "turn_id").into();
        self.inherited = match (self.forked_at, time_in(&self.turn)) {
            (Some(fork), Some(turn)) => turn < fork,
            (None, _) => false,
            _ => self.inherited,
        };
        let window = v.get("model_context_window").and_then(Value::as_u64);
        if let Some(n) = window {
            self.totals.window = Some((self.totals.window.map_or(0, |w| w.0), n));
        }
        self.turns.push(Turn {
            id: self.turn.clone(),
            started: v.get("started_at").and_then(Value::as_f64).or(at.time),
            status: Status::Running,
            first: if self.turns.is_empty() { 0 } else { self.steps.len() },
            ..Turn::default()
        });
    }

    /// Close the turn and the calls that nothing came back from.
    fn end_open(&mut self, status: Status, at: &At) {
        for id in std::mem::take(&mut self.open) {
            if let Some(step) = self.calls.get(&id).map(|c| c.step)
                && self.steps[step].status == Status::Running
            {
                self.touch(step);
                self.steps[step].status = Status::Interrupted;
            }
        }
        self.from_scripts.clear();
        if let Some(t) = self.turns.last_mut().filter(|t| t.status == Status::Running) {
            t.status = status;
            t.took = t.took.or_else(|| Some((at.time? - t.started?).max(0.0)));
        }
    }

    fn turn_ends(&mut self, v: &Value, status: Status, at: &At) {
        let error = v.get("error").filter(|e| !e.is_null());
        let status = if error.is_some() { Status::Failed } else { status };
        let took = v.get("duration_ms").and_then(Value::as_f64).map(|ms| ms / 1000.0);
        let id = text(v, "turn_id").to_string();
        let open = self.turns.iter_mut().rev().take(8).find(|t| t.id == id);
        if let Some(t) = open {
            t.error = error.map(|e| text(e, "message").to_string()).unwrap_or_default();
            t.took = took.or(t.took);
            if t.status != Status::Running {
                t.status = status;
            }
        }
        self.end_open(status, at);
    }

    // ---- counts ----

    fn count(&mut self, raw: &str) {
        #[derive(Deserialize)]
        struct Count {
            info: Option<Info>,
        }
        #[derive(Deserialize)]
        struct Info {
            total_token_usage: Usage,
            last_token_usage: Option<Usage>,
            model_context_window: Option<u64>,
        }
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Usage {
            input_tokens: u64,
            cached_input_tokens: u64,
            output_tokens: u64,
            reasoning_output_tokens: u64,
            total_tokens: u64,
        }
        let Some(info) = serde_json::from_str::<Count>(raw).ok().and_then(|c| c.info) else { return };
        let all = info.total_token_usage;
        self.tokens = Some(all.total_tokens);
        self.totals.input = all.input_tokens;
        self.totals.cached = all.cached_input_tokens;
        self.totals.output = all.output_tokens;
        self.totals.thinking = all.reasoning_output_tokens;
        let size = info.model_context_window.or(self.totals.window.map(|w| w.1));
        self.totals.window = size.map(|s| (info.last_token_usage.map_or(0, |l| l.total_tokens), s));
    }

    pub fn totals(&self) -> Totals {
        let took: f64 = self.turns.iter().filter_map(|t| t.took).sum();
        Totals { took: Some(took).filter(|t| *t > 0.0), ..self.totals.clone() }
    }
}

fn beginning(said: &str) -> String {
    said.chars().take(400).collect()
}

/// Whether two tellings are of the same thing. A finished item can lack the end, where Codex takes its citations out.
fn starts_alike(first: &str, said: &str) -> bool {
    let said = beginning(said);
    first == said || (first.len().min(said.len()) > 40 && (first.starts_with(&said) || said.starts_with(first)))
}

/// A message without the plan it proposes, and the plan.
fn without_plan(said: &str) -> (Cow<'_, str>, Option<&str>) {
    let Some((before, rest)) = said.split_once("<proposed_plan>") else { return (said.into(), None) };
    let (plan, after) = rest.split_once("</proposed_plan>").unwrap_or((rest, ""));
    ([before, after].concat().into(), Some(plan.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const THREAD: &str = "01990000-0000-7000-8000-000000000001";
    const CHILD: &str = "01990000-0001-7000-8000-000000000002";

    /// Reads records as a rollout has them, one a second.
    fn read(records: &[(&str, Value)]) -> Builder {
        let mut b = Builder::new(Who::Person, Keep::Some);
        let mut at = 0;
        for (n, (kind, payload)) in records.iter().enumerate() {
            let time = format!("2026-01-01T00:00:{n:02}.000Z");
            let line = json!({"timestamp": time, "ordinal": n, "type": kind, "payload": payload}).to_string();
            b.line(at, line.as_bytes());
            at += line.len() as u64 + 1;
        }
        b
    }

    fn call(id: &str, name: &str, args: Value) -> (&'static str, Value) {
        let args = args.to_string();
        ("response_item", json!({"type": "function_call", "call_id": id, "name": name, "arguments": args}))
    }

    fn back(id: &str, out: &str) -> (&'static str, Value) {
        ("response_item", json!({"type": "function_call_output", "call_id": id, "output": out}))
    }

    fn script(id: &str, code: &str) -> (&'static str, Value) {
        ("response_item", json!({"type": "custom_tool_call", "call_id": id, "name": "exec", "input": code}))
    }

    fn script_back(id: &str, out: &str) -> (&'static str, Value) {
        let output = json!([{"type": "input_text", "text": "Script completed\nWall time 0.5 seconds\nOutput:\n"},
            {"type": "input_text", "text": out}]);
        ("response_item", json!({"type": "custom_tool_call_output", "call_id": id, "output": output}))
    }

    fn message(role: &str, said: &str) -> (&'static str, Value) {
        ("response_item", json!({"type": "message", "role": role, "content": [{"type": "input_text", "text": said}]}))
    }

    fn item(item: Value) -> (&'static str, Value) {
        ("event_msg", json!({"type": "item_completed", "thread_id": THREAD, "turn_id": "t", "item": item}))
    }

    fn ran(id: &str, command: &str) -> (&'static str, Value) {
        item(json!({"type": "CommandExecution", "id": id, "command": ["/bin/zsh", "-lc", command], "exit_code": 0,
            "status": "completed", "aggregated_output": "all\n", "duration": {"secs": 3, "nanos": 0},
            "parsed_cmd": [{"type": "unknown", "cmd": command}]}))
    }

    fn shown(b: &Builder) -> Vec<&Step> {
        b.steps.iter().filter(|s| !matches!(s.what, What::Bookkeeping { .. })).collect()
    }

    #[test]
    fn what_is_told_twice_is_one_step() {
        let b = read(&[
            ("event_msg", json!({"type": "task_started", "turn_id": "t"})),
            message("user", "<environment_context>x</environment_context>"),
            message("user", "fix it"),
            item(json!({"type": "UserMessage", "id": "item-1", "content": [{"type": "text", "text": "fix it"}]})),
            item(json!({"type": "Reasoning", "id": "item-2", "summary_text": ["a"], "raw_content": []})),
            item(json!({"type": "Reasoning", "id": "item-2", "summary_text": ["a", "b"], "raw_content": []})),
            ("response_item", json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "b"}]})),
            item(json!({"type": "AgentMessage", "id": "item-3", "content": [{"type": "Text", "text": "done"}]})),
            message("assistant", "done"),
            message("assistant", "done"),
            ("event_msg", json!({"type": "task_complete", "turn_id": "t", "duration_ms": 9000})),
        ]);
        let ids: Vec<&str> = b.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["@1", "t/item-1", "t/item-2", "t/item-3"]);
        assert_eq!(b.steps[2].what, What::Thought { text: "a\n\nb".into() });
        assert_eq!(b.steps[3].from.len(), 3);
        assert_eq!((b.turns.len(), b.turns[0].asked.as_str(), b.turns[0].took), (1, "fix it", Some(9.0)));
        assert_eq!((b.turns[0].status, b.turns[0].first), (Status::Done, 0));
    }

    #[test]
    fn a_call_and_its_output_without_an_item() {
        let b = read(&[
            call("c", "exec_command", json!({"cmd": "make", "workdir": "/x"})),
            back("c", "Chunk ID: a1\nWall time: 1.0 seconds\nProcess running with session ID 7\nOutput:\none\n"),
            call("w", "write_stdin", json!({"session_id": 7, "chars": ""})),
            back("w", "Chunk ID: a2\nWall time: 2.0 seconds\nProcess exited with code 2\nOutput:\ntwo\n"),
        ]);
        assert_eq!(b.steps.len(), 1);
        let s = &b.steps[0];
        assert_eq!((s.status, s.took, s.from.len()), (Status::Failed, Some(3.0), 4));
        let What::Ran { command, folder, exit, output, background, .. } = &s.what else { panic!("not a command") };
        assert_eq!((command.as_str(), folder.as_str(), *exit), ("make", "/x", Some(2)));
        assert_eq!((output.head.as_str(), *background), ("one\ntwo\n", false));
    }

    #[test]
    fn a_script_gives_way_to_what_happened_in_it() {
        let one = "const r = await tools.exec_command({cmd:\"make\"}); text(r.output);";
        // The command's own item is the script's step, also when it comes after the script has ended.
        for (late, kind) in [(false, "unknown"), (true, "unknown"), (true, "read")] {
            let mut item = ran("i", "make");
            item.1["item"]["parsed_cmd"][0]["type"] = kind.into();
            let mut all = vec![script("c", one), item, script_back("c", "part")];
            if late {
                all.swap(1, 2);
            }
            let b = read(&all);
            assert_eq!(b.steps.len(), 1, "{late}");
            assert_eq!((b.steps[0].id.as_str(), b.steps[0].took), ("c", Some(3.0)));
            let (What::Ran { output, .. } | What::Read { text: output, .. }) = &b.steps[0].what else {
                panic!("neither")
            };
            assert_eq!(output.head, "all\n");
        }
        // One with several commands stays as bookkeeping beside them.
        let b = read(&[
            script("c", "for (c of cs) tools.exec_command(c)"),
            ran("i", "a"),
            ran("j", "b"),
            script_back("c", ""),
        ]);
        assert_eq!((b.steps.len(), shown(&b).len()), (3, 2));
        // Without an item the script is all there is.
        let b = read(&[script("c", one), script_back("c", "out")]);
        assert!(matches!(&b.steps[0].what, What::Ran { output, .. } if output.head == "out"));
    }

    #[test]
    fn a_script_that_is_waited_for_is_one_step() {
        let waited = |id: &str, out: &str| {
            let out = json!([{"type": "input_text", "text": out}]);
            ("response_item", json!({"type": "function_call_output", "call_id": id, "output": out}))
        };
        let mut all = vec![
            script("c", "const r = await tools.exec_command({cmd:'make'}); text(r.output);"),
            waited("c", "Script running with cell ID 3\nWall time 10.0 seconds\nOutput:\none\n"),
            call("w", "wait", json!({"cell_id": "3"})),
            waited("w", "Script completed\nWall time 5.0 seconds\nOutput:\ntwo\n"),
        ];
        let b = read(&all);
        assert_eq!((b.steps.len(), b.steps[0].took), (1, Some(15.0)));
        assert!(matches!(&b.steps[0].what, What::Ran { output, background: false, .. } if output.head == "one\ntwo\n"));
        // What the finished command says of itself is not said again.
        all.insert(3, ran("i", "make"));
        let b = read(&all);
        assert_eq!((b.steps.len(), b.steps[0].took), (1, Some(3.0)));
        assert!(matches!(&b.steps[0].what, What::Ran { output, .. } if output.head == "all\n"));
    }

    #[test]
    fn an_agent_from_its_start_to_its_answer() {
        let mut b = read(&[
            call("c", "spawn_agent", json!({"message": "look", "agent_type": "explorer", "task_name": "look"})),
            item(json!({"type": "SubAgentActivity", "id": "c", "kind": "started", "agent_thread_id": CHILD,
                "agent_path": "/root/look"})),
            back("c", r#"{"task_name":"/root/look"}"#),
            message(
                "user",
                &format!(
                    "<subagent_notification>{}</subagent_notification>",
                    json!({"agent_path": "/root/look", "status": {"completed": "found"}})
                ),
            ),
        ]);
        assert_eq!(b.steps.len(), 2);
        let What::Agent { verb, kind, task, sessions, result, .. } = &b.steps[0].what else { panic!("not an agent") };
        assert_eq!((verb.as_str(), kind.as_str(), task.head.as_str()), ("started", "explorer", "look"));
        assert_eq!((sessions.as_slice(), result.head.as_str()), ([CHILD.to_string()].as_slice(), "found"));
        assert_eq!(b.steps[0].took, Some(3.0));
        assert!(
            matches!(&b.steps[1].what, What::Agent { verb, sessions, .. } if verb == "reported" && sessions.len() == 1)
        );
        b.know(vec![Other { id: CHILD.into(), name: "Ada".into(), model: "m".into(), ..Other::default() }]);
        b.name_agents(0);
        assert!(matches!(&b.steps[0].what, What::Agent { name, model, .. } if name == "Ada" && model == "m"));
    }

    #[test]
    fn older_logs_have_events_of_their_own() {
        let b = read(&[
            ("event_msg", json!({"type": "user_message", "message": "hi", "images": []})),
            ("event_msg", json!({"type": "agent_reasoning", "text": "hm"})),
            call("c", "shell", json!({"command": ["bash", "-lc", "ls"]})),
            ("event_msg", json!({"type": "exec_command_begin", "call_id": "c"})),
            (
                "event_msg",
                json!({"type": "exec_command_end", "call_id": "c", "command": ["bash", "-lc", "ls"],
                "aggregated_output": "a\n", "exit_code": 0, "duration": {"secs": 0, "nanos": 5}, "parsed_cmd": []}),
            ),
            back("c", r#"{"output":"a\n","metadata":{"exit_code":0,"duration_seconds":0.0}}"#),
            (
                "event_msg",
                json!({"type": "patch_apply_end", "call_id": "p", "success": false, "stderr": "no",
                "changes": {"a": {"type": "add", "content": "x\n"}}}),
            ),
            (
                "event_msg",
                json!({"type": "mcp_tool_call_end", "call_id": "m", "duration": {"secs": 1, "nanos": 0},
                "invocation": {"server": "s", "tool": "t", "arguments": {}}, "result": {"Err": "broken"}}),
            ),
            ("event_msg", json!({"type": "agent_message", "message": "done"})),
        ]);
        assert_eq!((b.steps.len(), b.turns.len()), (6, 1));
        assert!(matches!(&b.steps[2].what, What::Ran { exit: Some(0), .. }));
        assert_eq!((b.steps[3].status, b.steps[4].status), (Status::Failed, Status::Failed));
        assert!(matches!(&b.steps[4].what, What::Tool { output, .. } if output.head == "broken"));
        assert!(b.unknown.is_empty());
    }

    #[test]
    fn the_oldest_logs_have_bare_records() {
        let mut b = Builder::new(Who::Person, Keep::Some);
        b.line(0, br#"{"id":"x","timestamp":"2025-05-01T00:00:00Z","instructions":null}"#);
        b.line(9, br#"{"record_type":"state"}"#);
        b.line(20, br#"{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}"#);
        assert_eq!((shown(&b).len(), b.unknown.len(), b.turns.len()), (1, 0, 1));
    }

    #[test]
    fn what_is_not_known_or_broken_is_a_step_of_its_own() {
        let mut b = Builder::new(Who::Person, Keep::Some);
        let lines = [
            &br#"{"type":"event_msg","payload":{"type":"new_thing"}}"#[..],
            b"not json",
            b"[1, 2]",
            b"\xff\xfe",
            br#"{"type":"event_msg","payload":{"type":"item_completed","item":{"type":"Novel"}}}"#,
            br#"{"type":"response_item","payload":null}"#,
        ];
        for (n, line) in lines.into_iter().enumerate() {
            b.line(n as u64, line);
        }
        assert_eq!(b.steps.len(), 6);
        assert!(b.steps.iter().all(|s| matches!(s.what, What::Unknown { .. })));
        assert_eq!((b.unknown["event_msg/new_thing"], b.unknown["item novel"]), (1, 1));
    }

    #[test]
    fn what_a_fork_was_given_is_aside() {
        let b = read(&[
            ("session_meta", json!({"id": CHILD, "forked_from_id": THREAD, "cwd": "/x"})),
            ("event_msg", json!({"type": "task_started", "turn_id": "01990000-0000-7000-8000-00000000000a"})),
            message("assistant", "before"),
            ("event_msg", json!({"type": "task_started", "turn_id": "01990000-0002-7000-8000-00000000000b"})),
            message("assistant", "after"),
        ]);
        assert_eq!(shown(&b).iter().map(|s| s.aside).collect::<Vec<_>>(), [true, false]);
    }

    #[test]
    fn a_compaction_is_told_three_times() {
        let b = read(&[
            ("compacted", json!({"message": "summary"})),
            ("event_msg", json!({"type": "context_compacted"})),
            item(json!({"type": "ContextCompaction", "id": "k"})),
            ("compacted", json!({"message": ""})),
        ]);
        assert_eq!(b.steps.len(), 2);
        assert_eq!(b.steps[0].what, What::Compacted { text: "summary".into() });
    }

    #[test]
    fn counts_and_times() {
        let usage = json!({"input_tokens": 10, "cached_input_tokens": 4, "output_tokens": 3,
            "reasoning_output_tokens": 1, "total_tokens": 13});
        let b = read(&[(
            "event_msg",
            json!({"type": "token_count", "info": {"total_token_usage": usage,
            "last_token_usage": usage, "model_context_window": 100}}),
        )]);
        assert_eq!((b.totals().input, b.totals().window, b.tokens), (10, Some((13, 100)), Some(13)));
        assert_eq!(seconds("1970-01-02T00:00:01.500Z"), Some(86401.5));
        assert_eq!(seconds("2026-03-01T00:00:00Z"), Some(1_772_323_200.0));
        assert_eq!(seconds("é"), None);
    }
}
