//! Small sessions, all made up.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::*;
use crate::{Part, Source, Status, Step, Turn, What, Who};

const ID: &str = "11111111-1111-4111-8111-111111111111";

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new() -> Home {
        Home { dir: tempfile::tempdir().unwrap() }
    }

    fn homes(&self) -> Homes {
        Homes { claude: self.dir.path().join("claude"), codex: PathBuf::new(), cache: self.dir.path().join("cache") }
    }

    fn put(&self, path: &str, text: &str) -> PathBuf {
        let path = self.homes().claude.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn session(&self, rows: &[Value]) -> PathBuf {
        self.put(&format!("projects/-w/{ID}.jsonl"), &text(rows))
    }

    fn open(&self) -> Box<dyn Trace> {
        let info = list(&self.homes()).sessions.into_iter().find(|s| s.id == ID).unwrap();
        open(&self.homes(), &info).unwrap()
    }
}

fn text(rows: &[Value]) -> String {
    rows.iter().map(|r| format!("{r}\n")).collect()
}

fn row(kind: &str, id: u32, parent: u32, more: Value) -> Value {
    let mut v = json!({
        "type": kind, "uuid": format!("u{id}"), "sessionId": ID, "cwd": "/w", "gitBranch": "main",
        "parentUuid": (parent > 0).then(|| format!("u{parent}")),
        "timestamp": format!("2026-01-01T00:{:02}:{:02}.000Z", id / 60, id % 60),
    });
    v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    v
}

fn prompt(id: u32, parent: u32, text: &str) -> Value {
    row("user", id, parent, json!({"message": {"role": "user", "content": text}, "origin": {"kind": "human"}}))
}

fn answer(id: u32, parent: u32, block: Value) -> Value {
    let stop = if block["type"] == "text" { "end_turn" } else { "tool_use" };
    let usage = json!({"input_tokens": 1, "cache_read_input_tokens": 10, "output_tokens": 5});
    let message = json!({"id": "m1", "model": "opus", "content": [block], "stop_reason": stop, "usage": usage});
    row("assistant", id, parent, json!({ "message": message }))
}

fn call(id: u32, parent: u32, tool: &str, name: &str, input: Value) -> Value {
    answer(id, parent, json!({"type": "tool_use", "id": tool, "name": name, "input": input}))
}

fn result(id: u32, parent: u32, tool: &str, content: Value, error: bool, more: Value) -> Value {
    let block = json!({"type": "tool_result", "tool_use_id": tool, "content": content, "is_error": error});
    row("user", id, parent, json!({"message": {"role": "user", "content": [block]}, "toolUseResult": more}))
}

fn said(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn all(t: &mut dyn Trace) -> (Vec<Step>, Vec<Turn>) {
    let mut out = (vec![], vec![]);
    t.read(&mut |p| {
        if let Part::All { steps, turns, .. } = p {
            out = (steps, turns);
        }
        true
    })
    .unwrap();
    out
}

fn steps(rows: &[Value]) -> (Vec<Step>, Vec<Turn>) {
    let home = Home::new();
    home.session(rows);
    let mut t = home.open();
    assert_eq!(t.unknown().len(), 0);
    all(t.as_mut())
}

#[test]
fn a_call_and_its_result_are_one_step() {
    let (steps, turns) = steps(&[
        prompt(1, 0, "run it"),
        call(2, 1, "t1", "Bash", json!({"command": "ls", "description": "Look"})),
        call(3, 2, "t2", "Bash", json!({"command": "false"})),
        // both at the same time: the first result hangs beside the main line, and isn't aside
        result(4, 2, "t1", json!("a"), false, json!({"stdout": "a", "stderr": "warn", "interrupted": false})),
        result(6, 3, "t2", json!("Exit code 3\nno"), true, json!("Error: Exit code 3\nno")),
        answer(7, 6, said("done")),
        row("system", 8, 7, json!({"subtype": "turn_duration", "durationMs": 9000})),
    ]);
    let What::Ran { command, folder, about, output, errors, exit, .. } = &steps[1].what else { panic!() };
    assert_eq!((command.as_str(), folder.as_str(), about.as_str()), ("ls", "/w", "Look"));
    assert_eq!((output.head.as_str(), errors.head.as_str(), *exit), ("a", "warn", None));
    assert_eq!(
        (steps[1].id.as_str(), steps[1].status, steps[1].took, steps[1].from.len()),
        ("t1", Status::Done, Some(2.0), 2)
    );
    let What::Ran { output, exit, .. } = &steps[2].what else { panic!() };
    assert_eq!((output.head.as_str(), *exit, steps[2].status), ("no", Some(3), Status::Failed));
    assert!(steps.iter().all(|s| !s.aside));
    assert_eq!((turns.len(), turns[0].asked.as_str(), turns[0].took), (1, "run it", Some(9.0)));
    assert_eq!(turns[0].status, Status::Done);
}

#[test]
fn a_prompt_that_was_typed_again_leaves_the_old_one_aside() {
    let (steps, turns) = steps(&[
        prompt(1, 0, "one"),
        answer(2, 1, said("yes")),
        prompt(3, 2, "wrong"),
        answer(4, 3, said("hm")),
        prompt(5, 2, "right"),
        answer(6, 5, said("ok")),
        row(
            "system",
            7,
            0,
            json!({"subtype": "compact_boundary", "logicalParentUuid": "u6", "compactMetadata": {"trigger": "auto"}}),
        ),
        // resumed: a row again, as it was
        answer(6, 5, said("ok")),
        prompt(8, 7, "on"),
    ]);
    let aside: Vec<bool> = steps.iter().map(|s| s.aside).collect();
    assert_eq!(aside, [false, false, true, true, false, false, false, false]);
    assert_eq!(turns.len(), 4);
}

#[test]
fn what_the_harness_put_in_is_not_what_the_person_said() {
    let (steps, turns) = steps(&[
        prompt(1, 0, "<system-reminder>\nbe nice\n</system-reminder>\nhello"),
        prompt(2, 1, "<command-name>/model</command-name>\n<command-args>opus</command-args>"),
        prompt(3, 2, "<local-command-stdout>set</local-command-stdout>"),
        row("user", 4, 3, json!({"isMeta": true, "message": {"content": "go on"}})),
        row("user", 5, 4, json!({"isMeta": true, "origin": {"kind": "peer"}, "message": {"content": "please"}})),
        prompt(6, 5, "[Request interrupted by user]"),
    ]);
    let kinds: Vec<String> = steps
        .iter()
        .map(|s| match &s.what {
            What::Said { who, text, .. } => format!("{who:?} {}", text.head),
            What::Context { kind, .. } | What::Note { kind, .. } => kind.clone(),
            _ => String::new(),
        })
        .collect();
    let want =
        ["reminder", "Person hello", "Person /model opus", "command output", "harness", "Other please", "interrupted"];
    assert_eq!(kinds, want);
    assert_eq!(turns.iter().map(|t| t.asked.as_str()).collect::<Vec<_>>(), ["hello", "/model opus", "please"]);
    assert_eq!(turns[2].status, Status::Interrupted);
}

#[test]
fn edits_have_their_numbers_and_commands_the_files_they_changed() {
    let patch = json!([{"oldStart": 4, "oldLines": 2, "newStart": 5, "newLines": 2, "lines": [" a", "-b", "+c"]}]);
    let (steps, _) = steps(&[
        prompt(1, 0, "edit"),
        call(2, 1, "t1", "Edit", json!({"file_path": "/w/x", "old_string": "b", "new_string": "c"})),
        result(3, 2, "t1", json!("updated"), false, json!({"filePath": "/w/x", "structuredPatch": patch})),
        call(4, 3, "t2", "Write", json!({"file_path": "/w/y", "content": "1\n2\n"})),
        result(5, 4, "t2", json!("File does not exist"), true, json!("Error: no")),
        call(6, 5, "t3", "Bash", json!({"command": "sed"})),
        result(
            7,
            6,
            "t3",
            json!(""),
            false,
            json!({"stdout": "", "stderr": "", "bashEditDiff": {"files": [{"filePath": "/w/z", "hunks": patch, "created": true}], "changedFiles": ["/w/z", "/w/q"]}}),
        ),
    ]);
    let What::Edited { files, said } = &steps[1].what else { panic!() };
    assert_eq!(
        (files[0].hunks[0].old, files[0].hunks[0].new, files[0].added, files[0].removed),
        (Some(4), Some(5), 1, 1)
    );
    assert!(said.is_empty());
    let What::Edited { files, said } = &steps[2].what else { panic!() };
    assert_eq!((files[0].added, said.head.as_str(), steps[2].status), (2, "File does not exist", Status::Failed));
    let What::Edited { files, .. } = &steps[4].what else { panic!() };
    assert_eq!((files.len(), files[0].added, files[1].cut, steps[4].id.as_str()), (2, 1, true, "t3/files"));
}

#[test]
fn a_repl_call_gets_the_result_that_a_poll_told() {
    let event = "<event nonce=\"x\" kind=\"repl-eval\" eval=\"7\" ms=\"1500\">\n<log>a &lt; b</log>\n<result>2</result>\n</event>";
    let home = Home::new();
    home.session(&[
        prompt(1, 0, "go"),
        call(2, 1, "t1", "REPL", json!({"code": "1 + 1"})),
        result(3, 2, "t1", json!("(dispatched #7)"), false, json!({"code": "1 + 1", "result": "(dispatched #7)", "stdout": "", "stderr": "", "evalId": 7, "asyncDispatched": true})),
        call(4, 3, "t2", "Poll", json!({})),
        result(5, 4, "t2", json!(event), false, json!({"content": event})),
    ]);
    let mut t = home.open();
    let (steps, _) = all(t.as_mut());
    let What::Ran { command, output, .. } = &steps[1].what else { panic!() };
    assert_eq!((command.as_str(), output.head.as_str(), steps[1].took), ("1 + 1", "a < b\n2", Some(1.5)));
    assert_eq!(t.full(&steps[1]).unwrap(), steps[1]);
}

#[test]
fn agents_questions_and_things_to_do() {
    let q = json!([{"question": "Which?", "header": "Way", "options": [{"label": "A", "description": "a"}, {"label": "B", "description": "b"}]}]);
    let told = "<task-notification>\n<task-id>a1</task-id>\n<tool-use-id>t1</tool-use-id>\n<status>completed</status>\n<result>all good</result>\n</task-notification>";
    let (steps, turns) = steps(&[
        prompt(1, 0, "ask"),
        call(2, 1, "t1", "Agent", json!({"description": "Look", "prompt": "look", "subagent_type": "Explore"})),
        result(
            3,
            2,
            "t1",
            json!("started"),
            false,
            json!({"isAsync": true, "status": "async_launched", "agentId": "a1", "resolvedModel": "haiku"}),
        ),
        call(4, 3, "t2", "AskUserQuestion", json!({ "questions": q })),
        result(5, 4, "t2", json!("answered"), false, json!({"questions": q, "answers": {"Which?": "A, B"}})),
        call(6, 5, "t3", "TaskCreate", json!({"subject": "first"})),
        result(7, 6, "t3", json!("ok"), false, json!({"task": {"id": "1", "subject": "first"}})),
        call(8, 7, "t4", "TaskUpdate", json!({"taskId": "1", "status": "completed"})),
        result(9, 8, "t4", json!("ok"), false, json!({"success": true})),
        row("user", 10, 9, json!({"origin": {"kind": "task-notification"}, "message": {"content": told}})),
    ]);
    let What::Agent { sessions, model, result, .. } = &steps[1].what else { panic!() };
    assert_eq!(
        (sessions[0].as_str(), model.as_str(), result.head.as_str()),
        (format!("{ID}/a1").as_str(), "haiku", "all good")
    );
    assert_eq!(steps[1].status, Status::Done);
    let What::Asked { questions } = &steps[2].what else { panic!() };
    assert_eq!(questions[0].answers, ["A", "B"]);
    let What::Plan { items, .. } = &steps[4].what else { panic!() };
    assert_eq!(*items, [(Status::Done, "first".to_string())]);
    assert_eq!(turns.len(), 1);
}

#[test]
fn long_outputs_and_pictures_are_read_again() {
    let home = Home::new();
    let picture = json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGVsbG8="}});
    let long = "x\n".repeat(20_000);
    home.session(&[
        prompt(1, 0, &long),
        call(2, 1, "t1", "Bash", json!({"command": "cat"})),
        result(
            3,
            2,
            "t1",
            json!("part"),
            false,
            json!({"stdout": "part", "stderr": "", "persistedOutputPath": "/elsewhere/t1.txt"}),
        ),
        call(4, 3, "t2", "Read", json!({"file_path": "/w/p.png"})),
        result(5, 4, "t2", json!([picture]), false, json!({"type": "image"})),
    ]);
    home.put(&format!("projects/-w/{ID}/tool-results/t1.txt"), "all of it");
    let mut t = home.open();
    let (steps, _) = all(t.as_mut());
    let What::Said { text, .. } = &steps[0].what else { panic!() };
    assert!(text.cut > 0);
    let What::Said { text, .. } = t.full(&steps[0]).unwrap().what else { panic!() };
    assert_eq!(text.head, long);
    let What::Ran { output, .. } = t.full(&steps[1]).unwrap().what else { panic!() };
    assert_eq!(output.head, "all of it");
    let What::Read { pictures, .. } = &steps[2].what else { panic!() };
    assert_eq!((pictures[0].kind.as_str(), pictures[0].bytes), ("image/png", Some(5)));
    assert_eq!(t.picture(&steps[2], 0).unwrap(), b"hello");
    assert!(t.picture(&steps[2], 1).is_err());
    assert!(t.raw(&steps[1].from[1]).unwrap().contains("persistedOutputPath"));
    assert!(t.raw(&Source::Line { at: 1 << 40, len: 1 << 50 }).is_ok_and(|r| r.is_empty()));
}

#[test]
fn a_session_that_goes_on() {
    let home = Home::new();
    let path = home.session(&[prompt(1, 0, "go"), call(2, 1, "t1", "Bash", json!({"command": "ls"}))]);
    let mut t = home.open();
    let (mut steps, _) = all(t.as_mut());
    assert_eq!(t.follow().unwrap(), None);
    let more =
        text(&[result(3, 2, "t1", json!("a"), false, json!({"stdout": "a", "stderr": ""})), answer(4, 3, said("ok"))]);
    let mut file = fs::File::options().append(true).open(&path).unwrap();
    let (first, second) = more.split_at(more.len() - 20);
    file.write_all(first.as_bytes()).unwrap();
    let Some(Part::More { from, steps: new, .. }) = t.follow().unwrap() else { panic!() };
    // it wasn't running, so the first news has everything
    assert_eq!((from, new.len(), new[1].status), (0, 2, Status::Done));
    steps.truncate(from);
    steps.extend(new);
    assert_eq!(t.follow().unwrap(), None);
    file.write_all(second.as_bytes()).unwrap();
    let Some(Part::More { from, steps: new, .. }) = t.follow().unwrap() else { panic!() };
    assert_eq!(from, 2);
    steps.extend(new);
    let (again, _) = all(home.open().as_mut());
    assert_eq!(steps, again);
}

/// What is given first isn't kept, so the first thing that is written after it has everything read again.
#[test]
fn one_that_is_not_running_is_handed_over_and_still_followed() {
    let home = Home::new();
    let path = home.session(&[prompt(1, 0, "go"), call(2, 1, "t1", "Bash", json!({"command": "ls"}))]);
    let mut t = home.open();
    let (mut steps, _) = all(t.as_mut());
    let mut file = fs::File::options().append(true).open(&path).unwrap();
    for (n, from_start) in [(3, true), (4, false), (5, false)] {
        assert_eq!(t.follow().unwrap(), None);
        file.write_all(text(&[answer(n, n - 1, said("ok"))]).as_bytes()).unwrap();
        let Some(Part::More { from, steps: new, .. }) = t.follow().unwrap() else { panic!() };
        assert_eq!(from == 0, from_start);
        steps.truncate(from);
        steps.extend(new);
        assert_eq!(steps, all(home.open().as_mut()).0);
        // one step can still be asked for
        assert_eq!(t.full(&steps[1]).unwrap().id, steps[1].id);
    }
}

#[test]
fn bad_rows_cost_only_themselves() {
    let home = Home::new();
    let rows = [
        prompt(1, 0, "go"),
        row("newthing", 2, 1, json!({})),
        row("attachment", 3, 2, json!({"attachment": {"type": "odd"}})),
    ];
    let path = home.session(&rows);
    let mut file = fs::File::options().append(true).open(path).unwrap();
    file.write_all(b"{\"type\": \xff\n[1]\n\n{\"type\":\"user\",\"message\":7}\n").unwrap();
    let mut t = home.open();
    let (steps, _) = all(t.as_mut());
    assert_eq!(steps.len(), 5);
    assert_eq!(
        t.unknown().into_iter().collect::<Vec<_>>(),
        [("attachment odd".into(), 1), ("newthing".into(), 1), ("not JSON".into(), 2)]
    );
}

#[test]
fn attachments_say_what_they_are() {
    let home = Home::new();
    let of = |n, a| row("attachment", n, n - 1, json!({ "attachment": a }));
    home.session(&[
        prompt(1, 0, "go"),
        of(2, json!({"type": "output_style", "style": "brief"})),
        of(3, json!({"type": "output_style_instructions", "content": "Be brief."})),
        of(4, json!({"type": "unknown_command_fallback"})),
    ]);
    let mut t = home.open();
    let (steps, _) = all(t.as_mut());
    let said = steps.iter().filter_map(|s| match &s.what {
        What::Context { kind, text } => Some((kind.as_str(), text.head.as_str())),
        _ => None,
    });
    let expected = [("output style", "brief"), ("output style", "Be brief."), ("unknown command", "")];
    assert_eq!(said.collect::<Vec<_>>(), expected);
    assert!(t.unknown().is_empty());
}

#[test]
fn a_large_session_gives_its_end_first() {
    let home = Home::new();
    let long = "y".repeat(100_000);
    let mut rows = vec![prompt(1, 0, "go")];
    rows.extend((2..120).map(|i| answer(i, i - 1, said(&long))));
    home.session(&rows);
    let (mut end, mut whole) = (vec![], vec![]);
    let read = home.open().read(&mut |p| {
        match p {
            Part::End { steps, .. } => end = steps,
            Part::All { steps, .. } => whole = steps,
            Part::More { .. } => {}
        }
        true
    });
    read.unwrap();
    assert_eq!(whole.len(), 119);
    assert!(end.len() >= 40 && whole.ends_with(&end));
}

#[test]
fn the_list_has_names_agents_and_a_memory() {
    let home = Home::new();
    let path = home.session(&[
        prompt(1, 0, "/clear"),
        prompt(2, 1, "fix the\nthing"),
        answer(3, 2, said("ok")),
        json!({"type": "cost-state", "totalCostUSD": 1.5, "modelUsage": {"opus": {"inputTokens": 1, "outputTokens": 2}}}),
    ]);
    let agent = |path: &str, meta: Value| {
        home.put(
            &format!("projects/-w/{ID}/subagents/{path}.jsonl"),
            &text(&[prompt(1, 0, "look"), call(2, 1, "in", "Agent", json!({}))]),
        );
        home.put(&format!("projects/-w/{ID}/subagents/{path}.meta.json"), &meta.to_string());
    };
    agent(
        "agent-a1",
        json!({"agentType": "Explore", "description": "Look", "toolUseId": "t1", "spawnDepth": 1, "finished": true}),
    );
    agent("agent-a2", json!({"agentType": "Explore", "description": "Below", "toolUseId": "in", "spawnDepth": 2}));
    agent("workflows/wf_1/agent-a3", json!({"agentType": "workflow-subagent"}));
    let journal = text(&[
        json!({"type": "started", "agentId": "a3", "label": "check", "phase": "Verify"}),
        json!({"type": "result", "agentId": "a3"}),
    ]);
    home.put(&format!("projects/-w/{ID}/subagents/workflows/wf_1/journal.jsonl"), &journal);
    home.put("projects/-w/agent-old.jsonl", &text(&[prompt(1, 0, "old")]));

    let homes = home.homes();
    assert!(list_quick(&homes).sessions.is_empty());
    let first = list(&homes);
    assert!(first.trouble.is_empty());
    let get = |l: &Listed, id: &str| l.sessions.iter().find(|s| s.id == id).unwrap().clone();
    let s = get(&first, ID);
    assert_eq!(
        (s.title.as_str(), s.named, s.children, s.cost, s.tokens),
        ("fix the thing", false, 3, Some(1.5), Some(3))
    );
    assert_eq!(
        (s.folder.as_str(), s.branch.as_str(), s.model.as_str(), s.status),
        ("/w", "main", "opus", Status::Done)
    );
    let a = get(&first, &format!("{ID}/a1"));
    assert_eq!((a.title.as_str(), a.parent.as_deref(), a.status, a.children), ("Look", Some(ID), Status::Done, 1));
    assert_eq!(get(&first, &format!("{ID}/a2")).parent, Some(format!("{ID}/a1")));
    let a = get(&first, &format!("{ID}/a3"));
    let info = a.agent.unwrap();
    assert_eq!(
        (info.name.as_str(), info.phase.as_str(), info.run.as_deref(), a.status),
        ("check", "Verify", Some("wf_1"), Status::Done)
    );
    assert_eq!(get(&first, &format!("{ID}/old")).title, "old");
    assert_eq!(list_quick(&homes).sessions, first.sessions);
    assert_eq!(list(&homes).sessions, first.sessions);

    let mut file = fs::File::options().append(true).open(path).unwrap();
    writeln!(file, "{}", json!({"type": "custom-title", "customTitle": "The name"})).unwrap();
    let s = get(&list(&homes), ID);
    assert_eq!((s.title.as_str(), s.named, s.cost), ("The name", true, Some(1.5)));
    assert_eq!(mode(&homes.cache.join("claude-sessions.json")), 0o600);
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn a_session_is_at_work_when_its_process_says_so() {
    let home = Home::new();
    home.session(&[prompt(1, 0, "go"), call(2, 1, "t1", "Bash", json!({"command": "sleep"}))]);
    let at_work = |pid: u32, status: &str| {
        let v = json!({"pid": pid, "sessionId": ID, "status": status, "name": "a name", "nameSource": "auto"});
        home.put(&format!("sessions/{pid}.json"), &v.to_string());
        let s = list(&home.homes()).sessions.remove(0);
        (s.status, s.title, s.named)
    };
    // no process has a number that high
    assert_eq!(at_work(2_000_000_000, "busy"), (Status::Unknown, "go".into(), false));
    let pid = std::process::id();
    assert_eq!(at_work(pid, "idle"), (Status::Unknown, "a name".into(), false));
    assert_eq!(at_work(pid, "busy").0, Status::Running);
    let (steps, turns) = all(home.open().as_mut());
    assert_eq!((steps[1].status, turns[0].status), (Status::Running, Status::Running));
}

#[test]
fn only_an_agent_speaks_as_the_agent() {
    let (steps, _) = steps(&[
        row("user", 1, 0, json!({"turnOrigin": "sdk", "message": {"content": "from a program"}})),
        answer(2, 1, json!({"type": "thinking", "thinking": "hm"})),
        answer(3, 2, said("hi")),
    ]);
    assert!(matches!(steps[0].what, What::Said { who: Who::Other, .. }));
    assert!(matches!(steps[1].what, What::Thought { .. }));
    assert!(matches!(steps[2].what, What::Said { who: Who::Agent, .. }));
}
