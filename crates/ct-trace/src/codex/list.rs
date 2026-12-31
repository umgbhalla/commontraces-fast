//! Every thread there is: from the state database, and from the logs on the disk that it doesn't know.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::Connection;
use serde_json::Value;

use super::calls::text;
use super::items::Keep;
use super::rollout::{self, Lines};
use super::steps::Builder;
use super::{db, steps};
use crate::text::one_line;
use crate::{AgentInfo, Harness, Listed, Place, SessionInfo, Status, What, Who};

type Files = HashMap<String, (PathBuf, u64)>;

pub fn list(home: &Path) -> Listed {
    let mut trouble = vec![];
    // The names on the disk and the database are read at the same time.
    let (mut files, stored) = std::thread::scope(|s| {
        let files = s.spawn(|| rollout::all(home));
        let stored = from_database(home);
        (files.join().unwrap_or_default(), stored)
    });
    let mut sessions = match stored {
        Ok((sessions, wrong)) => {
            if wrong > 0 {
                trouble.push(format!("codex: {wrong} threads in the database can't be read"));
            }
            sessions
        }
        Err(why) => {
            if !files.is_empty() {
                trouble.push(format!("codex: the list is made from the logs alone, because {why}"));
            }
            vec![]
        }
    };
    let known = !sessions.is_empty();
    for s in &mut sessions {
        if let Some((path, bytes)) = files.remove(&s.id) {
            s.archived |= path.parent().is_some_and(|p| p.ends_with("archived_sessions"));
            s.place.file = Some(path);
            s.bytes = bytes;
        }
    }
    // Codex leaves a file without anything in it when it goes away right after it began.
    let before = files.len();
    files.retain(|_, (_, bytes)| *bytes > 0);
    let (empty, (new, unreadable)) = (before - files.len(), from_logs(files));
    for (n, what) in [(empty, "are empty"), (unreadable, "can't be read")] {
        if n > 0 {
            trouble.push(format!("codex: {n} logs {what}"));
        }
    }
    sessions.extend(new);
    if !known {
        name(home, &mut sessions);
    }
    count_children(&mut sessions);
    mark_running(home, &mut sessions);
    Listed { sessions, trouble }
}

fn count_children(sessions: &mut [SessionInfo]) {
    let mut children: HashMap<String, usize> = HashMap::new();
    for p in sessions.iter().filter_map(|s| s.parent.as_ref()) {
        *children.entry(p.clone()).or_default() += 1;
    }
    for s in sessions {
        s.children = children.get(&s.id).copied().unwrap_or(0);
    }
}

/// Only a thread that some program holds, or that was written to a moment ago, can be at work.
fn mark_running(home: &Path, sessions: &mut [SessionInfo]) {
    let locks = std::fs::read_dir(home.join("thread-writer-locks")).into_iter().flatten().flatten();
    let held: Vec<String> =
        locks.filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".lock")?.to_string())).collect();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    for s in sessions.iter_mut().filter(|s| now - s.updated < 600.0 || held.contains(&s.id)) {
        if s.place.file.as_deref().is_some_and(|p| rollout::running(home, &s.id, p)) {
            s.status = Status::Running;
        }
    }
}

// ---- the database ----

/// The columns that are read, in this order. One that isn't there is null.
const COLUMNS: [(&str, &str); 19] = [
    ("rollout_path", "rollout_path"),
    ("created_at", "created_at"),
    ("updated_at", "updated_at"),
    ("recency_at", "recency_at"),
    ("source", "source"),
    ("cwd", "cwd"),
    ("name", "name"),
    ("title", "substr(title, 1, 1200)"),
    ("preview", "case when title = '' then substr(preview, 1, 1200) end"),
    ("first_user_message", "case when source like '{%' or title = '' then substr(first_user_message, 1, 1200) end"),
    ("tokens_used", "tokens_used"),
    ("archived", "archived"),
    ("git_branch", "git_branch"),
    ("agent_nickname", "agent_nickname"),
    ("agent_role", "agent_role"),
    ("agent_path", "agent_path"),
    ("model", "model"),
    ("reasoning_effort", "reasoning_effort"),
    ("thread_source", "thread_source"),
];

fn from_database(home: &Path) -> Result<(Vec<SessionInfo>, usize), String> {
    let path = db::newest(home, "state").ok_or("there is no state database")?;
    let db = db::open(&path)?;
    let there = db::columns(&db, "threads");
    if !there.iter().any(|c| c == "id") {
        // Asking says what is wrong with it: locked, not a database, no such table.
        let why = db.query_row("select count(id) from threads", [], |_| Ok(())).err();
        return Err(why.map_or("its list of threads can't be read".into(), |e| e.to_string()));
    }
    let has = |c: &str| there.iter().any(|t| t == c);
    let asked = COLUMNS.iter().map(|(name, ask)| {
        // The two that look at others need those as well.
        let whole =
            has(name) && (!ask.contains("title = ''") || has("title")) && (!ask.contains("source") || has("source"));
        if whole {
            ask
        } else if has(name) {
            name
        } else {
            "null"
        }
    });
    let ask = format!("select id, {} from threads", asked.collect::<Vec<_>>().join(", "));
    let parents = edges(&db);
    let wrong = |e: rusqlite::Error| e.to_string();
    let mut ask = db.prepare(&ask).map_err(wrong)?;
    let mut rows = ask.query([]).map_err(wrong)?;
    let (mut out, mut bad) = (vec![], 0);
    while let Some(row) = rows.next().map_err(wrong)? {
        match read_row(row, &parents, home) {
            Some(s) => out.push(s),
            None => bad += 1,
        }
    }
    Ok((out, bad))
}

/// The parent of each thread that was started by another.
fn edges(db: &Connection) -> HashMap<String, String> {
    let ask = "select child_thread_id, parent_thread_id from thread_spawn_edges";
    let Ok(mut ask) = db.prepare(ask) else { return HashMap::new() };
    let Ok(rows) = ask.query_map([], |r| Ok((r.get(0)?, r.get(1)?))) else { return HashMap::new() };
    rows.flatten().collect()
}

fn read_row(row: &rusqlite::Row, parents: &HashMap<String, String>, home: &Path) -> Option<SessionInfo> {
    let id: String = row.get(0).ok()?;
    let at = |name: &str| COLUMNS.iter().position(|(n, _)| *n == name).map_or(0, |n| n + 1);
    let word = |name: &str| row.get_ref(at(name)).ok().and_then(|v| v.as_str().ok()).unwrap_or_default();
    let number = |name: &str| row.get_ref(at(name)).ok().and_then(|v| v.as_i64().ok()).unwrap_or(0);
    let about = About {
        source: word("source"),
        thread_source: word("thread_source"),
        nickname: word("agent_nickname"),
        role: word("agent_role"),
        path: word("agent_path"),
        task: word("first_user_message"),
    };
    let (parent, agent) = about.agent();
    let title =
        ["name", "title", "preview", "first_user_message"].iter().map(|c| word(c)).find(|t| !t.trim().is_empty());
    let updated = match number("recency_at") {
        0 => number("updated_at"),
        n => n,
    };
    let model = word("model").to_string();
    Some(SessionInfo {
        harness: Some(Harness::Codex),
        place: Place { file: Some(word("rollout_path").into()), database: Some(home.into()) },
        title: about.title(title.unwrap_or_default(), &agent),
        named: !word("name").trim().is_empty(),
        folder: word("cwd").into(),
        branch: word("git_branch").into(),
        model,
        effort: word("reasoning_effort").into(),
        archived: number("archived") != 0,
        started: Some(number("created_at") as f64).filter(|t| *t > 0.0),
        updated: updated as f64,
        tokens: u64::try_from(number("tokens_used")).ok().filter(|t| *t > 0),
        parent: parents.get(&id).cloned().or(parent),
        agent,
        id,
        ..SessionInfo::default()
    })
}

/// What says who started a thread.
struct About<'a> {
    source: &'a str,
    thread_source: &'a str,
    nickname: &'a str,
    role: &'a str,
    path: &'a str,
    task: &'a str,
}

impl About<'_> {
    /// Its parent, and what kind of agent it is. None for a thread that a person started.
    fn agent(&self) -> (Option<String>, Option<AgentInfo>) {
        let source: Value = if self.source.starts_with('{') {
            serde_json::from_str(self.source).unwrap_or_default()
        } else {
            Value::Null
        };
        let sub = source.get("subagent");
        let spawn = sub.and_then(|s| s.get("thread_spawn"));
        let from_spawn = |k: &str| spawn.map(|s| text(s, k)).unwrap_or_default();
        let or = |a: &str, b: &str| if a.is_empty() { b.to_string() } else { a.to_string() };
        let kind = match sub {
            Some(Value::String(s)) => s.replace('_', " "),
            // agent_job:ID: the id says nothing to anybody.
            Some(o) if spawn.is_none() => text(o, "other").split(':').next().unwrap_or_default().replace('_', " "),
            _ => String::new(),
        };
        let kind = match self.thread_source {
            _ if !kind.is_empty() || spawn.is_some() => kind,
            "" | "user" if self.source == "mcp" => "mcp".into(),
            "" | "user" if sub.is_none() => return (None, None),
            other => other.replace('_', " "),
        };
        let path = or(self.path, from_spawn("agent_path"));
        let name = or(self.nickname, from_spawn("agent_nickname"));
        let last = path.rsplit('/').next().unwrap_or_default().to_string();
        let task = one_line(self.task, 300);
        let agent = AgentInfo {
            name: or(&name, &last),
            kind: or(&or(self.role, from_spawn("agent_role")), &kind),
            // Newer versions encrypt what an agent is asked. The name of its task is left.
            task: if task.is_empty() && last != "root" { last.replace(['_', '-'], " ") } else { task },
            ..AgentInfo::default()
        };
        let parent = Some(from_spawn("parent_thread_id").to_string()).filter(|p| !p.is_empty());
        (parent, Some(agent))
    }

    fn title(&self, title: &str, agent: &Option<AgentInfo>) -> String {
        let title = one_line(title, 300);
        match agent {
            Some(a) if title.is_empty() => {
                [&a.task, &a.name, &a.kind].into_iter().find(|t| !t.is_empty()).cloned().unwrap_or_default()
            }
            _ => title,
        }
    }
}

// ---- the logs ----

/// Sessions from the first lines of their logs, and how many of those can't be read.
fn from_logs(files: Files) -> (Vec<SessionInfo>, usize) {
    let files: Vec<(String, (PathBuf, u64))> = files.into_iter().collect();
    let each = files.len().div_ceil(8).max(1);
    let read = |some: &[(String, (PathBuf, u64))]| -> Vec<Option<SessionInfo>> {
        some.iter().map(|(id, (path, bytes))| first_lines(id, path, *bytes)).collect()
    };
    std::thread::scope(|s| {
        let at_work: Vec<_> = files.chunks(each).map(|some| s.spawn(move || read(some))).collect();
        let all: Vec<_> = at_work.into_iter().filter_map(|w| w.join().ok()).flatten().collect();
        let bad = all.iter().filter(|s| s.is_none()).count() + files.len() - all.len();
        (all.into_iter().flatten().collect(), bad)
    })
}

/// What the beginning of a log says of its session: who and where, and the first thing that was asked.
fn first_lines(id: &str, path: &Path, bytes: u64) -> Option<SessionInfo> {
    let mut lines = Lines::open(path, 0).ok()?;
    let (_, first) = lines.next()?;
    let first: Value = serde_json::from_slice(first).ok()?;
    let meta = first.get("payload").unwrap_or(&first).clone();
    let mut built = Builder::new(Who::Person, Keep::Some);
    let mut asked = String::new();
    for _ in 0..40 {
        let Some((at, line)) = lines.next() else { break };
        built.line(at, line);
        let said = built.steps.last().and_then(|s| match &s.what {
            What::Said { who: Who::Person, text, .. } => Some(one_line(&text.head, 300)),
            _ => None,
        });
        if let Some(said) = said.filter(|_| asked.is_empty()) {
            asked = said;
        }
        if !asked.is_empty() && !built.model.is_empty() {
            break;
        }
    }
    let source = meta.get("source").map(|s| s.as_str().map_or_else(|| s.to_string(), String::from)).unwrap_or_default();
    let about = About {
        source: &source,
        thread_source: text(&meta, "thread_source"),
        nickname: text(&meta, "agent_nickname"),
        role: text(&meta, "agent_role"),
        path: text(&meta, "agent_path"),
        task: &asked,
    };
    let (parent, agent) = about.agent();
    let written = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let written = written.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs_f64());
    Some(SessionInfo {
        id: id.into(),
        harness: Some(Harness::Codex),
        place: Place { file: Some(path.into()), database: None },
        title: about.title(&asked, &agent),
        folder: text(&meta, "cwd").into(),
        branch: meta.get("git").map(|g| text(g, "branch").to_string()).unwrap_or_default(),
        model: built.model,
        effort: built.effort,
        archived: path.parent().is_some_and(|p| p.ends_with("archived_sessions")),
        started: steps::seconds(text(&meta, "timestamp")),
        updated: written,
        bytes,
        parent,
        agent,
        ..SessionInfo::default()
    })
}

/// The names in session_index.jsonl. The database has them all, so they are only needed without it.
fn name(home: &Path, sessions: &mut [SessionInfo]) {
    let index = std::fs::read(home.join("session_index.jsonl")).unwrap_or_default();
    let mut names = HashMap::new();
    for line in index.split(|b| *b == b'\n') {
        let Ok(v) = serde_json::from_slice::<Value>(line) else { continue };
        names.insert(text(&v, "id").to_string(), one_line(text(&v, "thread_name"), 300));
    }
    for s in sessions {
        if let Some(n) = names.remove(&s.id).filter(|n| !n.is_empty()) {
            s.title = n;
            s.named = true;
        }
    }
}
