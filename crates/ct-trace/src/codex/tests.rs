//! A whole folder of Codex, made up: databases, logs and locks.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{Homes, Part, SessionInfo, Status, Trace, What};

const ONE: &str = "01990000-0000-7000-8000-000000000001";
const TWO: &str = "01990000-0001-7000-8000-000000000002";

struct Folder(tempfile::TempDir);

impl Folder {
    fn new() -> Folder {
        Folder(tempfile::tempdir().unwrap())
    }

    fn homes(&self) -> Homes {
        Homes { codex: self.0.path().into(), ..Homes::default() }
    }

    fn log(&self, id: &str) -> PathBuf {
        let day = self.0.path().join("sessions/2026/01/01");
        fs::create_dir_all(&day).unwrap();
        day.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl"))
    }

    fn write(&self, id: &str, lines: &[Value]) -> PathBuf {
        let path = self.log(id);
        fs::write(&path, text(lines)).unwrap();
        path
    }

    fn database(&self, name: &str, sql: &str) {
        rusqlite::Connection::open(self.0.path().join(name)).unwrap().execute_batch(sql).unwrap();
    }

    fn list(&self) -> crate::Listed {
        super::list(&self.homes())
    }

    fn open(&self, id: &str) -> Box<dyn Trace> {
        super::open(&self.homes(), &SessionInfo { id: id.into(), ..SessionInfo::default() }).unwrap()
    }
}

fn text(lines: &[Value]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

fn line(kind: &str, payload: Value) -> Value {
    json!({"timestamp": "2026-01-01T00:00:00.000Z", "type": kind, "payload": payload})
}

fn a_log(id: &str) -> Vec<Value> {
    vec![
        line("session_meta", json!({"id": id, "cwd": "/x", "source": "cli", "git": {"branch": "main"}})),
        line("event_msg", json!({"type": "task_started", "turn_id": "t"})),
        line("turn_context", json!({"model": "m", "effort": "high"})),
        line("event_msg", json!({"type": "user_message", "message": "fix it"})),
        line(
            "response_item",
            json!({"type": "function_call", "call_id": "c", "name": "shell_command",
            "arguments": "{\"command\":\"make\"}"}),
        ),
    ]
}

fn all(trace: &mut dyn Trace) -> (Vec<crate::Step>, Vec<crate::Turn>) {
    let mut got = None;
    trace
        .read(&mut |p| {
            if let Part::All { steps, turns, .. } = p {
                got = Some((steps, turns));
            }
            true
        })
        .unwrap();
    got.unwrap()
}

#[test]
fn the_list_without_a_database() {
    let f = Folder::new();
    f.write(ONE, &a_log(ONE));
    fs::write(f.0.path().join("session_index.jsonl"), json!({"id": ONE, "thread_name": "named"}).to_string()).unwrap();
    fs::write(f.log(TWO), "nothing of use\n").unwrap();
    let l = f.list();
    assert_eq!(l.sessions.len(), 1);
    let s = &l.sessions[0];
    assert_eq!((s.title.as_str(), s.named, s.folder.as_str(), s.branch.as_str()), ("named", true, "/x", "main"));
    assert_eq!((s.model.as_str(), s.agent.is_none()), ("m", true));
    // Why there is no database, and the log that can't be read.
    assert_eq!(l.trouble.len(), 2);
}

#[test]
fn the_list_from_an_older_database() {
    let f = Folder::new();
    // Neither names nor nicknames, and one row that isn't text.
    let source = json!({"subagent": {"thread_spawn": {"parent_thread_id": ONE, "agent_nickname": "Ada",
        "agent_role": "explorer"}}});
    f.database("state_4.sqlite", "create table threads (id text)");
    f.database(
        "state_5.sqlite",
        &format!(
            "create table threads (id text, rollout_path text, created_at integer, updated_at integer, source text,
               title text, first_user_message text);
             insert into threads values ('{ONE}', '/gone', 5, 9, 'cli', 'a\n b', 'a'), ('{TWO}', '/gone', 6, 7,
               '{source}', '', 'look'), (x'ff', '', 0, 0, '', '', '');"
        ),
    );
    let mut l = f.list();
    l.sessions.sort_by(|a, b| a.id.cmp(&b.id));
    assert_eq!((l.sessions.len(), l.trouble.len()), (2, 1));
    let (one, two) = (&l.sessions[0], &l.sessions[1]);
    assert_eq!((one.title.as_str(), one.updated, one.children, one.started), ("a b", 9.0, 1, Some(5.0)));
    assert_eq!((two.title.as_str(), two.parent.as_deref()), ("look", Some(ONE)));
    let agent = two.agent.as_ref().unwrap();
    assert_eq!((agent.name.as_str(), agent.kind.as_str(), agent.task.as_str()), ("Ada", "explorer", "look"));
}

#[test]
fn a_log_that_grows() {
    let f = Folder::new();
    let path = f.write(ONE, &a_log(ONE));
    let mut t = f.open(ONE);
    let (steps, turns) = all(&mut *t);
    // Nothing holds it, but it was written a moment ago.
    assert_eq!((steps.last().unwrap().status, turns[0].status), (Status::Running, Status::Running));
    assert_eq!(t.follow().unwrap(), None);
    let mut log = fs::OpenOptions::new().append(true).open(&path).unwrap();
    let back = line(
        "response_item",
        json!({"type": "function_call_output", "call_id": "c",
            "output": "Exit code: 0\nWall time: 1 seconds\nOutput:\nok"}),
    )
    .to_string();
    // Half a line is no line yet.
    log.write_all(&back.as_bytes()[..20]).unwrap();
    assert_eq!(t.follow().unwrap(), None);
    log.write_all(&back.as_bytes()[20..]).unwrap();
    log.write_all(b"\n").unwrap();
    let Some(Part::More { from, steps: new, .. }) = t.follow().unwrap() else { panic!("nothing new") };
    assert_eq!((from, new.len(), new[0].status), (steps.len() - 1, 1, Status::Done));
    assert_eq!(new[0].id, steps.last().unwrap().id);
    assert_eq!(t.raw(&new[0].from[1]).unwrap(), back);
    log.write_all(text(&[line("event_msg", json!({"type": "task_complete", "turn_id": "t"}))]).as_bytes()).unwrap();
    let Some(Part::More { turns, .. }) = t.follow().unwrap() else { panic!("nothing new") };
    assert_eq!((turns[0].status, t.info().status), (Status::Done, Status::Done));
}

/// Only macOS tells who holds a lock of this kind.
#[cfg(target_os = "macos")]
#[test]
fn only_a_thread_that_is_held_is_at_work() {
    let f = Folder::new();
    let path = f.write(ONE, &a_log(ONE));
    let locks = f.0.path().join("thread-writer-locks");
    fs::create_dir(&locks).unwrap();
    let lock = fs::File::create(locks.join(format!("{ONE}.lock"))).unwrap();
    // The turn is open, but the program went away.
    assert_eq!(f.list().sessions[0].status, Status::Unknown);
    lock.lock().unwrap();
    assert_eq!(f.list().sessions[0].status, Status::Running);
    let mut log = fs::OpenOptions::new().append(true).open(&path).unwrap();
    log.write_all(text(&[line("event_msg", json!({"type": "task_complete", "turn_id": "t"}))]).as_bytes()).unwrap();
    assert_eq!(f.list().sessions[0].status, Status::Unknown);
}

/// Pack a log, and keep this much of what comes out.
fn pack(path: &Path, keep: impl Fn(usize) -> usize) {
    let packed = zstd::encode_all(&fs::read(path).unwrap()[..], 3).unwrap();
    fs::write(path.with_extension("jsonl.zst"), &packed[..keep(packed.len())]).unwrap();
    fs::remove_file(path).unwrap();
}

#[test]
fn a_packed_log_and_one_that_is_cut_off() {
    let f = Folder::new();
    let long = "x y ".repeat(20_000);
    let mut lines = a_log(ONE);
    lines.push(line("response_item", json!({"type": "function_call_output", "call_id": "c", "output": long})));
    pack(&f.write(ONE, &lines), |n| n);
    let mut t = f.open(ONE);
    let (steps, _) = all(&mut *t);
    let ran = steps.last().unwrap();
    let What::Ran { output, .. } = &ran.what else { panic!("not a command") };
    assert!(output.cut > 0 && output.len() == long.len());
    let What::Ran { output, .. } = t.full(ran).unwrap().what else { panic!("not a command") };
    assert_eq!((output.head, output.cut), (long, 0));
    assert_eq!(t.follow().unwrap(), None);

    // Texts that don't pack well, so that there is a block before the end.
    let mut n = 1u64;
    let mut noise = || {
        n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        format!("{n:x}")
    };
    let more = (0..40_000).map(|_| line("event_msg", json!({"type": "warning", "message": noise()})));
    let more: Vec<Value> = a_log(TWO).into_iter().chain(more).collect();
    pack(&f.write(TWO, &more), |n| n / 2);
    let (steps, _) = all(&mut *f.open(TWO));
    assert!(steps.len() > 1000);
    assert!(matches!(&steps.last().unwrap().what, What::Note { kind, .. } if kind == "cut off"));
}

#[test]
fn a_thread_that_only_the_database_has() {
    let f = Folder::new();
    let said = json!({"type": "userMessage", "id": "item-1", "content": [{"type": "text", "text": "hi"}]});
    let picture = json!({"type": "imageGeneration", "id": "g", "status": "completed", "result": "QUJD"});
    f.database(
        "thread_history_1.sqlite",
        &format!(
            "create table thread_turns (thread_id text, turn_id text, rollout_ordinal integer, status text,
               error_json text, started_at integer, duration_ms integer);
             create table thread_items (thread_id text, turn_id text, item_id text, rollout_ordinal integer,
               created_at_ms integer, item_json text, item_type text);
             insert into thread_turns values ('{ONE}', 't', 1, 'inProgress', null, 5, null);
             insert into thread_items values ('{ONE}', 't', 'item-1', 2, 5000, '{said}', 'userMessage'),
               ('{ONE}', 't', 'g', 3, 6000, '{picture}', 'imageGeneration');"
        ),
    );
    let mut t = f.open(ONE);
    let (steps, turns) = all(&mut *t);
    assert_eq!((steps.len(), turns.len(), turns[0].asked.as_str()), (2, 1, "hi"));
    assert_eq!(turns[0].status, Status::Interrupted);
    assert_eq!(t.picture(&steps[1], 0).unwrap(), b"ABC");
    assert_eq!(t.raw(&steps[0].from[0]).unwrap(), said.to_string());
}
