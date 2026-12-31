//! Every session there is. Of each file only the beginning and the end are read, and what they say is remembered, so
//! that the next list only looks at files that have changed.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::json::{any, n, s, yes};
use super::live::{self, Live};
use super::row::{self, Piece};
use crate::text::one_line;
use crate::{AgentInfo, Harness, Homes, Listed, Place, SessionInfo, Status, What};

/// Count this up when what is remembered of a file changes its meaning.
const VERSION: u32 = 1;
const REMEMBERED: &str = "claude-sessions.json";
/// The harness writes a session's names again and again, so that they are in the last 36 KB of every file here.
const TAIL: u64 = 64 << 10;
const MOST: u64 = 4 << 20;
const TITLE: usize = 300;
/// Seconds an agent can be silent and still count as at work.
const FRESH: f64 = 900.0;

#[derive(Default, Serialize, Deserialize)]
struct Memory {
    version: u32,
    /// The folder it is about: another CLAUDE_CONFIG_DIR has other sessions.
    home: PathBuf,
    files: Vec<Seen>,
}

/// What is remembered of one file.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Seen {
    /// Below projects/.
    path: String,
    size: u64,
    time: i64,
    inode: u64,
    head: Head,
    tail: Tail,
    meta: Meta,
    /// The name in custom-title.json.
    given: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Head {
    /// The session the first row says it is of.
    session: String,
    folder: String,
    started: Option<f64>,
    asked: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Tail {
    custom: String,
    agent: String,
    ai: String,
    folder: String,
    branch: String,
    model: String,
    updated: Option<f64>,
    cost: Option<f64>,
    tokens: Option<u64>,
    /// d, f, i or "": how the last turn stands.
    end: String,
}

/// agent-ID.meta.json, beside an agent's log.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Meta {
    name: String,
    kind: String,
    phase: String,
    call: String,
    depth: u64,
    finished: bool,
    /// The agent that started it, when that isn't the session itself.
    owner: String,
}

struct Found {
    path: String,
    size: u64,
    time: i64,
    inode: u64,
    given: Option<String>,
}

/// Where a file belongs, as its path says.
struct Spot<'a> {
    session: &'a str,
    agent: Option<&'a str>,
    run: Option<&'a str>,
}

fn spot<'a>(path: &'a str, head: &'a Head) -> Spot<'a> {
    let parts: Vec<&str> = path.split('/').collect();
    let last = parts.last().and_then(|f| f.strip_suffix(".jsonl")).unwrap_or("");
    let agent = last.strip_prefix("agent-").or(last.strip_prefix("workflow-agent-"));
    match (parts.as_slice(), agent) {
        ([_, _], None) => Spot { session: last, agent: None, run: None },
        // the older layout has them beside the sessions, and only their rows say whose they are
        ([_, _], agent) => Spot { session: &head.session, agent, run: None },
        ([_, session, "subagents", "workflows", run, _], agent) => Spot { session, agent, run: Some(run) },
        ([_, session, ..], agent) => Spot { session, agent, run: None },
        _ => Spot { session: last, agent: None, run: None },
    }
}

/// What the last list found, without looking at the disk for anything but that.
#[must_use]
pub fn quick(homes: &Homes) -> Listed {
    let memory = remembered(homes).unwrap_or_default();
    Listed { sessions: sessions(homes, &memory.files, &HashMap::new()), trouble: vec![] }
}

#[must_use]
pub fn list(homes: &Homes) -> Listed {
    let projects = homes.claude.join("projects");
    let trouble = Mutex::new(vec![]);
    let complain = |t: String| trouble.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(t);
    let folders: Vec<PathBuf> = match std::fs::read_dir(&projects) {
        Ok(d) => d.flatten().map(|e| e.path()).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => {
            complain(format!("{}: {e}", projects.display()));
            vec![]
        }
    };
    let found: Vec<Found> = in_threads(&folders, |f| walk(&projects, f, &complain)).into_iter().flatten().collect();
    let live = live::all(&homes.claude);
    let memory = remembered(homes).unwrap_or_default();
    let mut old: HashMap<String, Seen> = memory.files.into_iter().map(|s| (s.path.clone(), s)).collect();
    let known = old.len();
    let work: Vec<(Found, Option<Seen>)> = found
        .into_iter()
        .map(|f| (old.remove(&f.path).map(|o| (f.path.clone(), o)), f))
        .map(|(o, f)| (f, o.map(|o| o.1)))
        .collect();
    let looked = in_threads(&work, |(f, old)| look(&projects, f, old.as_ref()));
    let mut changed = known != work.len();
    let mut files = Vec::with_capacity(work.len());
    for (seen, (f, _)) in looked.into_iter().zip(&work) {
        match seen {
            Ok((seen, new)) => {
                changed |= new;
                files.push(seen);
            }
            Err(e) => complain(format!("{}: {e}", projects.join(&f.path).display())),
        }
    }
    changed |= owners(&projects, &mut files);
    let sessions = sessions(homes, &files, &live);
    if changed {
        let memory = Memory { version: VERSION, home: homes.claude.clone(), files };
        if let Err(e) = remember(homes, &memory) {
            complain(format!("{}: {e}", homes.cache.display()));
        }
    }
    let trouble = trouble.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    Listed { sessions, trouble }
}

/// Do this with each of them on a few threads, and give what comes of it in their order.
fn in_threads<T: Sync, R: Send>(of: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism().map_or(4, usize::from).clamp(1, 8).min(of.len());
    let next = AtomicUsize::new(0);
    let one = || {
        let mut out = vec![];
        while let Some((i, t)) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|i| Some((i, of.get(i)?))) {
            out.push((i, work(t)));
        }
        out
    };
    let mut all: Vec<(usize, R)> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..threads).map(|_| s.spawn(one)).collect();
        threads.into_iter().filter_map(|t| t.join().ok()).flatten().collect()
    });
    all.sort_by_key(|(i, _)| *i);
    all.into_iter().map(|(_, r)| r).collect()
}

fn remembered(homes: &Homes) -> Option<Memory> {
    let m: Memory = serde_json::from_slice(&std::fs::read(homes.cache.join(REMEMBERED)).ok()?).ok()?;
    (m.version == VERSION && m.home == homes.claude).then_some(m)
}

/// In one step, so that nobody ever reads a half of it.
fn remember(homes: &Homes, memory: &Memory) -> std::io::Result<()> {
    std::fs::create_dir_all(&homes.cache)?;
    let new = homes.cache.join(format!("{REMEMBERED}.{}", std::process::id()));
    let text = serde_json::to_vec(memory)?;
    let _ = std::fs::remove_file(&new);
    let done = File::options().write(true).create_new(true).mode(0o600).open(&new).and_then(|mut f| f.write_all(&text));
    let done = done.and_then(|()| std::fs::rename(&new, homes.cache.join(REMEMBERED)));
    if done.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    done
}

/// The logs in the folder of one project.
fn walk(projects: &Path, folder: &Path, complain: &(dyn Fn(String) + Sync)) -> Vec<Found> {
    let mut out = vec![];
    for e in entries(folder, complain) {
        let path = e.path();
        if is_log(&path) {
            let given = given_name(&path.with_extension(""));
            out.extend(stat(projects, &path).map(|f| Found { given, ..f }));
        } else if e.file_type().is_ok_and(|t| t.is_dir()) {
            agents(projects, &path.join("subagents"), complain, &mut out);
        }
    }
    out
}

fn agents(projects: &Path, folder: &Path, complain: &(dyn Fn(String) + Sync), out: &mut Vec<Found>) {
    for e in entries(folder, complain) {
        let path = e.path();
        if is_log(&path) && path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("agent-")) {
            out.extend(stat(projects, &path));
        } else if e.file_name() == "workflows" {
            for run in entries(&path, complain).filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
                agents(projects, &run.path(), complain, out);
            }
        }
    }
}

fn entries(folder: &Path, complain: &(dyn Fn(String) + Sync)) -> impl Iterator<Item = std::fs::DirEntry> {
    let dir = match std::fs::read_dir(folder) {
        Ok(d) => Some(d),
        Err(e) => {
            if !matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) {
                complain(format!("{}: {e}", folder.display()));
            }
            None
        }
    };
    dir.into_iter().flatten().flatten()
}

fn is_log(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "jsonl")
}

fn stat(projects: &Path, path: &Path) -> Option<Found> {
    let meta = std::fs::metadata(path).ok().filter(std::fs::Metadata::is_file)?;
    let path = path.strip_prefix(projects).ok()?.to_str()?.to_string();
    Some(Found {
        path,
        size: meta.len(),
        time: meta.mtime() * 1_000_000_000 + meta.mtime_nsec(),
        inode: meta.ino(),
        given: None,
    })
}

fn given_name(folder: &Path) -> Option<String> {
    let v: Value = serde_json::from_slice(&std::fs::read(folder.join("custom-title.json")).ok()?).ok()?;
    Some(s(&v, "customTitle").into())
}

/// What is known of a file, and whether that is new.
fn look(projects: &Path, f: &Found, old: Option<&Seen>) -> std::io::Result<(Seen, bool)> {
    let given = f.given.clone().unwrap_or_default();
    let path = projects.join(&f.path);
    if let Some(old) = old.filter(|o| (o.size, o.time, o.inode) == (f.size, f.time, f.inode)) {
        let mut seen = old.clone();
        // an agent can be said to have finished after its last row
        if !seen.meta.finished && seen.tail.end.is_empty() && !seen.meta.kind.is_empty() {
            seen.meta.finished = meta(&path).finished;
        }
        let new = seen.given != given || seen.meta.finished != old.meta.finished;
        return Ok((Seen { given, ..seen }, new));
    }
    let log = File::open(&path)?;
    // when it has only grown, its beginning is what it was
    let old = old.filter(|o| o.inode == f.inode && o.size <= f.size);
    let head = match old {
        Some(o) if !o.head.asked.is_empty() => o.head.clone(),
        _ => head(&log)?,
    };
    let tail = tail(&log, f.size, old.map(|o| o.tail.clone()).unwrap_or_default())?;
    let mut meta = if f.path.contains("agent-") { meta(&path) } else { Meta::default() };
    meta.owner = old.map(|o| o.meta.owner.clone()).unwrap_or_default();
    Ok((Seen { path: f.path.clone(), size: f.size, time: f.time, inode: f.inode, head, tail, meta, given }, true))
}

/// The first rows, up to the first thing that was asked.
fn head(log: &File) -> std::io::Result<Head> {
    let mut head = Head::default();
    let mut typed = String::new();
    let mut from = BufReader::with_capacity(32 << 10, log);
    let (mut line, mut read) = (vec![], 0);
    while read < MOST && from.read_until(b'\n', &mut line)? > 0 {
        read += line.len() as u64;
        let v: Value = serde_json::from_slice(&line).unwrap_or_default();
        line.clear();
        if head.session.is_empty() {
            head.session = s(&v, "sessionId").into();
        }
        if head.folder.is_empty() {
            head.folder = s(&v, "cwd").into();
        }
        head.started = head.started.or_else(|| super::json::time(s(&v, "timestamp")));
        if !matches!(s(&v, "type"), "user" | "attachment") {
            continue;
        }
        if let Some(asked) = asked(v) {
            // a session often begins with /clear or /model, which says nothing about it
            if !asked.starts_with('/') {
                head.asked = asked;
                return Ok(head);
            }
            if typed.is_empty() {
                typed = asked;
            }
        }
    }
    head.asked = typed;
    Ok(head)
}

fn asked(v: Value) -> Option<String> {
    row::of_value(v, 4000).parts.into_iter().find_map(|p| match p {
        Piece::Step { what: What::Said { text, .. }, asked: true, .. } => Some(one_line(&text.head, TITLE)),
        _ => None,
    })
}

/// The last rows. was is what was known before the file had grown.
fn tail(log: &File, size: u64, was: Tail) -> std::io::Result<Tail> {
    let mut take = TAIL;
    loop {
        let from = size.saturating_sub(take);
        let mut text = vec![0; usize::try_from(size - from).unwrap_or(0)];
        log.read_exact_at(&mut text, from)?;
        let start = if from == 0 { 0 } else { memchr::memchr(b'\n', &text).map_or(text.len(), |n| n + 1) };
        let mut tail = Tail::default();
        for line in text[start..].split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            last_rows(&mut tail, line);
        }
        // one row can be larger than all that was read
        if (tail.updated.is_some() && !tail.model.is_empty()) || from == 0 || take >= MOST {
            return Ok(was.then(tail));
        }
        take *= 8;
    }
}

impl Tail {
    /// What was known, with everything that is said anew.
    fn then(self, new: Tail) -> Tail {
        let or = |a: String, b: String| if a.is_empty() { b } else { a };
        Tail {
            custom: or(new.custom, self.custom),
            agent: or(new.agent, self.agent),
            ai: or(new.ai, self.ai),
            folder: or(new.folder, self.folder),
            branch: or(new.branch, self.branch),
            model: or(new.model, self.model),
            updated: new.updated.or(self.updated),
            cost: new.cost.or(self.cost),
            tokens: new.tokens.or(self.tokens),
            end: new.end,
        }
    }
}

fn last_rows(t: &mut Tail, line: &[u8]) {
    // most of the notes at the end say nothing that is wanted here
    let wanted = [&b"{\"type\":\"api-request"[..], b"{\"type\":\"data-flow", b"{\"type\":\"file-history"];
    if wanted.iter().any(|w| line.starts_with(w)) {
        return;
    }
    let Ok(v) = serde_json::from_slice::<Value>(line) else { return };
    let put = |to: &mut String, key: &str| {
        if !s(&v, key).is_empty() {
            *to = one_line(s(&v, key), TITLE);
        }
    };
    match s(&v, "type") {
        "custom-title" => put(&mut t.custom, "customTitle"),
        "agent-name" => put(&mut t.agent, "agentName"),
        "ai-title" => put(&mut t.ai, "aiTitle"),
        "relocated" => put(&mut t.folder, "relocatedCwd"),
        "cost-state" => {
            t.cost = v.get("totalCostUSD").and_then(Value::as_f64).or(t.cost);
            t.tokens = tokens(&v).or(t.tokens);
        }
        "user" | "assistant" | "system" | "attachment" => {
            put(&mut t.branch, "gitBranch");
            let rec = row::of_value(v, 200);
            t.updated = rec.when.or(t.updated);
            if let Some((status, _)) = &rec.turn {
                t.end = letter(*status).into();
            } else if !rec.model.is_empty() || rec.parts.iter().any(|p| matches!(p, Piece::Step { asked: true, .. })) {
                t.end.clear();
            }
            if !rec.model.is_empty() {
                t.model = rec.model;
            }
        }
        _ => {}
    }
}

fn tokens(v: &Value) -> Option<u64> {
    let models = v.get("modelUsage")?.as_object()?;
    let of = |m: &Value| {
        let keys = ["inputTokens", "outputTokens", "cacheReadInputTokens", "cacheCreationInputTokens"];
        keys.iter().filter_map(|k| n(m, k)).sum::<u64>()
    };
    Some(models.values().map(of).sum())
}

fn letter(s: Status) -> &'static str {
    match s {
        Status::Done => "d",
        Status::Failed => "f",
        Status::Interrupted => "i",
        _ => "",
    }
}

fn meta(log: &Path) -> Meta {
    let read = |p: &Path| std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let v = read(&log.with_extension("meta.json")).unwrap_or_default();
    let mut m = Meta {
        name: one_line(any(&v, &["name", "description"]), TITLE),
        kind: s(&v, "agentType").into(),
        phase: s(&v, "workflowPhase").into(),
        call: s(&v, "toolUseId").into(),
        depth: n(&v, "spawnDepth").unwrap_or(0),
        finished: yes(&v, "finished"),
        owner: String::new(),
    };
    if !m.finished && log.components().any(|c| c.as_os_str() == "workflows") {
        from_journal(log, &mut m);
    }
    m
}

/// The journal of a workflow's run has the label and phase of each agent, and a row with its result when it has ended.
fn from_journal(log: &Path, m: &mut Meta) {
    let Some(id) = log.file_stem().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix("agent-")) else { return };
    let journal = std::fs::read(log.with_file_name("journal.jsonl")).unwrap_or_default();
    for line in journal.split(|b| *b == b'\n').filter(|l| memchr::memmem::find(l, id.as_bytes()).is_some()) {
        let v: Value = serde_json::from_slice(line).unwrap_or_default();
        if s(&v, "agentId") != id {
            continue;
        }
        m.finished |= s(&v, "type") == "result";
        if s(&v, "type") == "started" {
            if m.name.is_empty() {
                m.name = one_line(s(&v, "label"), TITLE);
            }
            if m.phase.is_empty() {
                m.phase = s(&v, "phase").into();
            }
        }
    }
}

/// Which of these are in a log. It is gone through piece by piece: a log can be larger than the memory it is worth.
fn which(mut log: impl Read, mut wanted: Vec<(usize, &[u8])>, piece: usize) -> Vec<usize> {
    // the end of a piece is kept, for one that begins in it
    let keep = wanted.iter().map(|w| w.1.len()).max().unwrap_or(1).saturating_sub(1);
    let mut text = vec![0; piece + keep];
    let (mut kept, mut out) = (0, vec![]);
    while !wanted.is_empty() {
        let n = match log.read(&mut text[kept..]) {
            Ok(0) => break,
            Ok(n) => kept + n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        wanted.retain(|(i, call)| {
            let there = memchr::memmem::find(&text[..n], call).is_some();
            if there {
                out.push(*i);
            }
            !there
        });
        kept = keep.min(n);
        text.copy_within(n - kept..n, 0);
    }
    out
}

/// An agent of an agent lies in the same folder as the others: only the log that has the call says who started it.
fn owners(projects: &Path, files: &mut [Seen]) -> bool {
    let folder = |p: &str| p.rsplit_once('/').map_or("", |(f, _)| f).to_string();
    let wanted: Vec<usize> = (0..files.len())
        .filter(|i| files[*i].meta.depth > 1 && files[*i].meta.owner.is_empty() && !files[*i].meta.call.is_empty())
        .collect();
    let folders: HashSet<String> = wanted.iter().map(|i| folder(&files[*i].path)).collect();
    let near: Vec<usize> = (0..files.len()).filter(|i| folders.contains(&folder(&files[*i].path))).collect();
    let mut calls: Vec<(usize, String)> = vec![];
    for found in in_threads(&near, |i| {
        let f = &files[*i];
        let ours = wanted.iter().copied().filter(|w| {
            *w != *i && files[*w].meta.depth == f.meta.depth + 1 && folder(&files[*w].path) == folder(&f.path)
        });
        let ours: Vec<(usize, &[u8])> = ours.map(|w| (w, files[w].meta.call.as_bytes())).collect();
        let id = spot(&f.path, &f.head).agent.unwrap_or("").to_string();
        let log = if ours.is_empty() { None } else { File::open(projects.join(&f.path)).ok() };
        let has = log.map(|l| which(l, ours, 1 << 20)).unwrap_or_default();
        has.into_iter().map(|w| (w, id.clone())).collect::<Vec<_>>()
    }) {
        calls.extend(found);
    }
    let any = !calls.is_empty();
    calls.into_iter().for_each(|(i, id)| files[i].meta.owner = id);
    any
}

fn sessions(homes: &Homes, files: &[Seen], live: &HashMap<String, Live>) -> Vec<SessionInfo> {
    let projects = homes.claude.join("projects");
    let mut at: HashMap<String, usize> = HashMap::with_capacity(files.len());
    let mut out: Vec<SessionInfo> = Vec::with_capacity(files.len());
    for f in files {
        let info = session(&projects, f, live);
        // the same agent can be in the old place and in the new one: the longer log has all of it
        match at.get(&info.id) {
            Some(i) if out[*i].bytes >= info.bytes => {}
            Some(i) => out[*i] = info,
            None => {
                at.insert(info.id.clone(), out.len());
                out.push(info);
            }
        }
    }
    let parents: Vec<usize> = out.iter().filter_map(|s| at.get(s.parent.as_ref()?).copied()).collect();
    parents.into_iter().for_each(|i| out[i].children += 1);
    out
}

fn session(projects: &Path, f: &Seen, live: &HashMap<String, Live>) -> SessionInfo {
    let spot = spot(&f.path, &f.head);
    let now = live.get(spot.session);
    let now_is = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    let (t, m) = (&f.tail, &f.meta);
    let names: [&str; 5] = match spot.agent {
        Some(_) => [&m.name, &t.custom, &t.agent, "", ""],
        None => [&f.given, &t.custom, &t.agent, &t.ai, now.map_or("", |l| &l.name)],
    };
    let name = names.into_iter().find(|n| !n.is_empty());
    let updated = t.updated.unwrap_or(f.time as f64 / 1e9);
    let ended = match t.end.as_str() {
        "d" => Status::Done,
        "f" => Status::Failed,
        "i" => Status::Interrupted,
        _ => Status::Unknown,
    };
    let status = match (spot.agent, now) {
        (None, Some(l)) if l.busy => Status::Running,
        // an agent has no file that says it is at work: it is, when nothing says it has ended, its session is there
        // and it has written something lately
        (Some(_), Some(l)) if !m.finished && ended == Status::Unknown && updated >= l.since.max(now_is - FRESH) => {
            Status::Running
        }
        (Some(_), _) if m.finished && ended == Status::Unknown => Status::Done,
        _ => ended,
    };
    let owner = if m.owner.is_empty() { spot.session.to_string() } else { format!("{}/{}", spot.session, m.owner) };
    SessionInfo {
        id: spot.agent.map_or_else(|| spot.session.to_string(), |a| format!("{}/{a}", spot.session)),
        harness: Some(Harness::Claude),
        place: Place { file: Some(projects.join(&f.path)), database: None },
        title: one_line(name.unwrap_or(&f.head.asked), TITLE),
        named: name.is_some() && now.is_none_or(|l| l.named || name != Some(l.name.as_str())),
        folder: if t.folder.is_empty() { f.head.folder.clone() } else { t.folder.clone() },
        branch: t.branch.clone(),
        model: t.model.clone(),
        status,
        started: f.head.started,
        updated,
        tokens: t.tokens,
        cost: t.cost,
        bytes: f.size,
        parent: spot.agent.map(|_| owner),
        agent: spot.agent.map(|_| AgentInfo {
            name: m.name.clone(),
            kind: m.kind.clone(),
            task: f.head.asked.clone(),
            run: spot.run.map(Into::into),
            phase: m.phase.clone(),
            call: Some(m.call.clone()).filter(|c| !c.is_empty()),
        }),
        ..SessionInfo::default()
    }
}

#[cfg(test)]
mod tests {
    use super::which;

    #[test]
    fn found_across_the_pieces() {
        let text = b"..one....two...three";
        let wanted: Vec<(usize, &[u8])> = vec![(1, b"one"), (2, b"two"), (3, b"three"), (4, b"four"), (5, b"onetwo")];
        for piece in 1..25 {
            let mut found = which(&text[..], wanted.clone(), piece);
            found.sort_unstable();
            assert_eq!(found, [1, 2, 3], "{piece}");
        }
    }
}
