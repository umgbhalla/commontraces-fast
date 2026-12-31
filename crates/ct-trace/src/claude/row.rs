//! One line of a session's log, taken apart. This is the part that many threads do at once: nothing here knows of any
//! other line.

use serde_json::Value;

use super::json::{any, key, list, n, s, tagged, time, yes};
use super::tools;
use crate::text::{Body, one_line};
use crate::{FileChange, Picture, Status, What, Who};

/// Types of rows that are only the harness's own notes.
const NOTES: &[&str] = &[
    "agent-name",
    "ai-title",
    "api-request",
    "api-request-blob",
    "api-request-route",
    "api-request-shape",
    "artifact-autoreact-ledger",
    "artifact-comment-monitor",
    "atis-latch",
    "bridge-session",
    "call-started",
    "continued-in",
    "cost-state",
    "custom-title",
    "data-flow-incomplete",
    "data-flow-records",
    "derived-from",
    "file-history-delta",
    "file-history-snapshot",
    "fork-context-ref",
    "frame-link",
    "last-prompt",
    "mode",
    "permission-mode",
    "pr-link",
    "queue-operation",
    "relocated",
    "repl-mode",
    "session-owner",
    "summary",
    "tag",
    "tools-used",
    "worktree-state",
];

/// A line, with what can be said of it alone.
#[derive(Default)]
pub struct Rec {
    pub at: u64,
    pub len: u64,
    /// "" for rows that aren't part of the tree.
    pub uuid: String,
    pub parent: Option<u64>,
    pub logical: Option<u64>,
    pub when: Option<f64>,
    /// In a sidechain.
    pub side: bool,
    /// It came while the agent was at work.
    pub queued: bool,
    pub model: String,
    pub parts: Vec<Piece>,
    /// The API answer this is a part of, and what that took.
    pub usage: Option<(u64, Usage)>,
    /// How the turn stands after this row, when the row says so.
    pub turn: Option<(Status, String)>,
    pub unknown: Vec<String>,
}

#[derive(Clone, Copy, Default)]
pub struct Usage {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub thinking: u64,
}

pub enum Piece {
    /// A whole step. asked: it begins a turn.
    Step {
        what: What,
        asked: bool,
        status: Status,
        took: Option<f64>,
    },
    Call {
        id: String,
        name: String,
        what: Box<What>,
        input: Value,
    },
    Result(Box<Outcome>),
    /// How long the turn took.
    Took(f64),
    Cost(f64),
    /// What became of commands and agents that had gone on by themselves.
    Told(Told),
    /// Results of REPL calls that came later.
    Evals(Vec<Eval>),
}

pub struct Told {
    pub call: String,
    pub status: Status,
    pub exit: Option<i64>,
    pub result: Body,
}

pub struct Eval {
    pub id: u64,
    pub status: Status,
    pub took: Option<f64>,
    pub text: Body,
}

/// What came back from a tool.
#[derive(Default)]
pub struct Outcome {
    pub call: String,
    pub text: Body,
    pub error: bool,
    pub stopped: bool,
    pub exit: Option<i64>,
    pub out: Option<Body>,
    pub err: Option<Body>,
    /// The text of a file that was read, as it is in the file.
    pub file: Option<Body>,
    pub files: Vec<FileChange>,
    /// The files a command changed.
    pub edits: Vec<FileChange>,
    pub pictures: Vec<Picture>,
    pub took: Option<f64>,
    pub evals: Vec<Eval>,
    /// The rest of toolUseResult, without the long texts above.
    pub more: Value,
    pub most: usize,
}

impl Outcome {
    pub fn status(&self) -> Status {
        match (self.stopped, self.error) {
            (true, _) => Status::Interrupted,
            (_, true) => Status::Failed,
            _ => Status::Done,
        }
    }
}

/// Take a line apart. Every text in it is kept up to this many bytes. A line that isn't JSON becomes Unknown.
pub fn parse(line: &[u8], at: u64, most: usize) -> Rec {
    let mut rec = Rec { at, len: line.len() as u64, ..Rec::default() };
    if let Some(kind) = note_type(line)
        && kind != "cost-state"
    {
        rec.parts.push(note(kind));
        return rec;
    }
    match serde_json::from_slice::<Value>(line) {
        Ok(v) if v.is_object() => fill(&mut rec, v, most),
        _ => {
            let text = String::from_utf8_lossy(line);
            rec.unknown("not JSON", Body::new(&text, most.min(1000)));
        }
    }
    rec
}

/// A row that was read already.
pub fn of_value(v: Value, most: usize) -> Rec {
    let mut rec = Rec::default();
    fill(&mut rec, v, most);
    rec
}

/// Most notes say their type first, and some are large: those needn't be read.
fn note_type(line: &[u8]) -> Option<&'static str> {
    let rest = line.strip_prefix(b"{\"type\":\"")?;
    let end = memchr::memchr(b'"', &rest[..rest.len().min(40)])?;
    NOTES.iter().find(|t| t.as_bytes() == &rest[..end]).copied()
}

fn note(kind: &str) -> Piece {
    step(What::Bookkeeping { kind: kind.into() })
}

fn step(what: What) -> Piece {
    Piece::Step { what, asked: false, status: Status::Done, took: None }
}

fn context(kind: &str, text: Body) -> Piece {
    step(What::Context { kind: kind.into(), text })
}

fn happened(kind: &str, text: Body, status: Status) -> Piece {
    Piece::Step { what: What::Note { kind: kind.into(), text }, asked: false, status, took: None }
}

impl Rec {
    fn unknown(&mut self, kind: &str, text: Body) {
        self.unknown.push(kind.into());
        self.parts.push(step(What::Unknown { kind: kind.into(), text }));
    }
}

fn fill(rec: &mut Rec, mut v: Value, most: usize) {
    let v = &mut v;
    let kind = s(v, "type").to_string();
    rec.uuid = s(v, "uuid").into();
    rec.parent = v.get("parentUuid").and_then(Value::as_str).map(key);
    rec.logical = v.get("logicalParentUuid").and_then(Value::as_str).map(key);
    rec.when = time(s(v, "timestamp"));
    rec.side = yes(v, "isSidechain");
    match kind.as_str() {
        "user" => user(rec, v, most),
        "assistant" => assistant(rec, v, most),
        "system" => system(rec, v, most),
        "attachment" => attachment(rec, v, most),
        "progress" => rec.parts.push(note("progress")),
        "cost-state" => {
            rec.parts.push(note(&kind));
            rec.parts.extend(v.get("totalCostUSD").and_then(Value::as_f64).map(Piece::Cost));
        }
        k if NOTES.contains(&k) => rec.parts.push(note(k)),
        k => rec.unknown(if k.is_empty() { "no type" } else { k }, Body::new(&v.to_string(), most.min(4000))),
    }
}

fn assistant(rec: &mut Rec, v: &Value, most: usize) {
    let m = v.get("message").unwrap_or(&Value::Null);
    let model = s(m, "model");
    if model != "<synthetic>" {
        rec.model = model.into();
    }
    if let (Some(u), id) = (m.get("usage"), any(m, &["id"]))
        && !id.is_empty()
        && !rec.model.is_empty()
    {
        rec.usage = Some((key(id), usage(u)));
    }
    let failed = yes(v, "isApiErrorMessage");
    match s(m, "stop_reason") {
        _ if failed => rec.turn = Some((Status::Failed, String::new())),
        "end_turn" => rec.turn = Some((Status::Done, String::new())),
        "refusal" => rec.turn = Some((Status::Failed, "the model refused".into())),
        _ => {}
    }
    let folder = s(v, "cwd");
    let content = m.get("content").unwrap_or(&Value::Null);
    if let Value::String(text) = content {
        rec.parts.push(said(Who::Agent, text, vec![], false, most));
    }
    for b in content.as_array().map_or(&[][..], Vec::as_slice) {
        match s(b, "type") {
            "text" if failed => {
                let text = s(b, "text");
                rec.turn = Some((Status::Failed, one_line(text, 300)));
                rec.parts.push(happened("api error", Body::new(text, most), Status::Failed));
            }
            "text" => rec.parts.push(said(Who::Agent, s(b, "text"), vec![], false, most)),
            "thinking" => rec.parts.push(step(What::Thought { text: Body::new(s(b, "thinking"), most) })),
            "redacted_thinking" => rec.parts.push(step(What::Thought { text: Body::default() })),
            "tool_use" | "server_tool_use" | "mcp_tool_use" => rec.parts.push(called(b, folder, most)),
            t if t.ends_with("_tool_result") => {
                rec.parts.push(Piece::Result(Box::new(outcome(b, Value::Null, most))));
            }
            "fallback" => rec.parts.push(happened("model switched", Body::default(), Status::Done)),
            t => rec.unknown(&format!("block {t}"), Body::new(&b.to_string(), most.min(4000))),
        }
    }
}

fn called(b: &Value, folder: &str, most: usize) -> Piece {
    let name = s(b, "name");
    let input = b.get("input").unwrap_or(&Value::Null);
    let what = Box::new(tools::call(name, input, folder, most));
    // only these need their input again when the result is there
    let input = if name.starts_with("Task") { input.clone() } else { Value::Null };
    Piece::Call { id: s(b, "id").into(), name: name.into(), what, input }
}

fn usage(u: &Value) -> Usage {
    let of = |k| n(u, k).unwrap_or(0);
    let cached = of("cache_read_input_tokens");
    Usage {
        input: of("input_tokens") + of("cache_creation_input_tokens") + cached,
        cached,
        output: of("output_tokens"),
        thinking: u.get("output_tokens_details").and_then(|d| n(d, "thinking_tokens")).unwrap_or(0),
    }
}

fn said(who: Who, text: &str, pictures: Vec<Picture>, asked: bool, most: usize) -> Piece {
    Piece::Step {
        what: What::Said { who, text: Body::new(text, most), pictures },
        asked,
        status: Status::Done,
        took: None,
    }
}

fn user(rec: &mut Rec, v: &mut Value, most: usize) {
    let mut more = v.get_mut("toolUseResult").map_or(Value::Null, Value::take);
    let v = &*v;
    let content = v.get("message").and_then(|m| m.get("content")).unwrap_or(&Value::Null);
    let from = From::of(v);
    if let Value::String(text) = content {
        return person(rec, text, vec![], &from, most);
    }
    let blocks = content.as_array().map_or(&[][..], Vec::as_slice);
    let mut pictures: Vec<Picture> = blocks.iter().filter_map(picture).collect();
    let texts = blocks.iter().filter(|b| s(b, "type") == "text").count();
    let mut left = texts;
    for b in blocks {
        match s(b, "type") {
            "text" => {
                left -= 1;
                // the pictures go with the last text, which is what was typed under them
                let with = if left == 0 { std::mem::take(&mut pictures) } else { vec![] };
                person(rec, s(b, "text"), with, &from, most);
            }
            "tool_result" => rec.parts.push(Piece::Result(Box::new(outcome(b, more.take(), most)))),
            "image" | "document" => {}
            t => rec.unknown(&format!("block {t}"), Body::new(&b.to_string(), most.min(4000))),
        }
    }
    if texts == 0 && !pictures.is_empty() {
        person(rec, "", pictures, &from, most);
    }
}

/// Who a user row is from. Much of what is in user rows nobody typed.
struct From {
    who: Who,
    /// The harness wrote it.
    harness: bool,
    summary: bool,
}

impl From {
    fn of(v: &Value) -> From {
        let origin = v.get("origin").map_or("", |o| s(o, "kind"));
        let turn = s(v, "turnOrigin");
        let meta = yes(v, "isMeta");
        // isMeta is also set on what other sessions and schedules ask, and that is what the turn is about
        let other =
            matches!(origin, "peer" | "coordinator") || (turn == "scheduled" && s(v, "promptSource") == "system");
        let program =
            yes(v, "isSidechain") || matches!(turn, "sdk" | "host_synthetic") || !matches!(origin, "" | "human");
        From {
            who: if other || (origin != "human" && program) { Who::Other } else { Who::Person },
            harness: (meta && !other) || matches!(origin, "task-notification" | "auto-continuation"),
            summary: yes(v, "isCompactSummary"),
        }
    }
}

/// The blocks the harness puts into user rows, by how they begin, and what to call them.
const PUT_IN: &[(&str, &str)] = &[
    ("<local-command-stdout>", "command output"),
    ("<local-command-stderr>", "command output"),
    ("<bash-stdout>", "command output"),
    ("<bash-stderr>", "command output"),
    ("<local-command-caveat>", "caveat"),
    ("Caveat: The messages below", "caveat"),
    ("<fork-boilerplate>", "fork"),
    ("<ci-monitor-event>", "event"),
    ("<side-sessions-event>", "event"),
    ("<user-prompt-submit-hook>", "hook"),
    ("[Image: ", "picture"),
];

/// A text of a user row: what the person said, what they did, or what the harness put in.
fn person(rec: &mut Rec, text: &str, pictures: Vec<Picture>, from: &From, most: usize) {
    let body = |t: &str| Body::new(t, most);
    let mut rest = text.trim_start();
    if from.summary {
        rec.parts.push(step(What::Compacted { text: body(rest) }));
        return;
    }
    if rest.starts_with("<task-notification>") {
        rec.parts.push(context("notification", body(rest)));
        rec.parts.push(Piece::Told(told(rest, most)));
        return;
    }
    // reminders stand before what was typed, in the same text
    while let Some(end) = rest.strip_prefix("<system-reminder>").and_then(|r| r.find("</system-reminder>")) {
        let end = "<system-reminder>".len() + end + "</system-reminder>".len();
        rec.parts.push(context("reminder", body(&rest[..end])));
        rest = rest[end..].trim_start();
        if rest.is_empty() && pictures.is_empty() {
            return;
        }
    }
    if from.harness {
        let kind = PUT_IN.iter().find(|(t, _)| rest.starts_with(t)).map_or("harness", |(_, k)| k);
        let kind = if rest.starts_with("<command-") { "skill" } else { kind };
        rec.parts.push(context(kind, body(rest)));
    } else if let Some((_, kind)) = PUT_IN.iter().find(|(t, _)| rest.starts_with(t)) {
        rec.parts.push(context(kind, body(rest)));
    } else if rest.starts_with("[Request interrupted by user") {
        rec.turn = Some((Status::Interrupted, String::new()));
        rec.parts.push(happened("interrupted", Body::default(), Status::Interrupted));
    } else if let Some(typed) = slash(rest) {
        rec.parts.push(said(Who::Person, &typed, pictures, true, most));
    } else if rest.starts_with("<teammate-message") || rest.starts_with("<cross-session-message") {
        rec.parts.push(said(Who::Other, rest, pictures, true, most));
    } else if !rest.is_empty() || !pictures.is_empty() {
        rec.parts.push(said(from.who, rest, pictures, true, most));
    }
}

/// A command as it was typed: /name and what came after it, or a shell command after a !
pub fn slash(text: &str) -> Option<String> {
    if text.starts_with("<bash-input>") {
        return Some(format!("! {}", tagged(text, "bash-input")?));
    }
    if !text.starts_with("<command-") {
        return None;
    }
    let name = tagged(text, "command-name").or(tagged(text, "command-message"))?;
    let args = tagged(text, "command-args").unwrap_or("");
    let slash = if name.starts_with('/') { "" } else { "/" };
    Some(format!("{slash}{name} {args}").trim_end().into())
}

fn told(text: &str, most: usize) -> Told {
    let status = match tagged(text, "status") {
        Some("completed") => Status::Done,
        Some("failed") => Status::Failed,
        Some("killed" | "stopped") => Status::Interrupted,
        _ => Status::Unknown,
    };
    let summary = tagged(text, "summary").unwrap_or("");
    let exit =
        summary.split("exit code ").nth(1).and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
    // a result can have tags of its own, so it ends at the last one that closes it
    let result = text.find("<result>").map_or("", |a| {
        let a = a + "<result>".len();
        &text[a..text.rfind("</result>").filter(|b| *b >= a).unwrap_or(text.len())]
    });
    Told {
        call: tagged(text, "tool-use-id").unwrap_or("").into(),
        status,
        exit,
        result: Body::new(result.trim(), most),
    }
}

fn picture(b: &Value) -> Option<Picture> {
    if s(b, "type") != "image" {
        return None;
    }
    let from = b.get("source")?;
    Some(picture_of(s(from, "media_type"), s(from, "data"), any(from, &["path", "url", "file_path"])))
}

/// Only its type and size: the picture itself stays in the file.
fn picture_of(kind: &str, data: &str, path: &str) -> Picture {
    let pad = data.bytes().rev().take_while(|b| *b == b'=').count();
    let bytes = (!data.is_empty()).then(|| (data.len() / 4 * 3).saturating_sub(pad) as u64);
    Picture { kind: kind.into(), bytes, path: (!path.is_empty()).then(|| path.into()) }
}

/// The base64 of the pictures of a step, in the order the step has them.
pub fn picture_data(line: &[u8], call: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_slice::<Value>(line) else { return vec![] };
    let of = |b: &Value| b.get("source").map(|f| s(f, "data").to_string());
    let images = |l: &[Value]| l.iter().filter(|b| s(b, "type") == "image").filter_map(of).collect::<Vec<_>>();
    let blocks = v.get("message").map_or(&[][..], |m| list(m, "content"));
    let queued = v.get("attachment").map_or(&[][..], |a| list(a, "prompt"));
    match blocks.iter().find(|b| !call.is_empty() && s(b, "tool_use_id") == call) {
        Some(result) => {
            let found = images(list(result, "content"));
            let file = v.get("toolUseResult").and_then(|t| t.get("file")).map_or("", |f| s(f, "base64"));
            if found.is_empty() && !file.is_empty() { vec![file.into()] } else { found }
        }
        None => [images(blocks), images(queued)].concat(),
    }
}

fn outcome(b: &Value, mut more: Value, most: usize) -> Outcome {
    let mut got = Outcome { call: s(b, "tool_use_id").into(), error: yes(b, "is_error"), most, ..Outcome::default() };
    let (joined, alone);
    let mut text = match b.get("content") {
        Some(Value::String(t)) => t.as_str(),
        Some(Value::Array(a)) => {
            got.pictures = a.iter().filter_map(picture).collect();
            joined = a
                .iter()
                .map(|c| any(c, &["text", "tool_name", "title"]))
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            joined.as_str()
        }
        _ => "",
    };
    // a result that is only a text is an error in words, or the same text again
    if text.is_empty()
        && let Value::String(t) = &more
    {
        alone = t.clone();
        text = alone.as_str();
    }
    got.evals = evals(text, most);
    text = tagged(text, "tool_use_error").filter(|_| got.error).unwrap_or(text);
    if got.error {
        got.stopped = text.starts_with("The user doesn't want to") || text.contains("[Request interrupted by user");
        let plain = text.strip_prefix("Error: ").unwrap_or(text);
        if let Some(rest) = plain.strip_prefix("Exit code ") {
            let (code, said) = rest.split_once('\n').unwrap_or((rest, ""));
            if let Ok(code) = code.trim().parse() {
                got.exit = Some(code);
                text = said;
            }
        }
    }
    got.text = Body::new(text, most);
    if more.is_object() {
        parts(&mut got, &mut more, most);
        got.more = more;
    }
    got
}

/// Take the long texts out of toolUseResult, and leave the rest of it as it is.
fn parts(got: &mut Outcome, more: &mut Value, most: usize) {
    got.stopped |= yes(more, "interrupted");
    got.took = n(more, "durationMs").or(n(more, "totalDurationMs")).map(|ms| ms as f64 / 1000.0);
    got.took = got.took.or(more.get("durationSeconds").and_then(Value::as_f64));
    got.files = tools::made_change(more, most).into_iter().collect();
    got.edits = more.get("bashEditDiff").map_or(vec![], |d| tools::seen_changes(d, most));
    if got.text.is_empty() && got.error {
        got.text = Body::new(s(more, "error"), most);
    }
    if more.get("stdout").is_some() {
        let result = s(more, "result");
        let out = [s(more, "stdout"), result].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join("\n");
        let err = [s(more, "stderr"), s(more, "error")]
            .iter()
            .filter(|t| !t.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        let sent_off = yes(more, "asyncDispatched");
        got.out = Some(Body::new(if sent_off { "" } else { &out }, most));
        got.err = Some(Body::new(&err, most));
    }
    if let Some(f) = more.get("file") {
        let text = s(f, "content");
        got.file = (!text.is_empty()).then(|| Body::new(text, most));
        if got.pictures.is_empty() && !s(f, "base64").is_empty() {
            got.pictures = vec![picture_of(s(f, "type"), s(f, "base64"), "")];
        }
    }
    let Some(o) = more.as_object_mut() else { return };
    for k in [
        "stdout",
        "stderr",
        "originalFile",
        "oldString",
        "newString",
        "structuredPatch",
        "bashEditDiff",
        "code",
        "prompt",
    ] {
        o.remove(k);
    }
    if !got.files.is_empty() {
        o.remove("content");
    }
    if let Some(f) = o.get_mut("file").and_then(Value::as_object_mut) {
        f.remove("content");
        f.remove("base64");
    }
}

/// The ends of REPL calls that are told in the result of another call, as <event kind="repl-eval" eval="12">.
fn evals(text: &str, most: usize) -> Vec<Eval> {
    if !text.contains("kind=\"repl-eval\"") {
        return vec![];
    }
    // an event begins a line: inside of one, < is written as &lt;
    let starts = text.match_indices("<event ").map(|(i, _)| i).filter(|i| *i == 0 || text.as_bytes()[i - 1] == b'\n');
    starts.filter_map(|i| eval(&text[i..], most)).collect()
}

fn eval(event: &str, most: usize) -> Option<Eval> {
    let event = &event[..event.find("</event>")?];
    let (head, body) = event.split_once('>')?;
    let of = |name: &str| head.split(&format!(" {name}=\"")).nth(1)?.split('"').next();
    if of("kind") != Some("repl-eval") {
        return None;
    }
    let failed = body.contains("\n<error>") || body.starts_with("<error>");
    let mut text = String::new();
    for tag in ["log", "result", "error"] {
        for part in body.split(&format!("<{tag}>")).skip(1) {
            let part = part.split(&format!("</{tag}>")).next().unwrap_or(part);
            text.push_str(part.trim_end());
            text.push('\n');
        }
    }
    let text = text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    Some(Eval {
        id: of("eval")?.parse().ok()?,
        status: if failed { Status::Failed } else { Status::Done },
        took: of("ms").and_then(|t| t.parse::<f64>().ok()).map(|ms| ms / 1000.0),
        text: Body::new(text.trim_end(), most),
    })
}

fn system(rec: &mut Rec, v: &Value, most: usize) {
    let kind = s(v, "subtype");
    let content = Body::new(s(v, "content"), most);
    let ms = |k| n(v, k).map(|ms| ms as f64 / 1000.0);
    let piece = match kind {
        "turn_duration" => {
            rec.parts.push(note(kind));
            rec.parts.extend(ms("durationMs").map(Piece::Took));
            return;
        }
        "compact_boundary" | "microcompact_boundary" => {
            let meta = v.get("compactMetadata").unwrap_or(&Value::Null);
            let tokens = |k| n(meta, k).map_or("?".into(), |t| t.to_string());
            let text = format!("{}, {} to {} tokens", s(meta, "trigger"), tokens("preTokens"), tokens("postTokens"));
            happened("compacted", Body::from(text.as_str()), Status::Done)
        }
        "stop_hook_summary" => {
            let errors: Vec<&str> = list(v, "hookErrors").iter().filter_map(Value::as_str).collect();
            let stopped = yes(v, "preventedContinuation");
            if errors.is_empty() && !stopped {
                note(kind)
            } else {
                let text = [errors.join("\n").as_str(), s(v, "stopReason")].join("\n");
                happened("stop hook", Body::new(text.trim(), most), if stopped { Status::Done } else { Status::Failed })
            }
        }
        "api_error" => {
            let e = v.get("error").unwrap_or(&Value::Null);
            let said = any(e, &["formatted", "message"]);
            let again = n(v, "retryAttempt").zip(n(v, "maxRetries")).map(|(a, b)| format!(" (try {a} of {b})"));
            let text = format!("{said}{}", again.unwrap_or_default());
            happened("api error", Body::new(&text, most), Status::Failed)
        }
        "local_command" => {
            // the command itself as it was typed, or what it said
            let text = s(v, "content").trim_start();
            match slash(text) {
                Some(typed) => said(Who::Person, &typed, vec![], false, most),
                None => context("command output", Body::new(text, most)),
            }
        }
        "away_summary" => happened("while away", content, Status::Done),
        "informational" => happened("note", content, Status::Done),
        "scheduled_task_fire" => happened("scheduled", content, Status::Done),
        "agents_killed" => happened("agents stopped", content, Status::Interrupted),
        "model_refusal_fallback" | "model_refusal_no_fallback" => {
            let text = [s(v, "content"), s(v, "apiRefusalExplanation")].join("\n");
            happened("refused", Body::new(text.trim(), most), Status::Failed)
        }
        k => return rec.unknown(&format!("system {k}"), Body::new(&v.to_string(), most.min(4000))),
    };
    rec.parts.push(piece);
}

/// What to call each kind of attachment. "" is the harness's bookkeeping.
const ATTACHED: &[(&str, &str)] = &[
    ("agent_listing_delta", "agent types"),
    ("auto_mode", "auto mode"),
    ("auto_mode_exit", "auto mode"),
    ("batching_reminder_sent", "reminder"),
    ("command_permissions", ""),
    ("compact_file_reference", "file"),
    ("credential_org", ""),
    ("critical_system_reminder", "reminder"),
    ("date", "date"),
    ("deferred_tools_delta", "tools"),
    ("deferred_tools_record", ""),
    ("dynamic_skill", "skills"),
    ("edited_text_file", "file changed"),
    ("environment", "environment"),
    ("file", "file"),
    ("fork_briefing", "fork"),
    ("goal_status", "goal"),
    ("hook_additional_context", "hook"),
    ("hook_cancelled", "hook"),
    ("hook_permission_decision", "hook"),
    ("hook_success", "hook"),
    ("hook_system_message", "hook"),
    ("inlined_image_paths", "pictures"),
    ("instructions", "instructions"),
    ("invoked_skills", "skills"),
    ("mcp_instructions_delta", "MCP instructions"),
    ("model", "model"),
    ("nested_memory", "instructions"),
    ("output_style", "output style"),
    ("output_style_instructions", "output style"),
    ("plan_mode", "plan mode"),
    ("plan_mode_exit", "plan mode"),
    ("poll_events", "events"),
    ("prompt_snapshot", ""),
    ("read_truncation_notice", "reminder"),
    ("remote_session_change", "session changed"),
    ("repl_mcp_needs_auth", "MCP servers"),
    ("repl_mcp_servers", "MCP servers"),
    ("sandbox_instructions", "instructions"),
    ("session_context", "context"),
    ("session_cron_carry", "schedule"),
    ("silent_turn_reminder", "reminder"),
    ("skill_listing", "skills"),
    ("skill_mention", "skills"),
    ("structured_output", ""),
    ("task_reminder", "reminder"),
    ("task_status", "task"),
    ("team_context", "team"),
    ("thinking_drop", ""),
    ("total_tokens_reminder", "tokens"),
    ("ultra_effort_enter", "effort"),
    ("ultra_effort_exit", "effort"),
    ("unknown_command_fallback", "unknown command"),
    ("workflow_keyword_request", "workflow"),
];

fn attachment(rec: &mut Rec, v: &Value, most: usize) {
    let a = v.get("attachment").unwrap_or(&Value::Null);
    let kind = s(a, "type");
    if kind == "queued_command" {
        return queued(rec, a, most);
    }
    let Some((_, name)) = ATTACHED.iter().find(|(k, _)| *k == kind) else {
        return rec.unknown(&format!("attachment {kind}"), Body::new(&a.to_string(), most.min(4000)));
    };
    if kind == "poll_events" {
        let all: Vec<&str> = list(a, "envelopes").iter().filter_map(Value::as_str).collect();
        // what the Poll tool gave is in its result too
        if !s(a, "deliveredVia").is_empty() || all.is_empty() {
            return rec.parts.push(note(kind));
        }
        let all = all.join("\n");
        rec.parts.push(context(name, Body::new(&all, most)));
        return rec.parts.push(Piece::Evals(evals(&all, most)));
    }
    let text = attached_text(v, a);
    let quiet_hook = kind.starts_with("hook_") && text.is_empty();
    if name.is_empty() || quiet_hook {
        return rec.parts.push(note(kind));
    }
    let failed = kind == "hook_cancelled" || n(a, "exitCode").is_some_and(|c| c != 0);
    rec.parts.push(Piece::Step {
        what: What::Context { kind: (*name).into(), text: Body::new(&text, most) },
        asked: false,
        status: if failed { Status::Failed } else { Status::Done },
        took: n(a, "durationMs").map(|ms| ms as f64 / 1000.0),
    });
}

/// What the model was shown of it, or else what it says.
fn attached_text(v: &Value, a: &Value) -> String {
    let mut out: Vec<&str> = vec![];
    for r in list(v, "rendered") {
        match r.get("content") {
            Some(Value::String(t)) => out.push(t),
            Some(Value::Array(blocks)) => out.extend(blocks.iter().map(|b| s(b, "text"))),
            _ => {}
        }
    }
    if out.iter().all(|t| t.is_empty()) {
        out = ["content", "text", "snippet", "stdout", "stderr", "date", "reason", "style"]
            .iter()
            .map(|k| s(a, k))
            .collect();
        out.extend(list(a, "content").iter().filter_map(Value::as_str));
        out.dedup();
    }
    out.retain(|t| !t.is_empty());
    let text = out.join("\n");
    let bare = text.trim().strip_prefix("<system-reminder>").and_then(|t| t.strip_suffix("</system-reminder>"));
    bare.map_or(text.trim(), str::trim).into()
}

/// Something that came while the agent was at work: a prompt, a message of another agent, or a notification.
fn queued(rec: &mut Rec, a: &Value, most: usize) {
    rec.queued = true;
    let origin = a.get("origin").map_or("", |o| s(o, "kind"));
    let other = matches!(origin, "peer" | "coordinator");
    let from = From {
        who: if other { Who::Other } else { Who::Person },
        harness: !other
            && (origin == "auto-continuation"
                || s(a, "commandMode") == "task-notification"
                || (origin.is_empty() && yes(a, "isMeta"))),
        summary: false,
    };
    match a.get("prompt") {
        Some(Value::Array(blocks)) => {
            let pictures = blocks.iter().filter_map(picture).collect();
            let text: Vec<&str> = blocks.iter().map(|b| s(b, "text")).filter(|t| !t.is_empty()).collect();
            person(rec, &text.join("\n"), pictures, &from, most);
        }
        _ => person(rec, s(a, "prompt"), vec![], &from, most),
    }
}
