//! What the model asked tools and other agents for, and what came back, as steps.

use serde_json::Value;

use super::{At, Builder, Call, Keep, Made, calls, field, items, parts, text, time_in, written};
use crate::{Body, Source, Status, What, Who};

impl Builder {
    // ---- calls and their outputs ----

    pub(super) fn call(&mut self, kind: &str, v: &Value, at: &At) {
        let id = Some(text(v, "call_id")).filter(|i| !i.is_empty()).unwrap_or(text(v, "id")).to_string();
        if let Some(&step) = self.by_id.get(&id) {
            return self.source(step, at);
        }
        let name = match text(v, "name") {
            "" => kind.trim_end_matches("_call").to_string(),
            name => name.to_string(),
        };
        let input = ["arguments", "input", "action"].iter().find_map(|k| v.get(k)).unwrap_or(&Value::Null);
        let args = match input {
            Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| input.clone()),
            v => v.clone(),
        };
        let script = name == "exec" && kind == "custom_tool_call";
        let inside = if script { input.as_str().and_then(calls::only_call) } else { None };
        // To look again at something that goes on is a part of that.
        let (tool, given) = inside.as_ref().map_or((name.as_str(), &args), |(t, a)| (t.as_str(), a));
        if let Some(step) = self.goes_on(tool, given) {
            self.source(step, at);
            if !self.ended.contains(&step) {
                self.steps[step].status = Status::Running;
            }
            self.open.push(id.clone());
            let script = script || name == "wait";
            self.calls.insert(id, Call { step, name, ids: vec![], more: true, item: false, script, inner: false });
            return;
        }
        let whole = written(Some(input));
        let (what, ids) = match &inside {
            Some((tool, args)) => self.asked_for("", tool, args, &whole),
            None => self.asked_for(text(v, "namespace"), &name, &args, &whole),
        };
        if let (true, What::Ran { command, .. }) = (script, &what) {
            self.from_scripts.insert(command.clone(), self.steps.len());
        }
        self.push(Some(id.clone()), Made { status: Status::Running, ..Made::new(what) }, at);
        let step = self.steps.len() - 1;
        self.open.push(id.clone());
        // Only scripts, and the waiting for them, have other things happen inside.
        let script = script || matches!(&self.steps[step].what, What::Tool { name, .. } if name == "wait");
        self.calls.insert(id, Call { step, name, ids, more: false, item: false, script, inner: false });
    }

    /// The step of the command or the script that a call only looks at again.
    fn goes_on(&self, tool: &str, args: &Value) -> Option<usize> {
        let key = match tool {
            "write_stdin" if text(args, "chars").is_empty() => written(args.get("session_id")),
            "wait" => format!("cell {}", written(Some(args.get("cell_id")?))),
            _ => return None,
        };
        self.sessions.get(&key).copied()
    }

    /// What a call is going to do, from its arguments alone. whole is how they were written.
    fn asked_for(&self, server: &str, name: &str, args: &Value, whole: &str) -> (What, Vec<String>) {
        let keep = self.keep;
        let none = vec![];
        let what = match name {
            "shell" | "shell_command" | "exec_command" | "local_shell" | "container.exec" => {
                let command = ["command", "cmd"].iter().find_map(|k| args.get(k)).unwrap_or(&Value::Null);
                What::Ran {
                    command: calls::command(command),
                    folder: ["workdir", "working_directory"].iter().map(|k| text(args, k)).collect(),
                    about: text(args, "justification").into(),
                    exit: None,
                    output: Body::default(),
                    errors: Body::default(),
                    background: false,
                }
            }
            "apply_patch" => {
                let patch = args.as_str().unwrap_or_else(|| text(args, "input"));
                let files = calls::patch(patch);
                if files.is_empty() {
                    return (self.tool(server, name, whole), none);
                }
                What::Edited { files, said: Body::default() }
            }
            "update_plan" => What::Plan { items: calls::plan(args), text: keep.said(text(args, "explanation")) },
            "view_image" => items::viewed(text(args, "path")),
            "sleep" => What::Note { kind: "slept".into(), text: Body::default() },
            "request_user_input" | "request_user_input_async" => {
                let (questions, ids) = calls::questions(args);
                return (What::Asked { questions }, ids);
            }
            // In code mode wait is for a script, and for agents it is wait_agent.
            "wait" if args.get("cell_id").is_some() => self.tool(server, name, whole),
            _ => match items::agent_verb(name.strip_prefix("multi_agent_v1__").unwrap_or(name)) {
                Some(verb) => self.agent(verb, args),
                None => {
                    let (server, name) = match name.strip_prefix("mcp__").and_then(|n| n.split_once("__")) {
                        Some((server, tool)) => (server, tool),
                        None => (server, name),
                    };
                    self.tool(server, name, whole)
                }
            },
        };
        (what, none)
    }

    fn tool(&self, server: &str, name: &str, input: &str) -> What {
        What::Tool {
            server: server.into(),
            name: name.into(),
            input: self.keep.output(input),
            output: Body::default(),
            pictures: vec![],
        }
    }

    fn agent(&self, verb: &str, args: &Value) -> What {
        let target = ["task_name", "target", "id"].iter().map(|k| text(args, k)).find(|t| !t.is_empty());
        let mut ids: Vec<String> = target.into_iter().map(String::from).collect();
        for k in ["targets", "ids"] {
            let all = args.get(k).and_then(Value::as_array).into_iter().flatten();
            ids.extend(all.filter_map(Value::as_str).map(String::from));
        }
        let sessions: Vec<String> = ids.iter().filter_map(|i| self.thread(i)).collect();
        let name = if sessions.is_empty() || verb == "started" { target.unwrap_or_default() } else { "" };
        What::Agent {
            verb: verb.into(),
            name: name.into(),
            kind: text(args, "agent_type").into(),
            task: self.keep.said(text(args, "message")),
            model: text(args, "model").into(),
            sessions,
            result: Body::default(),
        }
    }

    pub(super) fn output(&mut self, v: &Value, at: &At) {
        let (said, pictures, data) = parts(field(v, "output").or_else(|| v.get("tools")));
        let id = text(v, "call_id").to_string();
        self.open.retain(|o| *o != id);
        let Some(call) = self.calls.get(&id) else {
            // Newer logs also have outputs of calls that Codex made itself.
            if let Some(&step) = self.by_id.get(&id).or_else(|| self.by_id.get(text(v, "id"))) {
                return self.source(step, at);
            }
            let name = Some(text(v, "name")).filter(|n| !n.is_empty()).unwrap_or("output").to_string();
            let What::Tool { server, name, input, .. } = self.tool(text(v, "namespace"), &name, "") else { return };
            let what = What::Tool { server, name, input, output: self.keep.output(&said), pictures };
            let id = [id.as_str(), text(v, "id")].into_iter().find(|i| !i.is_empty()).unwrap_or_default().to_string();
            return self.push(Some(id), Made { data, ..Made::new(what) }, at);
        };
        let (step, item, ids, name) = (call.step, call.item, call.ids.clone(), call.name.clone());
        let (hidden, more) = (call.inner, call.more);
        self.source(step, at);
        self.pictures(step, data);
        if item || (more && self.ended.contains(&step)) {
            return;
        }
        let out = calls::output(&said);
        let empty = out.text.trim().is_empty();
        let hidden = hidden || matches!(self.steps[step].what, What::Bookkeeping { .. });
        if hidden || (name == "wait" && !more && empty && !out.failed) {
            if out.failed {
                self.steps[step].what = self.tool("", &name, "");
                self.steps[step].status = Status::Failed;
                if let What::Tool { output, .. } = &mut self.steps[step].what {
                    *output = self.keep.output(&out.text);
                }
            } else {
                self.steps[step].what = What::Bookkeeping { kind: "script".into() };
                self.steps[step].status = Status::Done;
            }
            return;
        }
        let took = out.took.or_else(|| Some((at.time? - self.steps[step].started?).max(0.0)));
        self.give(step, out, &said, &ids, pictures);
        let s = &mut self.steps[step];
        s.took = match (s.took, took) {
            (Some(a), Some(b)) if more => Some(a + b),
            _ => took,
        };
    }

    /// Put what came back where it belongs in the step.
    fn give(&mut self, step: usize, out: calls::Output, said: &str, ids: &[String], pictures: Vec<crate::Picture>) {
        let keep = self.keep;
        let mut sessions = vec![out.session.clone()];
        let mut status = if out.failed { Status::Failed } else { Status::Done };
        let mut inner = out;
        // A script that hands on what a command gave it.
        let once = calls::output(&inner.text);
        if once.text != inner.text || once.exit.is_some() {
            status = if once.failed { Status::Failed } else { status };
            sessions.push(once.session.clone());
            inner = calls::Output { took: once.took.or(inner.took), session: once.session.or(inner.session), ..once };
        }
        if let (What::Ran { .. }, false) = (&self.steps[step].what, pictures.is_empty()) {
            self.steps[step].what = self.tool("", "exec", "");
        }
        match &mut self.steps[step].what {
            What::Ran { exit, output, background, .. } => {
                *exit = inner.exit.or(*exit);
                let before = [output.head.as_str(), &output.tail].concat();
                *output = joined(output, &before, &inner.text, keep);
                *background = inner.session.is_some();
            }
            What::Edited { said, .. } => {
                let worked = inner.text.starts_with("Success") || inner.text.trim() == "{}";
                let wrong = ["apply_patch verification failed", "patch rejected", "Script error"];
                if wrong.iter().any(|w| inner.text.starts_with(w)) {
                    status = Status::Failed;
                }
                *said = if worked { Body::default() } else { keep.output(&inner.text) };
            }
            What::Plan { .. } | What::Note { .. } => {}
            What::Asked { questions } => items::answered(questions, ids, &inner.text),
            What::Read { text, .. } => *text = keep.output(&inner.text),
            What::Agent { .. } => return self.agent_gave(step, said, status),
            What::Tool { output, pictures: p, .. } => {
                let before = [output.head.as_str(), &output.tail].concat();
                *output = joined(output, &before, &inner.text, keep);
                p.extend(pictures);
            }
            _ => {}
        }
        for s in sessions.into_iter().flatten() {
            self.sessions.insert(s, step);
        }
        self.steps[step].status = status;
    }

    pub(super) fn web(&mut self, id: Option<&str>, what: What, at: &At) {
        // Older logs give a search no id, and tell of it again right after or before.
        let last = self.steps.len().checked_sub(1);
        let same = last.filter(|l| match (&self.steps[*l].what, &what) {
            (What::Web { query: a, .. }, What::Web { query: b, .. }) => a == b && self.steps[*l].from.len() == 1,
            _ => false,
        });
        match id.and_then(|i| self.by_id.get(i).copied()).or(same) {
            Some(step) => self.source(step, at),
            None => self.push(id.map(String::from), Made::new(what), at),
        }
    }

    // ---- other agents ----

    /// A thread's id, from its id or from the path of the agent in it.
    fn thread(&self, name: &str) -> Option<String> {
        if time_in(name).is_some() {
            return Some(name.into());
        }
        let found = self.paths.get(name).or_else(|| {
            let end = format!("/{name}");
            self.paths.iter().find(|(p, _)| p.ends_with(&end)).map(|(_, id)| id)
        });
        found.cloned()
    }

    /// Fill in what is known of the agent that a step is about.
    pub(super) fn agent_step(&mut self, step: usize, at: &At) {
        let mut ended = None;
        if let What::Agent { verb, name, kind, task, model, sessions, .. } = &mut self.steps[step].what {
            let [id] = sessions.as_slice() else { return };
            if name.starts_with('/') {
                self.paths.insert(name.clone(), id.clone());
            }
            if let Some(o) = self.others.get(id) {
                if !o.name.is_empty() {
                    name.clone_from(&o.name);
                }
                if verb == "started" {
                    let fill = |to: &mut String, from: &String| {
                        if to.is_empty() {
                            to.clone_from(from)
                        }
                    };
                    fill(kind, &o.role);
                    fill(model, &o.model);
                    if task.is_empty() {
                        *task = self.keep.said(&o.task);
                    }
                }
            }
            match verb.as_str() {
                "started" => {
                    self.started.insert(id.clone(), step);
                }
                "reported" => ended = Some(id.clone()),
                _ => {}
            }
        }
        if let Some(id) = ended {
            self.agent_ended(&id, Body::default(), at);
        }
    }

    /// Fill in agents that weren't known when their steps were made.
    pub fn name_agents(&mut self, from: usize) {
        let at = At { source: Source::Line { at: 0, len: 0 }, time: None, ordinal: None };
        for step in from..self.steps.len() {
            if matches!(&self.steps[step].what, What::Agent { verb, .. } if verb != "reported") {
                self.agent_step(step, &at);
            }
        }
    }

    /// An agent has said its last word: its first step gets it.
    fn agent_ended(&mut self, id: &str, said: Body, at: &At) {
        let Some(&step) = self.started.get(id) else { return };
        if !said.is_empty() {
            self.source(step, at);
        }
        self.touch(step);
        let s = &mut self.steps[step];
        s.took = at.time.map(|t| (t - s.started.unwrap_or(t)).max(0.0));
        if let What::Agent { result, .. } = &mut s.what
            && !said.is_empty()
        {
            *result = said;
        }
    }

    /// What a tool for other agents gave back.
    fn agent_gave(&mut self, step: usize, said: &str, mut status: Status) {
        let v: Value = serde_json::from_str(said).unwrap_or_default();
        let given = ["agent_id", "thread_id", "task_name"].iter().map(|k| text(&v, k)).find(|t| !t.is_empty());
        let given = given.map(|g| self.thread(g).unwrap_or_default()).filter(|g| !g.is_empty());
        let states = match v.get("status") {
            Some(Value::Object(all)) => all.iter().map(|(id, s)| (id.clone(), last_word(s))).collect(),
            _ => vec![],
        };
        if v.is_null() && !said.trim().is_empty() {
            status = Status::Failed;
        }
        let mut result: Vec<&str> = states.iter().map(|(_, s)| s.as_str()).filter(|s| !s.is_empty()).collect();
        if v.is_null() {
            result.push(said);
        }
        let result = self.keep.said(&result.join("\n\n"));
        let at = At { source: self.steps[step].from[0].clone(), time: None, ordinal: None };
        if let What::Agent { sessions, result: r, name, .. } = &mut self.steps[step].what {
            if sessions.is_empty() {
                sessions.extend(given);
            }
            if name.is_empty() {
                *name = text(&v, "nickname").into();
            }
            *r = result;
        }
        self.steps[step].status = status;
        self.agent_step(step, &at);
    }

    /// {"agent_path": "...", "status": {"completed": "..."}}, put in the person's place in the talk.
    pub(super) fn notification(&mut self, said: &str, at: &At) {
        let json = said.split("</subagent_notification>").next().unwrap_or_default();
        let v: Value = serde_json::from_str(json.trim()).unwrap_or_default();
        let who = ["agent_id", "agent_path"].iter().map(|k| text(&v, k)).find(|t| !t.is_empty()).unwrap_or_default();
        let result = match v.get("status") {
            Some(s) => last_word(s),
            None => json.trim().to_string(),
        };
        self.reported(who, &result, at);
    }

    pub(super) fn reported(&mut self, who: &str, result: &str, at: &At) {
        let sessions: Vec<String> = self.thread(who).into_iter().collect();
        let id = sessions.first().cloned();
        let result = self.keep.said(result);
        let what = What::Agent {
            verb: "reported".into(),
            name: who.into(),
            kind: String::new(),
            task: Body::default(),
            model: String::new(),
            sessions,
            result: result.clone(),
        };
        self.push(None, Made::new(what), at);
        if let Some(id) = id {
            self.agent_ended(&id, result, at);
        }
    }

    /// A message from another agent. It has a few lines of head: Message Type, Sender, Payload.
    pub(super) fn agent_message(&mut self, v: &Value, at: &At) {
        let (said, ..) = parts(v.get("content"));
        let line = |start: &str| said.lines().take(6).find_map(|l| l.strip_prefix(start)).map(str::trim);
        let kind = line("Message Type:").unwrap_or_default();
        let sender = line("Sender:").unwrap_or(text(v, "author")).to_string();
        let payload = said.split_once("Payload:\n").or_else(|| said.split_once("Payload:")).map_or(&*said, |(_, p)| p);
        let payload = payload.trim();
        match kind {
            "FINAL_ANSWER" => self.reported(&sender, payload, at),
            "NEW_TASK" => {
                let what = What::Said { who: Who::Other, text: self.keep.said(payload), pictures: vec![] };
                self.push(None, Made::new(what), at);
            }
            _ => {
                let what = What::Agent {
                    verb: "messaged".into(),
                    name: sender.clone(),
                    kind: "from".into(),
                    task: self.keep.said(payload),
                    model: String::new(),
                    sessions: self.thread(&sender).into_iter().collect(),
                    result: Body::default(),
                };
                self.push(None, Made::new(what), at);
            }
        }
    }
}

/// What is left of a command's output and what came after it. What was cut out before stays counted.
fn joined(old: &Body, before: &str, more: &str, keep: Keep) -> Body {
    let new = keep.output(&[before, more].concat());
    if old.cut == 0 {
        return new;
    }
    let b = keep.output(&[old.tail.as_str(), more].concat());
    let tail = if b.tail.is_empty() { b.head.clone() } else { b.tail.clone() };
    let lost = old.tail.len() + more.len() - tail.len();
    let lines = |s: &str| s.matches('\n').count();
    let cut_lines = old.cut_lines + lines(&old.tail) + lines(more) - lines(&tail);
    Body { head: old.head.clone(), tail, cut: old.cut + lost, cut_lines }
}

/// What an agent's state says: {"completed": "..."}, {"errored": "..."} or one word.
fn last_word(state: &Value) -> String {
    match state {
        Value::Object(o) => o.values().find_map(Value::as_str).unwrap_or_default().into(),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}
