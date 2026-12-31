//! What each tool did: from its call, and then from its result.

use serde_json::Value;

use super::json::{any, list, n, s, yes};
use super::row::Outcome;
use crate::text::{Body, one_line};
use crate::{ChangeKind, FileChange, Hunk, Link, Question, Status, What};

/// How many lines of a change are kept. All of them are read again when somebody asks.
const LINES: usize = 1500;

/// The step a call is before its result has come.
pub fn call(name: &str, input: &Value, folder: &str, most: usize) -> What {
    let body = |t: &str| Body::new(t, most);
    match name {
        "Bash" | "bash" | "PowerShell" | "Monitor" => What::Ran {
            command: s(input, "command").into(),
            folder: folder.into(),
            about: s(input, "description").into(),
            exit: None,
            output: Body::default(),
            errors: Body::default(),
            background: name == "Monitor" || yes(input, "run_in_background"),
        },
        "REPL" => ran(s(input, "code"), folder, s(input, "description")),
        "BashOutput" | "TaskOutput" | "AgentOutput" => {
            ran("", folder, &format!("output of {}", any(input, &["task_id", "bash_id", "agentId"])))
        }
        "KillShell" | "KillBash" | "TaskStop" => {
            ran("", folder, &format!("stop {}", any(input, &["task_id", "shell_id"])))
        }
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => {
            What::Edited { files: vec![asked_change(name, input, most)], said: Body::default() }
        }
        "Read" | "LS" => What::Read {
            paths: vec![any(input, &["file_path", "path", "notebook_path"]).into()],
            lines: n(input, "offset").or(n(input, "limit").map(|_| 1)).map(|a| (a, n(input, "limit").unwrap_or(0))),
            text: Body::default(),
            pictures: vec![],
        },
        "Grep" | "Glob" | "ToolSearch" => What::Searched {
            query: any(input, &["pattern", "query"]).into(),
            place: [s(input, "path"), any(input, &["glob", "type"])].join(" ").trim().into(),
            found: None,
            text: Body::default(),
        },
        "WebFetch" | "WebSearch" | "web_search" | "web_fetch" => {
            What::Web { query: any(input, &["url", "query"]).into(), results: vec![], text: Body::default() }
        }
        "AskUserQuestion" => What::Asked { questions: list(input, "questions").iter().map(question).collect() },
        "Agent" | "Task" => What::Agent {
            verb: "started".into(),
            name: any(input, &["name", "description"]).into(),
            kind: s(input, "subagent_type").into(),
            task: body(s(input, "prompt")),
            model: s(input, "model").into(),
            sessions: vec![],
            result: Body::default(),
        },
        "SendMessage" | "SubagentHandback" => What::Agent {
            verb: if name == "SendMessage" { "messaged" } else { "reported" }.into(),
            name: any(input, &["to", "recipient"]).into(),
            kind: String::new(),
            task: body(&if s(input, "message").is_empty() { json(input) } else { s(input, "message").into() }),
            model: String::new(),
            sessions: vec![],
            result: Body::default(),
        },
        "Workflow" => What::Workflow {
            agents: (0, 0),
            name: s(input, "name").into(),
            run: s(input, "resumeFromRunId").into(),
            script: body(any(input, &["script", "scriptPath"])),
            result: Body::default(),
        },
        "TodoWrite" => What::Plan { items: todos(list(input, "todos")), text: Body::default() },
        "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" => What::Plan { items: vec![], text: Body::default() },
        "ExitPlanMode" => What::Plan { items: vec![], text: body(s(input, "plan")) },
        _ => {
            let (server, tool) = match name.strip_prefix("mcp__").and_then(|t| t.split_once("__")) {
                Some((server, tool)) => (server, tool),
                None => ("", name),
            };
            let input =
                if input.as_object().is_some_and(serde_json::Map::is_empty) { String::new() } else { json(input) };
            What::Tool {
                server: server.into(),
                name: tool.into(),
                input: body(&input),
                output: Body::default(),
                pictures: vec![],
            }
        }
    }
}

fn ran(command: &str, folder: &str, about: &str) -> What {
    What::Ran {
        command: command.into(),
        folder: folder.into(),
        about: about.into(),
        exit: None,
        output: Body::default(),
        errors: Body::default(),
        background: false,
    }
}

fn json(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), Into::into)
}

/// Tools that only say that it worked: that is what done means already.
fn only_says_ok(name: &str) -> bool {
    matches!(
        name,
        "SendMessage"
            | "Skill"
            | "StructuredOutput"
            | "TaskCreate"
            | "TaskUpdate"
            | "TodoWrite"
            | "ExitPlanMode"
            | "EnterPlanMode"
            | "Monitor"
    )
}

/// Put what came back into the step. Returns how the step stands.
pub fn result(name: &str, what: &mut What, got: Outcome, session: &str) -> Status {
    let status = got.status();
    let more = &got.more;
    let quiet = !got.error && only_says_ok(name);
    let child = |id: &str| (!id.is_empty()).then(|| format!("{session}/{id}"));
    match what {
        What::Ran { command, exit, output, errors, background, .. } => {
            *exit = got.exit;
            *background |= !s(more, "backgroundTaskId").is_empty();
            if command.is_empty() {
                *command = s(more, "command").into();
            }
            let parts = got.out.is_some() || got.err.is_some();
            let (out, err) = (got.out.unwrap_or_default(), got.err.unwrap_or_default());
            // a background command only says that it was started, and REPL that it was sent off
            let told = !parts && !quiet && !*background && !yes(more, "asyncDispatched");
            *output = if out.is_empty() && (told || got.error) { got.text } else { out };
            *errors = err;
            if output.is_empty() && errors.is_empty() {
                *output = Body::from(s(more, "returnCodeInterpretation"));
            }
            if yes(more, "asyncDispatched") && !got.error {
                // what came of it is told later, in the result of another call
                return Status::Unknown;
            }
        }
        What::Edited { files, said } => {
            if !got.files.is_empty() {
                *files = got.files;
            }
            if got.error {
                *said = got.text;
            }
        }
        What::Read { lines, text, pictures, .. } => {
            let file = more.get("file").unwrap_or(&Value::Null);
            if let (Some(a), Some(b), Some(all)) = (n(file, "startLine"), n(file, "numLines"), n(file, "totalLines")) {
                *lines = (b < all).then_some((a, b));
            }
            *text = got.file.unwrap_or(got.text);
            *pictures = got.pictures;
        }
        What::Searched { found, text, .. } => {
            *found = n(more, "numMatches")
                .or(n(more, "numFiles"))
                .or(more.get("matches").and_then(Value::as_array).map(|m| m.len() as u64));
            *text = if got.text.is_empty() { got.out.unwrap_or_default() } else { got.text };
        }
        What::Web { results, text, .. } => {
            let mut said = String::new();
            for r in list(more, "results") {
                match r {
                    Value::String(t) => said.push_str(t),
                    r => results.extend(list(r, "content").iter().map(link)),
                }
            }
            *text = if !said.is_empty() {
                Body::new(&said, got.most)
            } else if got.text.is_empty() {
                Body::new(s(more, "result"), got.most)
            } else {
                got.text
            };
        }
        What::Asked { questions } => {
            if questions.is_empty() {
                *questions = list(more, "questions").iter().map(question).collect();
            }
            for q in questions.iter_mut() {
                q.answers = answers(q, more.get("answers").and_then(|a| a.get(&q.text)));
            }
        }
        What::Agent { model, sessions, result, kind, .. } => {
            sessions.extend(child(any(more, &["agentId", "resumedAgentId", "revivedAgentId"])));
            if model.is_empty() {
                *model = s(more, "resolvedModel").into();
            }
            if kind.is_empty() {
                *kind = s(more, "agentType").into();
            }
            // an agent that was only started says so in a text for the model
            let started = yes(more, "isAsync")
                || s(more, "status") == "async_launched"
                || s(more, "status") == "teammate_spawned";
            if !quiet && !started {
                let parts: Vec<&str> = list(more, "content").iter().map(|c| s(c, "text")).collect();
                *result = if parts.is_empty() { got.text } else { Body::new(&parts.join("\n\n"), got.most) };
            }
            if started && !got.error {
                // how it went on is said later, by a notification
                return Status::Unknown;
            }
        }
        What::Workflow { name, run, result, .. } => {
            if !s(more, "workflowName").is_empty() {
                *name = s(more, "workflowName").into();
            }
            if !s(more, "runId").is_empty() {
                *run = s(more, "runId").into();
                return Status::Unknown;
            }
            *result = got.text;
        }
        What::Plan { text, .. } => {
            if got.error {
                *text = got.text;
            }
        }
        What::Tool { output, pictures, .. } => {
            if !quiet {
                *output = if got.text.is_empty() && !more.is_null() {
                    got.out.filter(|o| !o.is_empty()).unwrap_or_else(|| Body::new(&json(more), got.most))
                } else {
                    got.text
                };
            }
            *pictures = got.pictures;
        }
        _ => {}
    }
    status
}

fn link(v: &Value) -> Link {
    Link { title: s(v, "title").into(), url: s(v, "url").into(), text: any(v, &["text", "snippet"]).into() }
}

fn question(v: &Value) -> Question {
    Question {
        header: s(v, "header").into(),
        text: s(v, "question").into(),
        options: list(v, "options").iter().map(|o| (s(o, "label").into(), s(o, "description").into())).collect(),
        answers: vec![],
    }
}

/// Several answers come as one text with commas. It is only taken apart when every part is one of the options.
fn answers(q: &Question, given: Option<&Value>) -> Vec<String> {
    let all = match given {
        Some(Value::Array(a)) => return a.iter().filter_map(Value::as_str).map(Into::into).collect(),
        Some(Value::String(t)) if !t.is_empty() => t,
        _ => return vec![],
    };
    let parts: Vec<String> = all.split(", ").map(Into::into).collect();
    if parts.iter().all(|p| q.options.iter().any(|(label, _)| label == p)) { parts } else { vec![all.clone()] }
}

fn todos(items: &[Value]) -> Vec<(Status, String)> {
    items.iter().map(|t| (standing(s(t, "status")), one_line(any(t, &["content", "subject"]), 300))).collect()
}

/// What the to-do tools call done, under way and not begun.
pub fn standing(word: &str) -> Status {
    match word {
        "completed" => Status::Done,
        "in_progress" => Status::Running,
        _ => Status::Unknown,
    }
}

/// The change a call asks for. Its result says better where in the file it was.
fn asked_change(name: &str, input: &Value, most: usize) -> FileChange {
    let mut lines = vec![];
    let mut add = |sign: char, text: &str| lines.extend(text.lines().map(|l| (sign, l.to_string())));
    let mut start = None;
    let edits = list(input, "edits");
    for e in if edits.is_empty() { std::slice::from_ref(input) } else { edits } {
        add('-', any(e, &["old_string", "old_str"]));
        add('+', any(e, &["new_string", "new_str", "new_source"]));
    }
    if name == "Write" {
        add('+', any(input, &["content", "file_text"]));
        start = Some(1);
    }
    let mut f =
        FileChange { path: any(input, &["file_path", "path", "notebook_path"]).into(), ..FileChange::default() };
    if !lines.is_empty() {
        f.hunks = vec![Hunk { old: None, new: start, lines }];
    }
    settle(&mut f, most);
    f
}

/// The change that a result says was made. None when it isn't said.
pub fn made_change(v: &Value, most: usize) -> Option<FileChange> {
    let path = s(v, "filePath");
    let patch = v.get("structuredPatch").or(v.get("hunks"))?.as_array()?;
    if path.is_empty() {
        return None;
    }
    let new = s(v, "type") == "create" || yes(v, "created");
    let mut hunks: Vec<Hunk> = patch.iter().map(hunk).collect();
    if hunks.is_empty() && new {
        let lines = s(v, "content").lines().map(|l| ('+', l.to_string())).collect();
        hunks = vec![Hunk { old: None, new: Some(1), lines }];
    }
    let kind = if new { ChangeKind::Added } else { ChangeKind::Changed };
    let mut f = FileChange { path: path.into(), kind, hunks, ..FileChange::default() };
    settle(&mut f, most);
    Some(f)
}

fn hunk(v: &Value) -> Hunk {
    let lines = list(v, "lines").iter().filter_map(Value::as_str).filter(|l| !l.starts_with('\\')).map(|l| {
        let mut c = l.chars();
        match c.next() {
            Some(sign @ (' ' | '+' | '-')) => (sign, c.as_str().to_string()),
            _ => (' ', l.to_string()),
        }
    });
    let at = |k| n(v, k).and_then(|n| usize::try_from(n).ok());
    // into an empty file it says line 1, and means before it
    let old = at("oldStart").map(|o| if n(v, "oldLines") == Some(0) && o == 1 { 0 } else { o });
    Hunk { old, new: at("newStart"), lines: lines.collect() }
}

/// The files a command changed, as the harness saw it.
pub fn seen_changes(v: &Value, most: usize) -> Vec<FileChange> {
    let mut out: Vec<FileChange> = list(v, "files").iter().filter_map(|f| made_change(f, most)).collect();
    for path in list(v, "changedFiles").iter().filter_map(Value::as_str) {
        if out.iter().all(|f| f.path != path) {
            let new = list(v, "createdFiles").iter().any(|c| c == path);
            let kind = if new { ChangeKind::Added } else { ChangeKind::Changed };
            out.push(FileChange { path: path.into(), kind, cut: true, ..FileChange::default() });
        }
    }
    out
}

/// Count the lines, and then leave out what is too long to keep.
fn settle(f: &mut FileChange, most: usize) {
    let of = |sign: char| f.hunks.iter().flat_map(|h| &h.lines).filter(|(c, _)| *c == sign).count();
    (f.added, f.removed) = (of('+'), of('-'));
    if most == usize::MAX {
        return;
    }
    let (mut lines, mut bytes) = (0, 0);
    for h in &mut f.hunks {
        let fits = h.lines.iter().take_while(|(_, t)| {
            lines += 1;
            bytes += t.len();
            lines <= LINES && bytes <= most * 4
        });
        let fits = fits.count();
        f.cut |= fits < h.lines.len();
        h.lines.truncate(fits);
    }
    f.hunks.retain(|h| !h.lines.is_empty());
}
