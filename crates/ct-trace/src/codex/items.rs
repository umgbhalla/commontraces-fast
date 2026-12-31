//! Finished items, as steps. The databases and the rollouts have the same ones, written a little differently: here an
//! item's type starts with a small letter, and its fields may be aggregatedOutput or aggregated_output.

use std::borrow::Cow;

use serde::Deserialize;
use serde_json::Value;

use super::calls::{self, text};
use crate::text::{KEPT, hunks, one_line};
use crate::{Body, ChangeKind, FileChange, Hunk, Link, Picture, Question, Status, What, Who};

/// Of what tools gave back less is kept: a session can have twenty thousand of them.
const OUTPUT: usize = 6 * 1024;
/// The most lines of a diff that are kept of one file.
const LINES: usize = 400;

/// How much of long texts is kept: a part of them, or all.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Keep {
    #[default]
    Some,
    All,
}

impl Keep {
    pub fn said(self, text: &str) -> Body {
        // newer versions encrypt what agents tell each other, and only they can read it
        if text.len() > 80 && text.starts_with("gAAAA") && !text.contains(char::is_whitespace) {
            return Body::default();
        }
        Body::new(text, if self == Keep::All { usize::MAX } else { KEPT })
    }

    pub fn output(self, text: &str) -> Body {
        Body::new(text, if self == Keep::All { usize::MAX } else { OUTPUT })
    }

    fn lines(self) -> usize {
        if self == Keep::All { usize::MAX } else { LINES }
    }
}

/// What an item says, before it has a place among the steps.
pub struct Made {
    pub what: What,
    pub status: Status,
    pub took: Option<f64>,
    /// The base64 of its pictures, "" for one that is in a file.
    pub data: Vec<String>,
}

impl Made {
    pub fn new(what: What) -> Made {
        Made { what, status: Status::Done, took: None, data: vec![] }
    }
}

/// A field by its name with small letters and lines between them, or as JavaScript writes it.
pub fn field<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    if let Some(found) = v.get(name) {
        return Some(found);
    }
    let mut camel = String::new();
    for part in name.split('_') {
        let mut c = part.chars();
        match c.next() {
            Some(first) if !camel.is_empty() => camel.extend(first.to_uppercase().chain(c)),
            first => camel.extend(first.into_iter().chain(c)),
        }
    }
    v.get(camel)
}

fn word<'a>(v: &'a Value, name: &str) -> &'a str {
    field(v, name).and_then(Value::as_str).unwrap_or_default()
}

fn list<'a>(v: &'a Value, name: &str) -> impl Iterator<Item = &'a Value> {
    field(v, name).and_then(Value::as_array).into_iter().flatten()
}

fn status(word: &str) -> Status {
    match word {
        "failed" | "declined" | "errored" | "error" => Status::Failed,
        "in_progress" | "inProgress" | "running" => Status::Running,
        "interrupted" | "cancelled" | "canceled" => Status::Interrupted,
        _ => Status::Done,
    }
}

/// How long it took: {"secs": 1, "nanos": 2}, or milliseconds.
fn took(v: &Value) -> Option<f64> {
    if let Some(ms) = field(v, "duration_ms").and_then(Value::as_f64) {
        return Some(ms / 1000.0);
    }
    seconds(v.get("duration")?)
}

fn seconds(d: &Value) -> Option<f64> {
    Some(d.get("secs")?.as_f64()? + d.get("nanos").and_then(Value::as_f64).unwrap_or(0.0) / 1e9)
}

/// An item's type as the databases write it.
pub fn kind_of(v: &Value) -> String {
    let kind = text(v, "type");
    match (kind, text(v, "kind")) {
        ("Extension", "web.search") => return "webSearch".into(),
        ("Extension", "clock.sleep") => return "sleep".into(),
        ("Extension", "image_gen.generation") => return "imageGeneration".into(),
        ("Extension", other) => return format!("Extension {other}"),
        _ => {}
    }
    let mut c = kind.chars();
    c.next().into_iter().flat_map(char::to_lowercase).chain(c).collect()
}

/// A command that has ended. It is most of what there is, so it is read without making a Value of it, and the texts
/// that a rollout has two and three times of are passed over.
#[derive(Deserialize)]
pub struct Command<'a> {
    #[serde(borrow, default)]
    pub id: Cow<'a, str>,
    #[serde(default)]
    pub command: Value,
    #[serde(borrow, default)]
    cwd: Option<Cow<'a, str>>,
    #[serde(borrow, default, alias = "aggregatedOutput")]
    aggregated_output: Option<Cow<'a, str>>,
    #[serde(default, alias = "exitCode")]
    exit_code: Option<i64>,
    #[serde(borrow, default)]
    status: Option<Cow<'a, str>>,
    #[serde(default, alias = "durationMs")]
    duration_ms: Option<f64>,
    #[serde(default)]
    duration: Option<Value>,
    #[serde(default, alias = "commandActions")]
    parsed_cmd: Option<Vec<Value>>,
}

impl Command<'_> {
    pub fn made(&self, keep: Keep) -> Made {
        let command = calls::command(&self.command);
        let exit = self.exit_code;
        let output = self.aggregated_output.as_deref().unwrap_or_default();
        let state = match (self.status.as_deref(), exit) {
            // Codex writes completed or failed after the exit code; an older one wrote only the code.
            (None, Some(n)) if n != 0 => Status::Failed,
            (s, _) => status(s.unwrap_or_default()),
        };
        let look = self.parsed_cmd.as_deref().and_then(|a| looked(a, &command, exit, output, keep));
        let status = if look.is_some() { Status::Done } else { state };
        let what = look.unwrap_or_else(|| What::Ran {
            command,
            folder: self.cwd.as_deref().unwrap_or_default().into(),
            about: String::new(),
            exit,
            output: keep.output(output),
            errors: Body::default(),
            background: false,
        });
        let took = self.duration_ms.map(|ms| ms / 1000.0).or_else(|| seconds(self.duration.as_ref()?));
        Made { status, took, ..Made::new(what) }
    }
}

/// A command that only read, listed or searched files. None when it did anything else, or went wrong.
fn looked(actions: &[Value], command: &str, exit: Option<i64>, output: &str, keep: Keep) -> Option<What> {
    let kinds: Vec<&str> = actions.iter().map(|a| text(a, "type")).collect();
    let search = !kinds.is_empty() && kinds.iter().all(|k| *k == "search");
    let read = !kinds.is_empty() && kinds.iter().all(|k| matches!(*k, "read" | "listFiles" | "list_files" | "search"));
    // rg and grep say 1 when they found nothing.
    let nothing = search && exit == Some(1) && output.trim().is_empty();
    if !read || !(matches!(exit, Some(0) | None) || nothing) {
        return None;
    }
    let place = |a: &Value| match (text(a, "path"), text(a, "name")) {
        ("", name) => name.to_string(),
        (path, _) => path.to_string(),
    };
    if search {
        let queries: Vec<&str> = actions.iter().map(|a| text(a, "query")).filter(|q| !q.is_empty()).collect();
        let query = if queries.is_empty() { one_line(command, 300) } else { queries.join(", ") };
        let mut places: Vec<String> = actions.iter().map(place).filter(|p| !p.is_empty()).collect();
        places.dedup();
        let found = nothing.then_some(0);
        return Some(What::Searched { query, place: places.join(", "), found, text: keep.output(output) });
    }
    let mut paths: Vec<String> = vec![];
    for a in actions {
        let p = Some(place(a)).filter(|p| !p.is_empty()).unwrap_or_else(|| text(a, "query").into());
        if !p.is_empty() && !paths.contains(&p) {
            paths.push(p);
        }
    }
    if paths.is_empty() {
        paths.push(one_line(command, 300));
    }
    let lines = if actions.len() == 1 { part_of_a_file(command) } else { None };
    Some(What::Read { paths, lines, text: keep.output(output), pictures: vec![] })
}

/// The lines that sed -n '10,20p' prints: from which on, and how many.
fn part_of_a_file(command: &str) -> Option<(u64, u64)> {
    let range = command.strip_prefix("sed -n ")?.split_whitespace().next()?;
    let (a, b) = range.trim_matches(['\'', '"']).strip_suffix('p')?.split_once(',')?;
    let (a, b): (u64, u64) = (a.parse().ok()?, b.parse().ok()?);
    Some((a, b.checked_sub(a)? + 1))
}

/// An item as one step, or None for a type that isn't known. A command that has ended is read by Command.
pub fn made(kind: &str, v: &Value, who: Who, keep: Keep) -> Option<Made> {
    Some(match kind {
        "reasoning" => {
            let parts = list(v, "summary_text").chain(list(v, "summary"));
            let mut all: Vec<&str> = parts.filter_map(Value::as_str).collect();
            all.extend(list(v, "raw_content").chain(list(v, "content")).filter_map(Value::as_str));
            Made::new(What::Thought { text: keep.said(&all.join("\n\n")) })
        }
        "commandExecution" => Command::deserialize(v).ok()?.made(keep),
        "agentMessage" => {
            let said = Some(text(v, "text").to_string()).filter(|t| !t.is_empty());
            let said = said.unwrap_or_else(|| parts(v.get("content")).0);
            Made::new(What::Said { who: Who::Agent, text: keep.said(&said), pictures: vec![] })
        }
        "userMessage" => {
            let (said, pictures, data) = parts(v.get("content"));
            Made { data, ..Made::new(person(&said, pictures, who, keep)) }
        }
        "subAgentActivity" => {
            let path = word(v, "agent_path");
            let verb = match text(v, "kind") {
                "started" => "started",
                "completed" => "reported",
                "interrupted" => "stopped",
                _ => "messaged",
            };
            Made::new(What::Agent {
                verb: verb.into(),
                name: path.into(),
                kind: String::new(),
                task: Body::default(),
                model: word(v, "model").into(),
                sessions: Some(word(v, "agent_thread_id").to_string()).filter(|s| !s.is_empty()).into_iter().collect(),
                result: Body::default(),
            })
        }
        "collabAgentToolCall" => {
            let verb = agent_verb(text(v, "tool")).unwrap_or("messaged");
            let result: Vec<String> = match field(v, "agents_states") {
                Some(Value::Object(all)) => {
                    all.values().map(|a| text(a, "message").to_string()).filter(|m| !m.is_empty()).collect()
                }
                _ => vec![],
            };
            let ids = list(v, "receiver_thread_ids").filter_map(Value::as_str).map(String::from);
            let what = What::Agent {
                verb: verb.into(),
                name: String::new(),
                kind: String::new(),
                task: keep.said(text(v, "prompt")),
                model: text(v, "model").into(),
                sessions: ids.collect(),
                result: keep.said(&result.join("\n\n")),
            };
            Made { status: status(text(v, "status")), ..Made::new(what) }
        }
        "fileChange" => {
            let said = if text(v, "status") == "completed" { "" } else { text(v, "stderr") };
            let what = What::Edited { files: changes(v.get("changes"), keep), said: keep.output(said) };
            Made { status: status(text(v, "status")), ..Made::new(what) }
        }
        "mcpToolCall" => {
            let result = v.get("result").filter(|r| !r.is_null());
            let error = v.get("error").map(|e| e.as_str().unwrap_or_else(|| text(e, "message")));
            let (output, pictures, data) = tool_result(result, error.unwrap_or_default());
            let what = What::Tool {
                server: text(v, "server").into(),
                name: text(v, "tool").into(),
                input: keep.output(&written(v.get("arguments"))),
                output: keep.output(&output),
                pictures,
            };
            let failed = result.and_then(|r| field(r, "is_error")).and_then(Value::as_bool) == Some(true);
            let status = if failed { Status::Failed } else { status(text(v, "status")) };
            Made { status, took: took(v), data, ..Made::new(what) }
        }
        "webSearch" => Made::new(web(v, keep)),
        "functionCallOutput" | "dynamicToolCall" => {
            let (mut output, pictures, data) = parts(field(v, "output").or_else(|| field(v, "content_items")));
            if output.is_empty() {
                output = written(field(v, "error"));
            }
            let what = What::Tool {
                server: text(v, "namespace").into(),
                name: Some(text(v, "name")).filter(|n| !n.is_empty()).unwrap_or(text(v, "tool")).into(),
                input: keep.output(&written(v.get("arguments"))),
                output: keep.output(&output),
                pictures,
            };
            let failed = v.get("success").and_then(Value::as_bool) == Some(false);
            let status = if failed { Status::Failed } else { status(text(v, "status")) };
            Made { status, took: took(v), data, ..Made::new(what) }
        }
        "imageView" => Made::new(viewed(text(v, "path"))),
        "imageGeneration" => {
            let data = text(v, "result").to_string();
            let path = word(v, "saved_path");
            let picture = Picture {
                kind: "image/png".into(),
                bytes: Some(size(&data)).filter(|n| *n > 0),
                path: Some(path.to_string()).filter(|p| !p.is_empty()),
            };
            let failure = v.get("failure").filter(|f| !f.is_null());
            let what = What::Tool {
                server: String::new(),
                name: "image generation".into(),
                input: keep.output(word(v, "revised_prompt")),
                output: keep.output(&written(failure)),
                pictures: vec![picture],
            };
            let status = if failure.is_some() { Status::Failed } else { status(text(v, "status")) };
            Made { status, data: vec![data], ..Made::new(what) }
        }
        "sleep" => {
            let took = took(v);
            let text = took.map_or(String::new(), |s| format!("{s} s"));
            Made { took, ..Made::new(What::Note { kind: "slept".into(), text: text.as_str().into() }) }
        }
        "contextCompaction" => Made::new(What::Compacted { text: Body::default() }),
        "plan" => Made::new(What::Plan { items: vec![], text: keep.said(text(v, "text")) }),
        "enteredReviewMode" => {
            let review = Some(text(v, "review")).filter(|r| !r.is_empty()).unwrap_or(word(v, "user_facing_hint"));
            Made::new(What::Note { kind: "review started".into(), text: keep.said(review) })
        }
        "exitedReviewMode" => {
            let review = Some(text(v, "review").to_string()).filter(|r| !r.is_empty());
            let review = review.unwrap_or_else(|| field(v, "review_output").map_or(String::new(), findings));
            Made::new(What::Note { kind: "review".into(), text: keep.said(&review) })
        }
        "hookPrompt" => {
            let all: Vec<&str> = list(v, "fragments").map(|f| text(f, "text")).collect();
            Made::new(What::Context { kind: "hook".into(), text: keep.said(&all.join("\n")) })
        }
        _ => return None,
    })
}

/// The questions an agent's message may carry.
pub fn asked(v: &Value) -> Option<What> {
    let (questions, _) = calls::questions(v);
    (!questions.is_empty()).then_some(What::Asked { questions })
}

/// What a tool for other agents does with them.
pub fn agent_verb(tool: &str) -> Option<&'static str> {
    Some(match tool {
        "spawn_agent" | "spawnAgent" | "spawn" | "resume_agent" | "resumeAgent" => "started",
        "send_input" | "sendInput" | "send_message" | "sendMessage" | "followup_task" | "followupTask" => "messaged",
        "wait" | "wait_agent" => "waited",
        "close_agent" | "closeAgent" | "interrupt_agent" | "interruptAgent" => "stopped",
        _ => return None,
    })
}

/// A message that came in the person's place in the talk: from them, or from the harness around them.
fn person(said: &str, pictures: Vec<Picture>, who: Who, keep: Keep) -> What {
    match context_kind(said).filter(|_| pictures.is_empty()) {
        Some(kind) => What::Context { kind, text: keep.said(said) },
        None => What::Said { who, text: keep.said(said), pictures },
    }
}

/// Tags that Codex puts around what it says in the person's place. Another tag may well be theirs.
const TAGS: [&str; 25] = [
    "app-context",
    "apps_instructions",
    "codex_internal_context",
    "collaboration_mode",
    "command_sessions",
    "context_window",
    "context_window_reminder",
    "environment_context",
    "hook_prompt",
    "INSTRUCTIONS",
    "model_instructions",
    "model_switch",
    "multi_agent_mode",
    "multi_agent_role",
    "permissions",
    "personality_spec",
    "plugins_instructions",
    "realtime_conversation",
    "recommended_plugins",
    "skill",
    "skills_instructions",
    "subagent_notification",
    "tools",
    "turn_aborted",
    "user_instructions",
];

/// What kind of context a text is, when the harness wrote it: one or two words.
pub fn context_kind(said: &str) -> Option<String> {
    let said = said.trim_start();
    if said.starts_with("# AGENTS.md instructions") {
        return Some("instructions".into());
    }
    let tag = tag_of(said)?;
    TAGS.contains(&tag).then(|| tag.to_lowercase().replace(['_', '-'], " "))
}

/// The tag a text starts with.
pub fn tag_of(said: &str) -> Option<&str> {
    let rest = said.trim_start().strip_prefix('<')?;
    let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')?;
    (end > 0 && rest[end..].starts_with(['>', ' ', '\n'])).then(|| &rest[..end])
}

/// The text in the parts of a message or an output, its pictures, and what those are made of.
pub fn parts(content: Option<&Value>) -> (String, Vec<Picture>, Vec<String>) {
    let (mut said, mut pictures, mut data) = (String::new(), vec![], vec![]);
    let all = match content {
        Some(Value::String(s)) => return (s.clone(), pictures, data),
        Some(Value::Array(all)) => all.as_slice(),
        _ => &[],
    };
    for part in all {
        let kind = text(part, "type").to_lowercase().replace('_', "");
        match kind.as_str() {
            "image" | "inputimage" => {
                let url =
                    ["image_url", "imageUrl", "url", "data"].iter().map(|k| text(part, k)).find(|u| !u.is_empty());
                let (mut picture, bytes) = image(url.unwrap_or_default());
                if let Some(kind) = field(part, "mime_type").and_then(Value::as_str) {
                    picture.kind = kind.into();
                }
                pictures.push(picture);
                data.push(bytes);
            }
            "localimage" => {
                pictures.push(Picture { path: Some(text(part, "path").into()), ..Picture::default() });
                data.push(String::new());
            }
            "encryptedcontent" => add(&mut said, "(encrypted: only the agents can read it)"),
            _ => {
                let t = text(part, "text");
                // <image name=...> and </image> only stand around a picture.
                if !(t.starts_with("<image") || t.trim() == "</image>") {
                    add(&mut said, t);
                }
                if kind == "skill" || kind == "mention" {
                    add(&mut said, &format!("[{}]({})", text(part, "name"), text(part, "path")));
                }
            }
        }
    }
    (said, pictures, data)
}

fn add(said: &mut String, more: &str) {
    if !said.is_empty() && !more.is_empty() && !said.ends_with('\n') {
        said.push('\n');
    }
    said.push_str(more);
}

/// A picture given as data:image/png;base64,... or as an address, or as base64 alone.
fn image(url: &str) -> (Picture, String) {
    if let Some((kind, data)) = url.strip_prefix("data:").and_then(|u| u.split_once(";base64,")) {
        let picture = Picture { kind: kind.into(), bytes: Some(size(data)), path: None };
        return (picture, data.into());
    }
    if url.contains("://") {
        return (Picture { path: Some(url.into()), ..Picture::default() }, String::new());
    }
    (Picture { bytes: Some(size(url)), ..Picture::default() }, url.into())
}

/// How many bytes this much base64 is.
fn size(data: &str) -> u64 {
    (data.trim_end_matches('=').len() * 3 / 4) as u64
}

/// A picture that was looked at.
pub fn viewed(path: &str) -> What {
    let picture = Picture { path: Some(path.into()), ..Picture::default() };
    What::Read { paths: vec![path.into()], lines: None, text: Body::default(), pictures: vec![picture] }
}

/// JSON as text, a text as it is.
pub fn written(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
    }
}

/// What a tool of an MCP server gave: {"content": [...]}, in older logs inside Ok or Err.
fn tool_result(result: Option<&Value>, error: &str) -> (String, Vec<Picture>, Vec<String>) {
    let Some(result) = result else { return (error.into(), vec![], vec![]) };
    let result = result.get("Ok").unwrap_or(result);
    let (mut said, pictures, data) = parts(result.get("content"));
    if said.is_empty() && pictures.is_empty() {
        let other = field(result, "structured_content").filter(|v| !v.is_null()).or_else(|| result.get("Err"));
        said = written(other.or(Some(result).filter(|r| r.get("content").is_none())));
    }
    add(&mut said, error);
    (said, pictures, data)
}

/// The files of a change: a list with path, kind and diff, or a map from paths to what was done.
pub fn changes(v: Option<&Value>, keep: Keep) -> Vec<FileChange> {
    let one = |path: &str, about: &Value, diff: &str, content: &str| {
        let kind = match text(about, "type") {
            "add" => ChangeKind::Added,
            "delete" => ChangeKind::Deleted,
            _ => ChangeKind::Changed,
        };
        let moved = field(about, "move_path").and_then(Value::as_str).map(String::from);
        let content = if content.is_empty() { diff } else { content };
        // What was added or deleted is given whole, and may itself look like a diff.
        let is_diff = kind == ChangeKind::Changed || content.starts_with("@@ -");
        let mut found = if is_diff { hunks(diff) } else { vec![] };
        if found.is_empty() && !content.is_empty() {
            found = whole(content, kind);
        }
        let mut file = FileChange { path: path.into(), moved, kind, hunks: found, ..FileChange::default() };
        calls::count(&mut file);
        shorten(&mut file, keep.lines());
        file
    };
    match v {
        Some(Value::Array(all)) => {
            let null = Value::Null;
            all.iter().map(|c| one(text(c, "path"), c.get("kind").unwrap_or(&null), text(c, "diff"), "")).collect()
        }
        Some(Value::Object(all)) => {
            all.iter().map(|(path, c)| one(path, c, word(c, "unified_diff"), text(c, "content"))).collect()
        }
        _ => vec![],
    }
}

/// A file that was added or deleted is given as it was, without signs.
fn whole(content: &str, kind: ChangeKind) -> Vec<Hunk> {
    let (sign, old, new) = match kind {
        ChangeKind::Added => ('+', None, Some(1)),
        ChangeKind::Deleted => ('-', Some(1), None),
        ChangeKind::Changed => (' ', None, None),
    };
    vec![Hunk { old, new, lines: content.lines().map(|l| (sign, l.into())).collect() }]
}

fn shorten(file: &mut FileChange, most: usize) {
    let mut left = most;
    file.hunks.retain_mut(|h| {
        let keep = h.lines.len().min(left);
        file.cut |= keep < h.lines.len();
        h.lines.truncate(keep);
        left -= keep;
        keep > 0
    });
}

/// A search of the web or a page that was opened, finished or as it was asked for.
pub fn web(v: &Value, keep: Keep) -> What {
    let null = Value::Null;
    let action = v.get("action").unwrap_or(&null);
    let queries: Vec<&str> = list(action, "queries").filter_map(Value::as_str).collect();
    let (url, pattern) = (text(action, "url"), text(action, "pattern"));
    let query = match (url, pattern) {
        ("", "") => [text(action, "query"), text(v, "query")].into_iter().find(|q| !q.is_empty()).unwrap_or_default(),
        ("", p) => p,
        (u, _) => u,
    };
    let query =
        if query.is_empty() || (url.is_empty() && queries.len() > 1) { queries.join(", ") } else { query.into() };
    let results = list(v, "results").map(|r| Link {
        title: one_line(text(r, "title"), 300),
        url: text(r, "url").into(),
        text: one_line(text(r, "snippet"), if keep == Keep::All { usize::MAX } else { 300 }),
    });
    let text = if url.is_empty() || pattern.is_empty() { Body::default() } else { keep.output(pattern) };
    What::Web { query, results: results.collect(), text }
}

/// What a review found, as Markdown.
fn findings(v: &Value) -> String {
    let mut out = text(v, "overall_explanation").to_string();
    for f in list(v, "findings") {
        let place = f.get("code_location");
        let path = place.map(|p| text(p, "absolute_file_path")).unwrap_or_default();
        let line =
            place.and_then(|p| p.get("line_range")?.get("start")?.as_u64()).map_or(String::new(), |n| n.to_string());
        out.push_str(&format!("\n\n- **{}** {path}:{line}\n  {}", text(f, "title"), text(f, "body")));
    }
    out
}

/// The text of a question that was put to somebody, for one who only has room for a line.
pub fn answered(questions: &mut [Question], ids: &[String], out: &str) {
    for (q, id) in questions.iter_mut().zip(ids) {
        q.answers = calls::answers(out, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn one(v: Value) -> Made {
        made(&kind_of(&v), &v, Who::Person, Keep::Some).unwrap()
    }

    #[test]
    fn commands_from_the_database_and_from_the_rollout_are_the_same() {
        let a = one(json!({"type": "commandExecution", "id": "c", "command": "/bin/zsh -lc 'cargo test'", "cwd": "/x",
            "aggregatedOutput": "no\n", "exitCode": 101, "status": "failed", "durationMs": 1500,
            "commandActions": [{"type": "unknown", "command": "cargo test"}]}));
        let b = one(json!({"type": "CommandExecution", "id": "c", "command": ["/bin/zsh", "-lc", "cargo test"],
            "cwd": "/x", "aggregated_output": "no\n", "stdout": "no\n", "exit_code": 101, "status": "failed",
            "duration": {"secs": 1, "nanos": 500_000_000}, "parsed_cmd": [{"type": "unknown", "cmd": "cargo test"}]}));
        assert_eq!((&a.what, a.status, a.took), (&b.what, b.status, b.took));
        assert_eq!((a.status, a.took), (Status::Failed, Some(1.5)));
        assert!(matches!(a.what, What::Ran { command, exit: Some(101), .. } if command == "cargo test"));
    }

    #[test]
    fn a_command_that_only_looked() {
        let run = |actions: Value, command: &str, exit: i64, out: &str| {
            one(json!({"type": "commandExecution", "id": "c", "command": command, "exitCode": exit,
                "status": if exit == 0 { "completed" } else { "failed" }, "aggregatedOutput": out,
                "commandActions": actions}))
        };
        let read = json!([{"type": "read", "command": "sed", "name": "a.rs", "path": "src/a.rs"}]);
        let m = run(read.clone(), "sed -n '10,20p' src/a.rs", 0, "x");
        assert!(matches!(m.what, What::Read { lines: Some((10, 11)), ref paths, .. } if paths == &["src/a.rs"]));
        assert!(matches!(run(read, "cat src/a.rs", 1, "no such file").what, What::Ran { exit: Some(1), .. }));
        let search = json!([{"type": "search", "command": "rg x", "query": "x", "path": null}]);
        let m = run(search, "rg x", 1, "");
        assert!(matches!(m.what, What::Searched { found: Some(0), .. }));
        assert_eq!(m.status, Status::Done);
        let both = json!([{"type": "read", "name": "a", "path": "a"}, {"type": "unknown", "command": "rm a"}]);
        assert!(matches!(run(both, "cat a && rm a", 0, "").what, What::Ran { .. }));
    }

    #[test]
    fn changes_of_files() {
        let a = one(json!({"type": "fileChange", "id": "f", "status": "completed", "changes": [
            {"path": "a", "kind": {"type": "update", "move_path": null}, "diff": "@@ -3 +3 @@\n-x\n+y\n"},
            {"path": "b", "kind": {"type": "add"}, "diff": "@@ no hunk\n+n"},
            {"path": "c", "kind": {"type": "add"}, "diff": "one\ntwo\n"}]}));
        let What::Edited { files, .. } = a.what else { panic!("not an edit") };
        assert_eq!((files[0].added, files[0].removed, files[0].hunks[0].old), (1, 1, Some(3)));
        assert_eq!((files[2].kind, files[2].added, files[2].hunks[0].new), (ChangeKind::Added, 2, Some(1)));
        let b = one(json!({"type": "FileChange", "id": "f", "status": "completed", "changes": {
            "a": {"type": "update", "unified_diff": "@@ -3 +3 @@\n-x\n+y\n", "move_path": "z"},
            "d": {"type": "delete", "content": "gone\n"}}}));
        let What::Edited { files, .. } = b.what else { panic!("not an edit") };
        assert_eq!((files[0].moved.as_deref(), files[1].removed), (Some("z"), 1));
    }

    #[test]
    fn who_said_it() {
        let say =
            |t: &str| one(json!({"type": "userMessage", "id": "u", "content": [{"type": "text", "text": t}]})).what;
        assert!(matches!(say("fix it"), What::Said { who: Who::Person, .. }));
        assert!(matches!(say("<div> is broken"), What::Said { .. }));
        assert!(matches!(say("<environment_context>\n</environment_context>"),
            What::Context { kind, .. } if kind == "environment context"));
        assert!(matches!(say("# AGENTS.md instructions for /x"), What::Context { .. }));
    }

    #[test]
    fn a_picture_keeps_its_size_and_not_its_bytes() {
        let m = one(json!({"type": "imageGeneration", "id": "i", "status": "completed", "result": "QUJD",
            "savedPath": "/p.png", "revisedPrompt": "a cat"}));
        let What::Tool { pictures, .. } = m.what else { panic!("not a tool") };
        assert_eq!((pictures[0].bytes, pictures[0].path.as_deref()), (Some(3), Some("/p.png")));
        let (said, pictures, data) = parts(Some(&json!([{"type": "input_text", "text": "see"},
            {"type": "input_image", "image_url": "data:image/jpeg;base64,QUI="}])));
        assert_eq!((said.as_str(), pictures[0].bytes, pictures[0].kind.as_str()), ("see", Some(2), "image/jpeg"));
        assert_eq!(data, ["QUI="]);
    }
}
