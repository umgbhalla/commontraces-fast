//! Harnesses that keep sessions in SQLite: Cursor, OpenCode, Goose and Antigravity. One database can hold many
//! sessions, so a session is named "<database>#<id>". The database is opened read-only and never changed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ct_core::convert::{
    self, Att, ConvertError, IMG, Msg, args, blob_of, field, get, get_dict, items, join_some, join_strs, msg, or,
    push_said, summed_up, text_of, tool_call, user_queries,
};
use ct_core::json::{self, Value};
use ct_core::pictures::{MAX_IMAGE, image_kind};
use ct_core::unicode::{one_line, strip};
use ct_core::view::Format;
use ct_core::{Map, dict};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row};
use sha2::{Digest, Sha256};

#[derive(Debug)]
pub enum Error {
    Db(rusqlite::Error),
    Convert(ConvertError),
    Io(std::io::Error),
    /// In words, for the person.
    Other(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Db(e) => e.fmt(f),
            Error::Convert(e) => e.fmt(f),
            Error::Io(e) => e.fmt(f),
            Error::Other(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for Error {}
impl Error {
    /// Whether another program has the database locked.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
        matches!(self, Error::Db(e) if matches!(e.sqlite_error_code(), Some(DatabaseBusy | DatabaseLocked)))
    }
}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Db(e)
    }
}
impl From<ConvertError> for Error {
    fn from(e: ConvertError) -> Self {
        Error::Convert(e)
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}
type Result<T> = std::result::Result<T, Error>;
type Read = (Vec<Msg>, Value);

/// A path as SQLite's file: address.
fn uri(path: &Path, how: &str) -> String {
    use std::fmt::Write;
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let path = path.to_string_lossy();
    let path = if cfg!(windows) { "/".to_owned() + &path.replace('\\', "/") } else { path.into_owned() };
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) || (cfg!(windows) && b == b':') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out + how
}

/// Open a database to read it, and never to change it.
pub fn open(path: &Path) -> Result<Connection> {
    open_within(path, Duration::from_secs(5))
}

/// The same, waiting no longer than this for one that is locked.
fn open_within(path: &Path, wait: Duration) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let read = |how: &str| -> rusqlite::Result<Connection> {
        let db = Connection::open_with_flags(uri(path, how), flags)?;
        db.busy_timeout(wait)?;
        db.query_row("select count(*) from sqlite_master", [], |_| Ok(()))?;
        Ok(db)
    };
    // With no write access next to it for the -shm file, read it as a snapshot.
    Ok(read("?mode=ro").or_else(|_| read("?immutable=1"))?)
}

fn tables(db: &Connection) -> Result<HashSet<String>> {
    let mut q = db.prepare("select name from sqlite_master where type='table'")?;
    Ok(q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

fn has_all(t: &HashSet<String>, names: &[&str]) -> bool {
    names.iter().all(|n| t.contains(*n))
}

/// A column as text, whatever it was stored as. Null for null.
fn text(r: &Row, i: usize) -> rusqlite::Result<Option<String>> {
    Ok(match r.get_ref(i)? {
        ValueRef::Null => None,
        ValueRef::Integer(n) => Some(n.to_string()),
        ValueRef::Real(f) => Some(json::float_repr(f)),
        ValueRef::Text(b) | ValueRef::Blob(b) => Some(String::from_utf8_lossy(b).into_owned()),
    })
}

/// A column that holds JSON. Null when it doesn't.
fn column_json(r: &Row, i: usize) -> rusqlite::Result<Value> {
    Ok(match r.get_ref(i)? {
        ValueRef::Text(b) | ValueRef::Blob(b) => bytes_json(b),
        _ => Value::Null,
    })
}

fn bytes_json(b: &[u8]) -> Value {
    json::loads(&String::from_utf8_lossy(b)).unwrap_or_default()
}

fn bytes(r: &Row, i: usize) -> rusqlite::Result<Vec<u8>> {
    Ok(match r.get_ref(i)? {
        ValueRef::Text(b) | ValueRef::Blob(b) => b.to_vec(),
        _ => Vec::new(),
    })
}

fn size(r: &Row, i: usize) -> rusqlite::Result<u64> {
    Ok(r.get::<_, Option<i64>>(i)?.and_then(|n| u64::try_from(n).ok()).unwrap_or(0))
}

/// Unix seconds from a millisecond number or an ISO or SQLite timestamp.
fn time(v: ValueRef) -> f64 {
    let number = |n: f64| if n > 1e11 { n / 1000.0 } else { n };
    match v {
        ValueRef::Integer(n) => number(n as f64),
        ValueRef::Real(f) => number(f),
        ValueRef::Text(b) => std::str::from_utf8(b).map_or(0.0, iso_time),
        _ => 0.0,
    }
}

fn json_time(v: &Value) -> f64 {
    match v {
        Value::Str(s) => iso_time(s),
        v => v.as_f64().map_or(0.0, |n| if n > 1e11 { n / 1000.0 } else { n }),
    }
}

/// Unix seconds from an ISO timestamp, taken as UTC when it doesn't say. 0 when it isn't one.
#[must_use]
pub fn iso_time(s: &str) -> f64 {
    let s = s.replacen(' ', "T", 1);
    if let Ok(t) = s.parse::<jiff::Timestamp>() {
        return t.as_nanosecond() as f64 / 1e9;
    }
    let t = s.parse::<jiff::civil::DateTime>().ok().and_then(|t| t.to_zoned(jiff::tz::TimeZone::UTC).ok());
    t.map_or(0.0, |t| t.timestamp().as_nanosecond() as f64 / 1e9)
}

/// One session in a database.
#[derive(Clone, Debug, PartialEq)]
pub struct Listed {
    pub mtime: f64,
    /// Its id, or "" when the database is one session.
    pub id: String,
    pub title: String,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Harness {
    Cursor,
    CursorCli,
    OpenCode,
    Goose,
    Antigravity,
}

impl Harness {
    pub const ALL: [Harness; 5] =
        [Harness::Cursor, Harness::CursorCli, Harness::OpenCode, Harness::Goose, Harness::Antigravity];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Harness::Cursor => "cursor",
            Harness::CursorCli => "cursor-cli",
            Harness::OpenCode => "opencode",
            Harness::Goose => "goose",
            Harness::Antigravity => "antigravity",
        }
    }

    /// Which harness wrote a database, going by its tables.
    #[must_use]
    pub fn of(path: &Path) -> Option<Harness> {
        let t = tables(&open(path).ok()?).ok()?;
        if t.contains("cursorDiskKV") {
            Some(Harness::Cursor)
        } else if has_all(&t, &["meta", "blobs"]) {
            Some(Harness::CursorCli)
        } else if t.contains("session_v2") || has_all(&t, &["session", "message", "part"]) {
            Some(Harness::OpenCode)
        } else if has_all(&t, &["sessions", "messages"]) {
            Some(Harness::Goose)
        } else if has_all(&t, &["trajectory_meta", "steps", "trajectory_metadata_blob"]) {
            Some(Harness::Antigravity)
        } else {
            None
        }
    }

    /// The sessions in a database.
    pub fn sessions(self, path: &Path, include_sub: bool) -> Result<Vec<Listed>> {
        match self {
            Harness::Cursor => cursor_sessions(path),
            Harness::CursorCli => Ok(cursor_cli_sessions(path).unwrap_or_default()),
            Harness::OpenCode => opencode_sessions(path, include_sub),
            Harness::Goose => goose_sessions(path, include_sub),
            Harness::Antigravity => Ok(antigravity_sessions(path, include_sub).unwrap_or_default()),
        }
    }

    /// The sessions in a database, as quickly as they can be told: without measuring them. The size is 0, and the
    /// folder is given where the harness keeps it beside the title.
    pub fn quick_sessions(self, path: &Path) -> Result<Vec<(Listed, Option<String>)>> {
        let all = match self {
            Harness::OpenCode => return opencode_quick(path),
            Harness::Goose => return goose_quick(path),
            _ => self.sessions(path, false)?,
        };
        Ok(all.into_iter().map(|l| (l, None)).collect())
    }

    /// One session's messages, and its model.
    pub fn read(self, path: &Path, id: &str) -> Result<Read> {
        let db = open(path)?;
        match self {
            Harness::Cursor => from_cursor(&db, id),
            Harness::CursorCli => from_cursor_cli(&db),
            Harness::OpenCode => from_opencode(&db, id),
            Harness::Goose => from_goose(&db, id),
            Harness::Antigravity => from_antigravity(&db, path),
        }
    }
}

// OpenCode: 1.x keeps session, message and part; 2.x keeps session_v2 and session_message (assistant content
// inline, or in session_part).

fn sizes(db: &Connection, table: &str, column: &str, into: &mut HashMap<String, u64>) -> Result<()> {
    let mut q = db.prepare(&format!("select session_id, sum(length({column})) from {table} group by session_id"))?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        *into.entry(text(r, 0)?.unwrap_or_default()).or_default() += size(r, 1)?;
    }
    Ok(())
}

fn opencode_sessions(path: &Path, include_sub: bool) -> Result<Vec<Listed>> {
    let db = open(path)?;
    let t = tables(&db)?;
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    let mut read = |table: &str, size: &HashMap<String, u64>| -> Result<()> {
        let mut q = db.prepare(&format!("select id, title, time_updated, parent_id from {table}"))?;
        let mut rows = q.query([])?;
        let mut here = Vec::new();
        while let Some(r) = rows.next()? {
            let id = text(r, 0)?.unwrap_or_default();
            let size = size.get(&id).copied().unwrap_or(0);
            let sub = text(r, 3)?.is_some_and(|p| !p.is_empty());
            if !seen.contains(&id) && (include_sub || !sub) && size > 0 {
                out.push(Listed {
                    mtime: time(r.get_ref(2)?),
                    id: id.clone(),
                    title: text(r, 1)?.unwrap_or_default(),
                    size,
                });
            }
            here.push(id);
        }
        seen.extend(here);
        Ok(())
    };
    if has_all(&t, &["session_v2", "session_message"]) {
        let mut size = HashMap::new();
        sizes(&db, "session_message", "data", &mut size)?;
        if t.contains("session_part") {
            sizes(&db, "session_part", "data", &mut size)?;
        }
        read("session_v2", &size)?;
    }
    if has_all(&t, &["session", "message", "part"]) {
        let mut size = HashMap::new();
        sizes(&db, "part", "data", &mut size)?;
        read("session", &size)?;
    }
    Ok(out)
}

/// The sessions that have something in one of these tables. Where a table has an index by session, one row of it is
/// read for each session; elsewhere every row's start is.
fn not_empty(db: &Connection, tables: &[(&str, &str)]) -> Result<HashSet<String>> {
    let mut out = HashSet::new();
    for (table, column) in tables {
        let indexed: bool = db.query_row(
            "select exists(select 1 from pragma_index_list(?1) l
             where (select name from pragma_index_info(l.name) where seqno = 0) = 'session_id' and l.partial = 0)",
            [table],
            |r| r.get(0),
        )?;
        // jump from each session in the index to the next one
        let sql = if indexed {
            format!(
                "with recursive s(id) as (select min(session_id) from {table} union all
                 select (select min(session_id) from {table} where session_id > s.id) from s where s.id is not null)
                 select id from s where id is not null
                 and exists(select 1 from {table} where session_id = s.id and {column} <> '')"
            )
        } else {
            format!("select distinct session_id from {table} where {column} <> ''")
        };
        let mut q = db.prepare(&sql)?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            out.insert(text(r, 0)?.unwrap_or_default());
        }
    }
    Ok(out)
}

fn has_column(db: &Connection, table: &str, column: &str) -> Result<bool> {
    let sql = "select exists(select 1 from pragma_table_info(?1) where name = ?2)";
    Ok(db.query_row(sql, [table, column], |r| r.get(0))?)
}

fn opencode_quick(path: &Path) -> Result<Vec<(Listed, Option<String>)>> {
    let db = open(path)?;
    let t = tables(&db)?;
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    let mut newer = vec![("session_message", "data")];
    if t.contains("session_part") {
        newer.push(("session_part", "data"));
    }
    for (table, needs, holds) in [
        ("session_v2", ["session_v2", "session_message", "session_message"], newer),
        ("session", ["session", "message", "part"], vec![("part", "data")]),
    ] {
        if !has_all(&t, &needs) {
            continue;
        }
        let full = not_empty(&db, &holds)?;
        let folder = if has_column(&db, table, "directory")? { "directory" } else { "null" };
        let mut q = db.prepare(&format!("select id, title, time_updated, parent_id, {folder} from {table}"))?;
        let mut rows = q.query([])?;
        let mut here = Vec::new();
        while let Some(r) = rows.next()? {
            let id = text(r, 0)?.unwrap_or_default();
            let sub = text(r, 3)?.is_some_and(|p| !p.is_empty());
            if !seen.contains(&id) && !sub && full.contains(&id) {
                let (mtime, title) = (time(r.get_ref(2)?), text(r, 1)?.unwrap_or_default());
                let folder = text(r, 4)?.filter(|f| !f.is_empty());
                out.push((Listed { mtime, id: id.clone(), title, size: 0 }, folder));
            }
            here.push(id);
        }
        seen.extend(here);
    }
    Ok(out)
}

fn goose_quick(path: &Path) -> Result<Vec<(Listed, Option<String>)>> {
    let db = open(path)?;
    let full = not_empty(&db, &[("messages", "content_json")])?;
    let folder = if has_column(&db, "sessions", "working_dir")? { "working_dir" } else { "null" };
    let mut q = db.prepare(&format!("select id, name, updated_at, session_type, {folder} from sessions"))?;
    let mut rows = q.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let id = text(r, 0)?.unwrap_or_default();
        let sub = matches!(text(r, 3)?.as_deref(), Some("sub_agent" | "hidden"));
        if !sub && full.contains(&id) {
            let folder = text(r, 4)?.filter(|f| !f.is_empty());
            out.push((
                Listed { mtime: time(r.get_ref(2)?), id, title: text(r, 1)?.unwrap_or_default(), size: 0 },
                folder,
            ));
        }
    }
    Ok(out)
}

/// A file part with its bytes in it (a data: URL) is kept; one that only names a file is named.
fn oc_content(c: &Value, att: Att) -> String {
    let Value::List(l) = c else { return text_of(c, att) };
    let named = l.iter().map(|b| {
        if !b.at("type").is("file") || (att.is_some() && blob_of(b).is_some()) {
            return b.clone();
        }
        let name = or(or(b.at("name"), b.at("filename")), b.at("mime"));
        let name = if name.truthy() { name.py_str() } else { String::new() };
        dict! { "type" => "text", "text" => format!("[file: {name}]") }.into()
    });
    text_of(&Value::List(named.collect()), att)
}

fn oc_tool_output(state: &Value, att: &mut Vec<Value>) -> Result<String> {
    let status = get(state, "status")?;
    if status.is("completed") {
        let out = if state.as_dict().is_some_and(|d| d.contains_key("output")) {
            text_of(state.at("output"), None)
        } else {
            oc_content(state.at("content"), Some(att))
        };
        let files = state.at("attachments");
        let more = if files.as_list().is_some() { oc_content(files, Some(att)) } else { String::new() };
        return Ok(join_strs([out, more]));
    }
    if status.is("error") {
        let e = state.at("error");
        let said = match e {
            Value::Dict(d) => d.get("message").map(Value::py_str).unwrap_or_default(),
            e if e.truthy() => e.py_str(),
            _ => String::new(),
        };
        return Ok(format!("Error: {said}"));
    }
    Ok(format!("[{}]", if status.truthy() { status.py_str() } else { "no result".into() }))
}

/// What one model call said, thought and did, until it is a message.
#[derive(Default)]
struct Turn {
    text: Vec<Value>,
    think: Vec<Value>,
    calls: Vec<Value>,
    results: Vec<Msg>,
}

impl Turn {
    /// A tool OpenCode ran, with its result.
    fn tool(&mut self, id: &Value, name: &Value, state: &Value) -> Result<()> {
        let input = match state.as_dict() {
            Some(d) => d.get("input").cloned().unwrap_or(Map::new().into()),
            None => Map::new().into(),
        };
        self.calls.push(tool_call(id, name, args(&input)));
        let mut att = Vec::new();
        let out = oc_tool_output(state, &mut att)?;
        self.results.push(msg("tool", out, vec![("toolCallId", id.clone()), ("attachments", att.into())]));
        Ok(())
    }

    fn end(&mut self, msgs: &mut Vec<Msg>, model: &Value) -> Result<()> {
        let t = std::mem::take(self);
        if !(t.text.is_empty() && t.think.is_empty() && t.calls.is_empty()) {
            msgs.push(msg(
                "assistant",
                join(&t.text)?,
                vec![
                    ("reasoningContent", join(&t.think)?.into()),
                    ("toolCalls", t.calls.into()),
                    ("model", model.clone()),
                ],
            ));
            msgs.extend(t.results);
        }
        Ok(())
    }
}

/// "\n".join(parts), which wants strings.
fn join(parts: &[Value]) -> Result<String> {
    let all: Option<Vec<&str>> = parts.iter().map(Value::as_str).collect();
    all.map(|p| p.join("\n")).ok_or(Error::Convert(ConvertError::Shape("text that isn't a string")))
}

fn from_opencode(db: &Connection, id: &str) -> Result<Read> {
    let t = tables(db)?;
    let newer = t.contains("session_v2")
        && db.query_row("select 1 from session_v2 where id=?", [id], |_| Ok(())).optional()?.is_some();
    if newer { from_opencode_v2(db, id, t.contains("session_part")) } else { from_opencode_v1(db, id) }
}

fn from_opencode_v1(db: &Connection, id: &str) -> Result<Read> {
    let mut parts: HashMap<String, Vec<Value>> = HashMap::new();
    let mut q = db.prepare("select message_id, data from part where session_id=? order by message_id, id")?;
    let mut rows = q.query([id])?;
    while let Some(r) = rows.next()? {
        let p = column_json(r, 1)?;
        if p.as_dict().is_some() {
            parts.entry(text(r, 0)?.unwrap_or_default()).or_default().push(p);
        }
    }
    let (mut msgs, mut model) = (Vec::new(), Value::Null);
    let mut q = db.prepare("select id, data from message where session_id=? order by time_created, id")?;
    let mut rows = q.query([id])?;
    while let Some(r) = rows.next()? {
        let info = column_json(r, 1)?;
        let ps = text(r, 0)?.and_then(|m| parts.remove(&m)).unwrap_or_default();
        if info.at("role").is("user") {
            let (mut said, mut att) = (Vec::<Value>::new(), Vec::new());
            for p in &ps {
                match p.at("type").as_str() {
                    Some("text") if !p.at("ignored").truthy() => said.push(p.at("text").clone()),
                    Some("file") => said.push(oc_content(&vec![p.clone()].into(), Some(&mut att)).into()),
                    Some("agent") => {
                        let name = p.as_dict().and_then(|d| d.get("name")).map(Value::py_str).unwrap_or_default();
                        said.push(format!("@{name}").into());
                    }
                    Some("subtask") => said.push(p.at("prompt").clone()),
                    _ => {}
                }
            }
            push_said(&mut msgs, "user", &join_some(&said)?, att);
            continue;
        }
        if !info.at("role").is("assistant") {
            continue;
        }
        let mine = info.at("modelID");
        model = or(mine, &model).clone();
        let mut turn = Turn::default();
        for p in &ps {
            // one message spans several model calls; each "step" is one
            match p.at("type").as_str() {
                Some("step-start") => turn.end(&mut msgs, mine)?,
                Some("text") if !p.at("ignored").truthy() && p.at("text").truthy() => {
                    turn.text.push(p.at("text").clone());
                }
                Some("reasoning") if p.at("text").truthy() => turn.think.push(p.at("text").clone()),
                Some("tool") => turn.tool(p.at("callID"), p.at("tool"), get_dict(p, "state")?)?,
                _ => {}
            }
        }
        turn.end(&mut msgs, mine)?;
    }
    Ok((msgs, model))
}

fn from_opencode_v2(db: &Connection, id: &str, has_parts: bool) -> Result<Read> {
    let (mut msgs, mut model) = (Vec::new(), Value::Null);
    let mut q = db.prepare("select id, type, data from session_message where session_id=? order by seq")?;
    let mut rows = q.query([id])?;
    while let Some(r) = rows.next()? {
        let d = column_json(r, 2)?;
        let said = d.at("text");
        match text(r, 1)?.as_deref() {
            Some("user") => {
                let mut att = Vec::new();
                let mut bits = vec![or(said, &"".into()).clone()];
                for f in items_of(&d, "files")? {
                    if let Value::Dict(f) = f {
                        let mut f = f.clone();
                        f.insert("type".into(), "file".into());
                        bits.push(oc_content(&vec![f].into(), Some(&mut att)).into());
                    }
                }
                push_said(&mut msgs, "user", &join_some(&bits)?, att);
            }
            Some("synthetic" | "skill") if said.truthy() => msgs.push(msg("user", text_str(said)?, vec![])),
            Some("system") if said.truthy() => msgs.push(msg("system", text_str(said)?, vec![])),
            Some("shell") => {
                let out = d.at("output");
                let out = match out {
                    Value::Dict(_) => Some(out.at("output")).filter(|o| **o != Value::Null),
                    out => Some(out).filter(|o| o.truthy()),
                };
                let out = out.map(Value::py_str).unwrap_or_default();
                let command = d.as_dict().and_then(|d| d.get("command")).map(Value::py_str).unwrap_or_default();
                msgs.push(msg("user", strip(&format!("$ {command}\n{out}")), vec![]));
            }
            Some("assistant") => {
                let mine = d.at("model");
                let mine = if mine.as_dict().is_some() { mine.at("id") } else { mine };
                model = or(mine, &model).clone();
                let mut content = items_of(&d, "content")?.to_vec();
                if content.is_empty() && has_parts {
                    let mut q =
                        db.prepare_cached("select data from session_part where message_id=? order by ordinal")?;
                    let mid = text(r, 0)?.unwrap_or_default();
                    content = q.query_map([mid], |r| column_json(r, 0))?.collect::<rusqlite::Result<_>>()?;
                }
                let mut turn = Turn::default();
                for c in &content {
                    match c.at("type").as_str() {
                        Some("text") if c.at("text").truthy() => turn.text.push(c.at("text").clone()),
                        Some("reasoning") if c.at("text").truthy() => turn.think.push(c.at("text").clone()),
                        Some("tool") => turn.tool(c.at("id"), c.at("name"), get_dict(c, "state")?)?,
                        _ => {}
                    }
                }
                turn.end(&mut msgs, mine)?;
            }
            _ => {}
        }
    }
    Ok((msgs, model))
}

/// v[k] as a list, for a loop that passes over whatever isn't a dict: a dict's keys and a string's characters
/// aren't. v may be null itself.
fn items_of<'a>(v: &'a Value, k: &str) -> Result<&'a [Value]> {
    match v.at(k) {
        Value::Dict(_) | Value::Str(_) => Ok(&[]),
        _ if v.truthy() => Ok(items(v, k)?),
        _ => Ok(&[]),
    }
}

fn text_str(v: &Value) -> Result<&str> {
    v.as_str().ok_or(Error::Convert(ConvertError::Shape("text that isn't a string")))
}

// Goose.

fn goose_sessions(path: &Path, include_sub: bool) -> Result<Vec<Listed>> {
    let db = open(path)?;
    let mut size = HashMap::new();
    sizes(&db, "messages", "content_json", &mut size)?;
    let mut q = db.prepare("select id, name, updated_at, session_type from sessions")?;
    let mut rows = q.query([])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let id = text(r, 0)?.unwrap_or_default();
        let size = size.get(&id).copied().unwrap_or(0);
        let sub = matches!(text(r, 3)?.as_deref(), Some("sub_agent" | "hidden"));
        if (include_sub || !sub) && size > 0 {
            out.push(Listed { mtime: time(r.get_ref(2)?), id, title: text(r, 1)?.unwrap_or_default(), size });
        }
    }
    Ok(out)
}

fn goose_result(r: &Value, att: &mut Vec<Value>) -> String {
    if r.as_dict().is_none() {
        return text_of(r, Some(att));
    }
    if r.at("status").is("error") {
        return "Error: ".to_owned() + &text_of(r.at("error"), None);
    }
    let v = r.at("value");
    text_of(if v.as_dict().is_some() { v.at("content") } else { v }, Some(att))
}

fn from_goose(db: &Connection, id: &str) -> Result<Read> {
    let config = db
        .query_row("select model_config_json from sessions where id=?", [id], |r| column_json(r, 0))
        .optional()?
        .unwrap_or_default();
    let model = config.at("model_name").clone();
    let mut msgs = Vec::new();
    let mut q = db.prepare(
        "select role, content_json, metadata_json from messages where session_id=? order by created_timestamp, id",
    )?;
    let mut rows = q.query([id])?;
    while let Some(r) = rows.next()? {
        if *column_json(r, 2)?.at("agentVisible") == Value::Bool(false) {
            continue; // shown in the app, never sent to the model
        }
        let (mut said, mut think, mut calls, mut att) = (Vec::<Value>::new(), Vec::<Value>::new(), vec![], vec![]);
        let or_empty = |b: &Value, k: &str| b.as_dict().and_then(|d| d.get(k)).cloned().unwrap_or("".into());
        for b in column_json(r, 1)?.as_list().unwrap_or_default() {
            match b.at("type").as_str() {
                Some("text") => said.push(or_empty(b, "text")),
                Some("thinking") => think.push(or_empty(b, "thinking")),
                Some("redactedThinking") => think.push("[redacted thinking]".into()),
                Some("image") => said.push(text_of(&vec![b.clone()].into(), Some(&mut att)).into()),
                Some("document") => {
                    let name = if b.at("name").truthy() { b.at("name").clone() } else { or_empty(b, "mimeType") };
                    said.push(format!("[document: {}]", name.py_str()).into());
                }
                Some("toolRequest") => {
                    let call = get_dict(b, "toolCall")?;
                    let v = if get(call, "status")?.is("success") { call.at("value") } else { &Value::Null };
                    let a = v.as_dict().and_then(|d| d.get("arguments")).cloned().unwrap_or(Map::new().into());
                    calls.push(tool_call(b.at("id"), v.at("name"), args(&a)));
                }
                Some("toolResponse") => {
                    let mut seen = Vec::new();
                    let out = goose_result(b.at("toolResult"), &mut seen);
                    msgs.push(msg("tool", out, vec![("toolCallId", b.at("id").clone()), ("attachments", seen.into())]));
                }
                _ => {}
            }
        }
        if text(r, 0)?.as_deref() == Some("assistant") {
            if !(said.is_empty() && think.is_empty() && calls.is_empty()) {
                msgs.push(msg(
                    "assistant",
                    join_some(&said)?,
                    vec![
                        ("reasoningContent", join(&think)?.into()),
                        ("toolCalls", calls.into()),
                        ("model", model.clone()),
                        ("attachments", att.into()),
                    ],
                ));
            }
        } else {
            push_said(&mut msgs, "user", &join_some(&said)?, att);
        }
    }
    Ok((msgs, model))
}

// Cursor, the editor. Global state.vscdb, table cursorDiskKV: "composerData:<chat>" lists the chat's bubbles, and
// each bubble is "bubbleId:<chat>:<bubble>" (type 1 user, type 2 assistant). Old chats keep the bubbles inline
// under "conversation".

fn cursor_sessions(path: &Path) -> Result<Vec<Listed>> {
    let db = open(path)?;
    let mut out = Vec::new();
    if !tables(&db)?.contains("cursorDiskKV") {
        return Ok(out);
    }
    let mut q =
        db.prepare("select key, value from cursorDiskKV where key >= 'composerData:' and key < 'composerData;'")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let d = column_json(r, 1)?;
        let n = match or(d.at("fullConversationHeadersOnly"), d.at("conversation")) {
            Value::List(l) => l.len(),
            Value::Dict(m) => m.len(),
            Value::Str(s) => ct_core::unicode::len(s),
            _ => 0,
        };
        if n < 2 {
            continue;
        }
        let name = d.at("name");
        out.push(Listed {
            mtime: json_time(or(d.at("lastUpdatedAt"), d.at("createdAt"))),
            id: text(r, 0)?.and_then(|k| Some(k.split_once(':')?.1.to_owned())).unwrap_or_default(),
            title: if name.truthy() { name.py_str() } else { String::new() },
            size: n as u64 * 2048, // bubbles aren't read here, so size is a guess
        });
    }
    Ok(out)
}

fn cursor_value(db: &Connection, key: &str) -> Result<Value> {
    let mut q = db.prepare_cached("select value from cursorDiskKV where key=?")?;
    Ok(q.query_row([key], |r| column_json(r, 0)).optional()?.unwrap_or_default())
}

/// A picture still on disk where it was attached from.
fn read_picture(path: &Path) -> std::io::Result<Value> {
    use std::io::Read;
    let mut raw = Vec::new();
    std::fs::File::open(path)?.take(MAX_IMAGE as u64 + 1).read_to_end(&mut raw)?;
    Ok(picture(&raw))
}

fn picture(raw: &[u8]) -> Value {
    dict! { "type" => image_kind(raw).unwrap_or(""), "data" => B64.encode(raw), "name" => "" }.into()
}

fn from_cursor(db: &Connection, id: &str) -> Result<Read> {
    let d = cursor_value(db, &format!("composerData:{id}"))?;
    let mut bubbles = Vec::new();
    let heads = if d.truthy() { items(&d, "fullConversationHeadersOnly")? } else { &[] };
    if heads.is_empty() {
        bubbles.extend(items_of(&d, "conversation")?.iter().filter(|b| b.as_dict().is_some()).cloned());
    } else {
        for h in heads {
            let b = cursor_value(db, &format!("bubbleId:{id}:{}", get(h, "bubbleId")?.py_str()))?;
            if b.as_dict().is_some() {
                bubbles.push(b);
            }
        }
    }
    let empty = Value::Dict(Map::new());
    let d = if d.truthy() { &d } else { &empty };
    let mut model = get(get_dict(d, "modelConfig")?, "modelName")?.clone();
    let mut msgs: Vec<Msg> = Vec::new();
    for b in &bubbles {
        let kind = b.at("type");
        if kind.as_f64() == Some(1.0) || *kind == Value::Bool(true) {
            let att: Vec<Value> = items(b, "images")?
                .iter()
                .filter_map(|im| read_picture(Path::new(im.at("path").as_str()?)).ok())
                .collect();
            let said = text_str(or(b.at("text"), &"".into()))?.to_owned() + &format!("\n{IMG}").repeat(att.len());
            push_said(&mut msgs, "user", &said, att);
            continue;
        }
        if kind.as_f64() != Some(2.0) {
            continue;
        }
        cursor_reply(b, &mut msgs, &mut model)?;
    }
    Ok((msgs, model))
}

fn cursor_reply(b: &Value, msgs: &mut Vec<Msg>, model: &mut Value) -> Result<()> {
    let (none, blank) = (Value::Null, Value::from(""));
    let mine = or(get(get_dict(b, "modelInfo")?, "modelName")?, &none);
    *model = or(mine, model).clone();
    let think = b.at("thinking");
    let think = or(if think.as_dict().is_some() { think.at("text") } else { think }, &blank);
    let said = or(b.at("text"), &blank);
    let tool = b.at("toolFormerData");
    let call = tool.at("name").truthy().then(|| {
        let empty = Map::new().into();
        let a = or(or(tool.at("rawArgs"), tool.at("params")), &empty);
        tool_call(or(tool.at("toolCallId"), b.at("bubbleId")), tool.at("name"), args(a))
    });
    if !said.truthy() && !think.truthy() && call.is_none() {
        return Ok(());
    }
    let id = call.as_ref().map(|c| c.at("id").clone());
    // Cursor stores text, thinking and each tool call as separate bubbles
    if let Some(prev) = convert::last_assistant(msgs).filter(|m| !field(m, "toolCalls").truthy()) {
        if said.truthy() {
            let all = join_some([field(prev, "content"), said])?;
            prev.insert("content".into(), all.into());
        }
        if think.truthy() {
            let all = join_some([field(prev, "reasoningContent"), think])?;
            prev.insert("reasoningContent".into(), all.into());
        }
        if let Some(call) = call {
            prev.insert("toolCalls".into(), vec![call].into());
        }
    } else {
        msgs.push(msg(
            "assistant",
            text_str(said)?,
            vec![
                ("reasoningContent", think.clone()),
                ("toolCalls", call.into_iter().collect::<Vec<_>>().into()),
                ("model", mine.clone()),
            ],
        ));
    }
    let Some(id) = id else { return Ok(()) };
    let res = tool.at("result");
    let val =
        res.as_str().filter(|s| s.is_empty() || s.starts_with(['{', '['])).map(|s| json::loads(s).unwrap_or_default());
    let val = val.as_ref().unwrap_or(res);
    let val = if val.at("contents").as_str().is_some() { val.at("contents") } else { val };
    let mut att = Vec::new();
    let mut out = String::new();
    if res.truthy() {
        out = text_of(val, Some(&mut att));
        if out.is_empty() {
            out = args(res);
        }
    }
    if out.is_empty() {
        let status = tool.at("status");
        out = format!("[{}]", if status.truthy() { status.py_str() } else { "no result".into() });
    }
    msgs.push(msg("tool", out, vec![("toolCallId", id), ("attachments", att.into())]));
    Ok(())
}

// Protobuf, as far as Cursor's cli and Antigravity need it.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Wire<'a> {
    Number(u64),
    Bytes(&'a [u8]),
}

/// A message's fields in order, or None when the bytes aren't one.
#[must_use]
pub fn proto_fields(buf: &[u8]) -> Option<Vec<(u64, Wire<'_>)>> {
    fn varint(buf: &[u8], at: &mut usize) -> Option<u64> {
        let (mut n, mut shift) = (0u64, 0);
        loop {
            let b = *buf.get(*at)?;
            *at += 1;
            n |= u64::from(b & 0x7F).checked_shl(shift).unwrap_or(0);
            if b < 0x80 {
                return Some(n);
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
    }
    let (mut out, mut at) = (Vec::new(), 0);
    while at < buf.len() {
        let key = varint(buf, &mut at)?;
        match key & 7 {
            0 => out.push((key >> 3, Wire::Number(varint(buf, &mut at)?))),
            2 => {
                let n = usize::try_from(varint(buf, &mut at)?).ok()?;
                let end = at.checked_add(n).filter(|&e| e <= buf.len())?;
                out.push((key >> 3, Wire::Bytes(&buf[at..end])));
                at = end;
            }
            1 => at += 8,
            5 => at += 4,
            _ => return None,
        }
    }
    (at == buf.len()).then_some(out)
}

// Cursor CLI (cursor-agent). ~/.cursor/chats/<hash>/<chat>/store.db: meta row "0" is hex-encoded JSON, blobs holds
// JSON messages plus protobuf "root" blobs listing them in order.

fn cursor_cli_meta(db: &Connection) -> Result<Value> {
    let raw = db.query_row("select value from meta where key='0'", [], |r| bytes(r, 0)).optional()?.unwrap_or_default();
    let hex = String::from_utf8_lossy(&raw);
    Ok(convert::from_hex(&hex).and_then(|b| json::loads(std::str::from_utf8(&b).ok()?).ok()).unwrap_or_default())
}

fn cursor_cli_sessions(path: &Path) -> Result<Vec<Listed>> {
    let meta = cursor_cli_meta(&open(path)?)?;
    let at = std::fs::metadata(path)?;
    let name = meta.at("name");
    let title = if name.truthy() { name.py_str() } else { String::new() };
    Ok(vec![Listed { mtime: mtime(&at), id: String::new(), title, size: at.len() }])
}

/// When a file last changed, in Unix seconds.
#[must_use]
pub fn mtime(at: &std::fs::Metadata) -> f64 {
    let t = at.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    t.map_or(0.0, |d| d.as_nanos() as f64 / 1e9)
}

/// What each id in a store.db stands for.
type Blobs = HashMap<String, Vec<u8>>;

/// The messages' ids in order, and what the ids stand for.
fn cursor_cli_order(db: &Connection) -> Result<(Vec<String>, Blobs)> {
    let (mut blobs, mut roots) = (HashMap::new(), Vec::new());
    let mut q = db.prepare("select id, data from blobs order by rowid")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let data = bytes(r, 1)?;
        if data.starts_with(b"{") {
            blobs.insert(text(r, 0)?.unwrap_or_default(), data);
        } else {
            roots.push(data);
        }
    }
    let (mut order, mut seen) = (Vec::new(), HashSet::new());
    for data in &roots {
        // every root still stored, oldest first: the newest alone drops summarized turns
        let Some(f) = proto_fields(data) else { continue };
        if !f.iter().any(|(k, v)| *k == 26 && matches!(v, Wire::Number(_))) {
            continue;
        }
        let ids: Vec<String> = f
            .iter()
            .filter_map(|(k, v)| match v {
                Wire::Bytes(b) if *k == 1 && b.len() == 32 => Some(ct_core::trace::hex(b)),
                _ => None,
            })
            .collect();
        if ids.iter().all(|i| blobs.contains_key(i)) {
            order.extend(ids.into_iter().filter(|i| seen.insert(i.clone())));
        }
    }
    Ok((order, blobs))
}

fn from_cursor_cli(db: &Connection) -> Result<Read> {
    let model = cursor_cli_meta(db)?.at("lastUsedModel").clone();
    let (order, blobs) = cursor_cli_order(db)?;
    let mut msgs = Vec::new();
    for id in &order {
        let m = bytes_json(&blobs[id]);
        if m.as_dict().is_none() || get(get_dict(get_dict(&m, "providerOptions")?, "cursor")?, "isSummary")?.truthy() {
            continue;
        }
        let content = m.at("content");
        let blocks = match content {
            Value::List(l) => l.clone(),
            c => vec![dict! { "type" => "text", "text" => or(c, &"".into()).clone() }.into()],
        };
        cursor_cli_message(m.at("role").as_str().unwrap_or(""), &blocks, &mut msgs)?;
    }
    Ok((msgs, model))
}

fn cursor_cli_message(role: &str, blocks: &[Value], msgs: &mut Vec<Msg>) -> Result<()> {
    let only = |test: &dyn Fn(&Value) -> bool| -> Value {
        blocks.iter().filter(|b| test(b)).cloned().collect::<Vec<_>>().into()
    };
    match role {
        "user" => {
            let said = text_of(&only(&|b| b.at("type").is("text")), None);
            let asked = user_queries(&said); // the typed request; the rest is machine details
            let mut att = Vec::new();
            let shown = only(&|b| (b.at("type").is("image") || b.at("type").is("file")) && blob_of(b).is_some());
            let marks = text_of(&shown, Some(&mut att));
            let said = if asked.is_empty() { said.clone() } else { asked.join("\n") };
            push_said(msgs, "user", &join_strs([said, marks]), att);
        }
        "assistant" => {
            let mut turn = Turn::default();
            for b in blocks {
                match b.at("type").as_str() {
                    Some("text") if b.at("text").truthy() => turn.text.push(b.at("text").clone()),
                    Some("reasoning" | "redacted-reasoning") => {
                        turn.think.push(or(b.at("text"), &"[redacted thinking]".into()).clone());
                    }
                    Some("tool-call") => {
                        let d = b.as_dict();
                        let a = d.and_then(|d| d.get("args").or(d.get("input"))).cloned().unwrap_or(Map::new().into());
                        turn.calls.push(tool_call(b.at("toolCallId"), b.at("toolName"), args(&a)));
                    }
                    _ => {}
                }
            }
            turn.end(msgs, &Value::Null)?;
        }
        "tool" => {
            for b in blocks.iter().filter(|b| b.at("type").is("tool-result")) {
                let d = b.as_dict();
                let mut out = d.and_then(|d| d.get("result").or(d.get("output"))).unwrap_or(&Value::Null);
                if let Some(v) = out.as_dict().and_then(|d| d.get("value")) {
                    out = v;
                }
                let mut att = Vec::new();
                let mut said = out.as_str().map_or_else(|| text_of(out, Some(&mut att)), str::to_owned);
                if said.is_empty() && out.as_str().is_none() {
                    said = args(out);
                }
                msgs.push(msg(
                    "tool",
                    said,
                    vec![("toolCallId", b.at("toolCallId").clone()), ("attachments", att.into())],
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

// Google Antigravity (agy). ~/.gemini/antigravity-cli/conversations/<id>.db holds one conversation. steps has a row
// for each thing that happened, in order, and its step_payload is a protobuf. The field numbers come from agy 1.6's
// own conversations and the message descriptors in its binary; cli/commontraces.py lists them.

/// One protobuf message.
#[derive(Clone, Debug, Default)]
pub struct Proto<'a>(Vec<(u64, Wire<'a>)>);

impl<'a> Proto<'a> {
    #[must_use]
    pub fn read(buf: &'a [u8]) -> Self {
        Proto(proto_fields(buf).unwrap_or_default())
    }

    fn all(&self, k: u64) -> impl Iterator<Item = Wire<'a>> + '_ {
        self.0.iter().filter(move |(n, _)| *n == k).map(|(_, v)| *v)
    }

    /// The first value down a path of field numbers.
    fn get(&self, path: &[u64]) -> Option<Wire<'a>> {
        let (k, rest) = path.split_first()?;
        let v = self.all(*k).next()?;
        if rest.is_empty() { Some(v) } else { Self::of(v).get(rest) }
    }

    fn of(v: Wire<'a>) -> Self {
        if let Wire::Bytes(b) = v { Self::read(b) } else { Self::default() }
    }

    fn message(&self, path: &[u64]) -> Self {
        self.get(path).map(Self::of).unwrap_or_default()
    }

    #[must_use]
    pub fn text(&self, path: &[u64]) -> String {
        match self.get(path) {
            Some(Wire::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
            _ => String::new(),
        }
    }

    fn first_text(&self, paths: &[&[u64]]) -> String {
        paths.iter().map(|p| self.text(p)).find(|s| !s.is_empty()).unwrap_or_default()
    }
}

/// urllib's url2pathname for a file:// address; anything else is a path already.
fn agy_path(uri: &str) -> String {
    let Some(rest) = uri.strip_prefix("file://") else { return uri.into() };
    let (mut out, mut b) = (Vec::new(), rest.bytes());
    while let Some(c) = b.next() {
        let two = b.as_slice_like();
        match (c, two) {
            (b'%', Some(n)) => {
                out.push(n);
                b.nth(1);
            }
            _ => out.push(c),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The two hex digits an iterator over bytes is at.
trait HexAhead {
    fn as_slice_like(&self) -> Option<u8>;
}
impl HexAhead for std::str::Bytes<'_> {
    fn as_slice_like(&self) -> Option<u8> {
        let mut b = self.clone();
        let digit = |c: u8| (c as char).to_digit(16);
        u8::try_from(digit(b.next()?)? * 16 + digit(b.next()?)?).ok()
    }
}

fn agy_meta(db: &Connection) -> Result<Vec<u8>> {
    Ok(db
        .query_row("select data from trajectory_metadata_blob limit 1", [], |r| bytes(r, 0))
        .optional()?
        .unwrap_or_default())
}

fn antigravity_sessions(path: &Path, include_sub: bool) -> Result<Vec<Listed>> {
    let db = open(path)?;
    let raw = agy_meta(&db)?;
    let meta = Proto::read(&raw);
    let steps: i64 = db.query_row("select count(*) from steps", [], |r| r.get(0))?;
    let deep = matches!(meta.get(&[17]), Some(Wire::Number(n)) if n > 0);
    let mut sub = !meta.text(&[5]).is_empty() || deep;
    if tables(&db)?.contains("parent_references") {
        sub = sub || db.query_row("select 1 from parent_references limit 1", [], |_| Ok(())).optional()?.is_some();
    }
    if steps == 0 || (sub && !include_sub) {
        return Ok(Vec::new());
    }
    let at = std::fs::metadata(path)?;
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal"); // where a running conversation's newest steps are
    let newest = std::fs::metadata(wal).map_or(0.0, |m| mtime(&m)).max(mtime(&at));
    Ok(vec![Listed { mtime: newest, id: String::new(), title: String::new(), size: at.len() }])
}

/// The workspace an Antigravity conversation ran in.
fn antigravity_folder(path: &Path) -> Option<String> {
    let raw = agy_meta(&open(path).ok()?).ok()?;
    Some(agy_path(&Proto::read(&raw).first_text(&[&[7], &[1, 1]]))).filter(|s| !s.is_empty())
}

/// What stands in the text for one piece of media. A picture's bytes go to att. They are in the conversation, or
/// in the copy agy keeps beside it under brain/<id>/, or failing that in a file that still has the sha256 the
/// conversation recorded. No other file is read, whatever path the conversation names.
fn agy_media(v: Wire, root: &Path, att: &mut Vec<Value>) -> String {
    let m = Proto::of(v);
    let kind = m.text(&[1]);
    if !kind.is_empty() && !kind.starts_with("image/") {
        return format!("[file left out: {kind}]");
    }
    if let Some(Wire::Bytes(raw)) = m.get(&[2]).filter(|w| !matches!(w, Wire::Bytes(b) if b.is_empty())) {
        att.push(picture(&raw[..raw.len().min(MAX_IMAGE + 1)]));
        return IMG.into();
    }
    let sha = m.text(&[23, 1]).to_lowercase();
    let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
    let mut places = vec![m.text(&[5])];
    if !sha.is_empty() {
        places.push(m.text(&[25]));
        places.extend(cas_files(&root, &sha).into_iter().map(|p| p.to_string_lossy().into_owned()));
    }
    for (n, p) in places.iter().enumerate() {
        let Ok(p) = std::fs::canonicalize(agy_path(p)) else { continue };
        let theirs = n == 0 && p.starts_with(&root) && p != root;
        if !(theirs || !sha.is_empty()) {
            continue;
        }
        let Ok(found) = read_picture(&p) else { continue };
        let raw = found.at("data").as_str().and_then(|d| B64.decode(d).ok()).unwrap_or_default();
        if !raw.is_empty() && (theirs || ct_core::trace::hex(&Sha256::digest(&raw)) == sha) {
            att.push(found);
            return IMG.into();
        }
    }
    "[image]".into()
}

/// agy's store of media by its hash: media_cas/cas/<sha>* and media_cas/cas/*/<sha>*
fn cas_files(root: &Path, sha: &str) -> Vec<PathBuf> {
    let cas = root.join("media_cas").join("cas");
    let list = |d: &Path| -> Vec<PathBuf> {
        let mut l: Vec<_> = std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect();
        l.sort();
        l
    };
    let named = |p: &PathBuf| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(sha));
    let top = list(&cas);
    let deeper = top.iter().filter(|p| p.is_dir()).flat_map(|d| list(d)).filter(named).collect::<Vec<_>>();
    top.iter().filter(|p| named(p)).cloned().chain(deeper).collect()
}

fn from_antigravity(db: &Connection, path: &Path) -> Result<Read> {
    let raw = agy_meta(db)?;
    let parent = Proto::read(&raw).text(&[5]);
    let t = tables(db)?;
    let blobs = |sql: &str| -> Result<Vec<Vec<u8>>> {
        Ok(db.prepare(sql)?.query_map([], |r| bytes(r, 0))?.collect::<rusqlite::Result<_>>()?)
    };
    let (mut models, mut model) = (HashMap::new(), Value::Null);
    if t.contains("executor_metadata") {
        for data in blobs("select data from executor_metadata")? {
            let e = Proto::read(&data);
            let name = e.text(&[10, 1, 28]);
            if !name.is_empty() {
                models.insert(e.text(&[9]), name);
            }
        }
    }
    if models.is_empty() && t.contains("gen_metadata") {
        // a turn still running has no executor row yet
        for data in blobs("select data from gen_metadata order by idx")? {
            let name = Proto::read(&data).first_text(&[&[3, 28], &[1, 22], &[1, 19]]);
            if !name.is_empty() {
                model = name.into();
            }
        }
    }
    let path = std::path::absolute(path)?;
    let root = path.parent().and_then(Path::parent).unwrap_or(Path::new("/")).to_owned();
    let mut msgs = Vec::new();
    let mut q = db.prepare("select step_type, status, step_payload from steps order by idx")?;
    let mut rows = q.query([])?;
    while let Some(r) = rows.next()? {
        let (kind, status): (Option<i64>, Option<i64>) = (r.get(0)?, r.get(1)?);
        let payload = bytes(r, 2)?;
        let step = AgyStep { kind, status, step: Proto::read(&payload), root: &root, parent: &parent };
        if let Some(mine) = step.message(&models, &mut msgs) {
            model = mine.into();
        }
    }
    Ok((msgs, model))
}

struct AgyStep<'a> {
    kind: Option<i64>,
    status: Option<i64>,
    step: Proto<'a>,
    root: &'a Path,
    parent: &'a str,
}

impl AgyStep<'_> {
    /// Adds what this step says to msgs, and returns the model that said it when it's known.
    fn message(&self, models: &HashMap<String, String>, msgs: &mut Vec<Msg>) -> Option<String> {
        let (step, mut att) = (&self.step, Vec::new());
        let md = step.message(&[5]);
        let call = md.text(&[4, 1]);
        match self.kind {
            Some(14) => {
                let u = step.message(&[19]);
                let mut said = u.text(&[2]);
                if said.is_empty() {
                    said = join_strs(u.all(3).map(|i| Proto::of(i).text(&[1])));
                }
                if said.is_empty() {
                    said = u.text(&[1]);
                }
                let mut bits = vec![said];
                bits.extend(u.all(9).map(|m| agy_media(m, self.root, &mut att)));
                bits.extend(u.all(5).map(|_| "[image]".to_owned()));
                push_said(msgs, "user", &join_strs(bits), att);
            }
            Some(15) => return self.reply(models.get(&md.text(&[12])), msgs),
            Some(23) => {
                let said = step.text(&[30, 5]);
                if !strip(&said).is_empty() {
                    msgs.push(summed_up("compaction", &said));
                }
            }
            Some(101) => {
                let s = step.message(&[114]);
                let (sender, said) = (s.text(&[4, 3]), s.text(&[4, 4]));
                if said.is_empty() {
                    return None; // a reminder from the harness, not a message from an agent or a task
                }
                let mut bits = vec![said];
                bits.extend(s.all(6).map(|m| agy_media(m, self.root, &mut att)));
                // a subagent is given its task by its parent, as a person would. Anything else is a subagent's
                // reply, or a background task that finished
                let from_parent = !self.parent.is_empty() && sender == self.parent;
                let head = s.text(&[2, 1]);
                if !from_parent && !head.is_empty() {
                    bits.insert(0, head + ":");
                }
                let role = if from_parent { "user" } else { "system" };
                msgs.push(msg(role, bits.join("\n"), vec![("attachments", att.into())]));
            }
            _ if !call.is_empty() => {
                // a tool's result: type 132 for every tool agy 1.6 has
                let (res, err) = (step.message(&[140, 2]), step.message(&[31]));
                let mut said = res.text(&[1]);
                if said.is_empty() {
                    said = err.first_text(&[&[3], &[2], &[1]]);
                }
                let mut bits = vec![said];
                bits.extend(res.all(4).map(|m| agy_media(m, self.root, &mut att)));
                let mut out = join_strs(bits);
                if out.is_empty() {
                    out = match self.status {
                        Some(6) => "[canceled]",
                        Some(7) => "[error]",
                        Some(12) => "[interrupted]",
                        _ => "[no result]",
                    }
                    .into();
                }
                msgs.push(msg("tool", out, vec![("toolCallId", call.into()), ("attachments", att.into())]));
            }
            _ => {}
        }
        None
    }

    fn reply(&self, model: Option<&String>, msgs: &mut Vec<Msg>) -> Option<String> {
        let (r, mut att) = (self.step.message(&[20]), Vec::new());
        let calls: Vec<Value> = r
            .all(7)
            .map(|c| {
                let c = Proto::of(c);
                let a = c.first_text(&[&[3], &[4]]);
                tool_call(&c.text(&[1]).into(), &c.text(&[2]).into(), if a.is_empty() { "{}".into() } else { a })
            })
            .collect();
        let think = r.first_text(&[&[3], &[16]]);
        let mut think = think.trim_end_matches(ct_core::unicode::is_space);
        let withheld = match r.get(&[5]) {
            Some(Wire::Number(n)) => n > 0,
            Some(Wire::Bytes(b)) => !b.is_empty(),
            None => false,
        };
        if think.is_empty() && withheld {
            think = "[redacted thinking]";
        }
        let mut bits = vec![r.first_text(&[&[1], &[8]])];
        bits.extend(r.all(20).map(|m| agy_media(m, self.root, &mut att)));
        let said = join_strs(bits);
        if !said.is_empty() || !think.is_empty() || !calls.is_empty() {
            msgs.push(msg(
                "assistant",
                said,
                vec![
                    ("reasoningContent", think.into()),
                    ("toolCalls", calls.into()),
                    ("model", model.cloned().into()),
                    ("attachments", att.into()),
                ],
            ));
        }
        model.cloned()
    }
}

/// One row of a session in a database, for view::Format::events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DbRow {
    pub format: Format,
    /// The role or type kept beside it.
    pub role: String,
    pub data: Vec<u8>,
}

impl Harness {
    /// Every row of a session, in order, as it is stored. Antigravity's are given as rows of the shared format:
    /// what it stores isn't text.
    pub fn rows(self, path: &Path, id: &str, mut each: impl FnMut(DbRow)) -> Result<()> {
        let db = open(path)?;
        let mut all = |format: Format, sql: &str| -> Result<()> {
            let mut q = db.prepare(sql)?;
            let mut rows = q.query([id])?;
            while let Some(r) = rows.next()? {
                each(DbRow { format, role: text(r, 0)?.unwrap_or_default(), data: bytes(r, 1)? });
            }
            Ok(())
        };
        match self {
            Harness::OpenCode => {
                let t = tables(&db)?;
                let newer = "select 1 from session_v2 where id=?";
                if t.contains("session_v2") && db.query_row(newer, [id], |_| Ok(())).optional()?.is_some() {
                    // an assistant's blocks are in the row, or in a table of their own
                    let parts = if t.contains("session_part") { WITH_PARTS } else { "m.data" };
                    let sql =
                        format!("select m.type, {parts} from session_message m where m.session_id=? order by m.seq");
                    all(Format::OpenCode, &sql)
                } else {
                    all(
                        Format::OpenCodePart,
                        "select json_extract(m.data, '$.role'), p.data from message m join part p on p.message_id = m.id
                         where m.session_id=? order by m.time_created, m.id, p.id",
                    )
                }
            }
            Harness::Goose => all(
                Format::Goose,
                &format!("select {GOOSE_ROW} from messages where session_id=? order by created_timestamp, id"),
            ),
            Harness::Cursor => {
                let chat = cursor_value(&db, &format!("composerData:{id}"))?;
                let heads = items_of(&chat, "fullConversationHeadersOnly")?;
                let mut q = db.prepare("select value from cursorDiskKV where key=?")?;
                for h in heads {
                    let key = format!("bubbleId:{id}:{}", h.at("bubbleId").py_str());
                    if let Some(data) = q.query_row([key], |r| bytes(r, 0)).optional()? {
                        each(DbRow { format: Format::CursorBubble, role: String::new(), data });
                    }
                }
                for b in items_of(&chat, "conversation")?.iter().filter(|_| heads.is_empty()) {
                    let data = json::dumps(b, json::Style::PLAIN).into_bytes();
                    each(DbRow { format: Format::CursorBubble, role: String::new(), data });
                }
                Ok(())
            }
            Harness::CursorCli => {
                let (order, blobs) = cursor_cli_order(&db)?;
                for id in order {
                    let data = blobs.get(&id).cloned().unwrap_or_default();
                    each(DbRow { format: Format::CursorCli, role: String::new(), data });
                }
                Ok(())
            }
            Harness::Antigravity => {
                for m in from_antigravity(&db, path)?.0 {
                    let row = Value::from(dict! { "type" => "message", "message" => m });
                    let data = json::dumps(&row, json::Style::PLAIN).into_bytes();
                    each(DbRow { format: Format::Pi, role: String::new(), data });
                }
                Ok(())
            }
        }
    }
}

/// A message of OpenCode 2.x with its blocks, which may be in a table of their own.
const WITH_PARTS: &str = "case when m.type = 'assistant' and not json_valid(m.data) then m.data
    when m.type = 'assistant' and coalesce(json_array_length(m.data, '$.content'), 0) = 0
    then json_set(m.data, '$.content', json((select json_group_array(json(p.data))
         from (select data from session_part where message_id = m.id order by ordinal) p)))
    else m.data end";
const GOOSE_ROW: &str = "case when json_valid(metadata_json) and json_extract(metadata_json, '$.agentVisible') = 0
    then 'hidden ' else '' end || role, content_json";

/// A row of a session that is still in its database: its key, how big it is, and when it was last changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Key(rusqlite::types::Value, i64, rusqlite::types::Value);

/// A session in a database, read one row at a time. Only the keys of its rows are kept.
pub struct Paged {
    db: Connection,
    id: String,
    format: Format,
    /// What lists the keys. None when they are in the session's own row.
    list: Option<String>,
    get: String,
    pub keys: Vec<Key>,
}

impl Paged {
    /// None when a session of this kind is read whole.
    pub fn open(harness: Harness, path: &Path, id: &str) -> Result<Option<Paged>> {
        let db = open_within(path, Duration::from_millis(300))?;
        let changed = |table: &str| -> Result<&str> {
            Ok(if has_column(&db, table, "time_updated")? { "time_updated" } else { "rowid" })
        };
        let (format, list, get) = match harness {
            Harness::OpenCode => {
                let t = tables(&db)?;
                let newer = "select 1 from session_v2 where id=?";
                if t.contains("session_v2") && db.query_row(newer, [id], |_| Ok(())).optional()?.is_some() {
                    let changed = changed("session_message")?;
                    let (parts, more) = if t.contains("session_part") {
                        (WITH_PARTS, "(select sum(octet_length(data)) from session_part where message_id = m.id)")
                    } else {
                        ("m.data", "0")
                    };
                    let list = format!(
                        "select m.rowid, octet_length(m.data) + coalesce({more}, 0), m.{changed}
                         from session_message m where m.session_id=? order by m.seq"
                    );
                    let get = format!("select m.type, {parts} from session_message m where m.rowid=?");
                    (Format::OpenCode, Some(list), get)
                } else {
                    let changed = changed("part")?;
                    let list = format!(
                        "select p.rowid, octet_length(p.data), p.{changed}
                         from message m join part p on p.message_id = m.id
                         where m.session_id=? order by m.time_created, m.id, p.id"
                    );
                    let get = "select json_extract(m.data, '$.role'), p.data
                               from part p join message m on m.id = p.message_id where p.rowid=?";
                    (Format::OpenCodePart, Some(list), get.to_owned())
                }
            }
            Harness::Goose => {
                let list = "select rowid, octet_length(content_json) + coalesce(octet_length(metadata_json), 0), 0
                            from messages where session_id=? order by created_timestamp, id";
                (Format::Goose, Some(list.to_owned()), format!("select {GOOSE_ROW} from messages where rowid=?"))
            }
            Harness::Cursor => {
                (Format::CursorBubble, None, "select '', value from cursorDiskKV where key=?".to_owned())
            }
            Harness::CursorCli | Harness::Antigravity => return Ok(None),
        };
        let mut paged = Paged { db, id: id.to_owned(), format, list, get, keys: vec![] };
        let Some(keys) = paged.list()? else { return Ok(None) };
        paged.keys = keys;
        Ok(Some(paged))
    }

    /// The keys of its rows now, in order.
    pub fn list(&self) -> Result<Option<Vec<Key>>> {
        if let Some(sql) = &self.list {
            let mut q = self.db.prepare_cached(sql)?;
            let key = |r: &Row| Ok(Key(r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get(2)?));
            return Ok(Some(q.query_map([&self.id], key)?.collect::<rusqlite::Result<_>>()?));
        }
        let chat = cursor_value(&self.db, &format!("composerData:{}", self.id))?;
        let heads = items_of(&chat, "fullConversationHeadersOnly")?;
        if heads.is_empty() {
            return Ok(None);
        }
        let mut q = self.db.prepare_cached("select octet_length(value) from cursorDiskKV where key=?")?;
        let mut out = Vec::with_capacity(heads.len());
        for h in heads {
            let key = format!("bubbleId:{}:{}", self.id, h.at("bubbleId").py_str());
            if let Some(n) = q.query_row([&key], |r| r.get::<_, Option<i64>>(0)).optional()? {
                out.push(Key(key.into(), n.unwrap_or(0), rusqlite::types::Value::Null));
            }
        }
        Ok(Some(out))
    }

    /// One row. None when it isn't there any more.
    pub fn get(&self, n: usize) -> Result<Option<DbRow>> {
        let Some(key) = self.keys.get(n) else { return Ok(None) };
        let mut q = self.db.prepare_cached(&self.get)?;
        let row =
            |r: &Row| Ok(DbRow { format: self.format, role: text(r, 0)?.unwrap_or_default(), data: bytes(r, 1)? });
        Ok(q.query_row([&key.0], row).optional()?)
    }
}

/// One sweep over the rows that hold what was said in a database, for all of its sessions together.
struct Sweep {
    table: &'static str,
    /// What the row is fetched by when it may have what is looked for.
    key: &'static str,
    format: Format,
    /// A row's session, its role and all of its data.
    get: String,
}

impl Harness {
    /// Look through part of n of what all sessions in a database say. may sees each row's bytes as they are, and give
    /// gets the rows it chose: the session, and the row. False when sessions of this kind have to be read one by one.
    pub fn sweep(
        self,
        path: &Path,
        (part, n): (i64, i64),
        may: &dyn Fn(&[u8]) -> bool,
        stop: &dyn Fn() -> bool,
        give: &mut dyn FnMut(String, DbRow),
    ) -> Result<bool> {
        let db = open_within(path, Duration::from_millis(300))?;
        let mut sweeps = Vec::new();
        match self {
            Harness::OpenCode => {
                let t = tables(&db)?;
                if t.contains("session_v2") {
                    let parts = if t.contains("session_part") { WITH_PARTS } else { "m.data" };
                    let get = |by: &str| {
                        format!(
                            "select m.session_id, m.type, {parts} from session_message m where m.{by}=?
                                 and m.session_id in (select id from session_v2)"
                        )
                    };
                    let format = Format::OpenCode;
                    sweeps.push(Sweep { table: "session_message", key: "rowid", format, get: get("rowid") });
                    if t.contains("session_part") {
                        sweeps.push(Sweep { table: "session_part", key: "message_id", format, get: get("id") });
                    }
                }
                if t.contains("part") {
                    let other = if t.contains("session_v2") {
                        "and m.session_id not in (select id from session_v2)"
                    } else {
                        ""
                    };
                    let get = format!(
                        "select m.session_id, json_extract(m.data, '$.role'), p.data
                         from part p join message m on m.id = p.message_id where p.rowid=? {other}"
                    );
                    sweeps.push(Sweep { table: "part", key: "rowid", format: Format::OpenCodePart, get });
                }
            }
            Harness::Goose => {
                let get = format!("select session_id, {GOOSE_ROW} from messages where rowid=?");
                sweeps.push(Sweep { table: "messages", key: "rowid", format: Format::Goose, get });
            }
            _ => return Ok(false),
        }
        for s in sweeps {
            let ends = format!("select coalesce(min(rowid), 0), coalesce(max(rowid), -1) from {}", s.table);
            let (first, last): (i64, i64) = db.query_row(&ends, [], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let each = last.saturating_sub(first).saturating_add(n) / n;
            let from = first.saturating_add(each.saturating_mul(part));
            let to = if part + 1 == n { last } else { from.saturating_add(each - 1) };
            let data = if s.table == "messages" { "content_json" } else { "data" };
            let sql = format!("select {}, {data} from {} where rowid between ? and ?", s.key, s.table);
            let (mut all, mut get) = (db.prepare(&sql)?, db.prepare(&s.get)?);
            let mut rows = all.query([from, to])?;
            while let Some(r) = rows.next()? {
                if stop() {
                    return Ok(true);
                }
                let (ValueRef::Text(b) | ValueRef::Blob(b)) = r.get_ref(1)? else { continue };
                if !may(b) {
                    continue;
                }
                let key: rusqlite::types::Value = r.get(0)?;
                let found = get.query_row([&key], |r| {
                    let row = DbRow { format: s.format, role: text(r, 1)?.unwrap_or_default(), data: bytes(r, 2)? };
                    Ok((text(r, 0)?.unwrap_or_default(), row))
                });
                if let Some((id, row)) = found.optional()? {
                    give(id, row);
                }
            }
        }
        Ok(true)
    }
}

/// Whether a file is a SQLite database.
#[must_use]
pub fn is_database(path: &Path) -> bool {
    use std::io::Read;
    let mut head = [0; 16];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut head)).is_ok() && head == *b"SQLite format 3\0"
}

/// A session's name taken apart: the file, and the id of one session in it or "". A file whose own name has a #
/// in it is one file.
#[must_use]
pub fn split_ref(name: &str) -> (&str, &str) {
    if Path::new(name).exists() { (name, "") } else { name.split_once('#').unwrap_or((name, "")) }
}

/// A session read from a database.
pub struct Found {
    pub harness: Harness,
    pub model: Value,
    /// Its messages, with its pictures not yet numbered: see ct_core::pictures::finish.
    pub msgs: Vec<Msg>,
    pub title: String,
}

/// Read "<database>#<session id>", or a database that holds a single session.
pub fn read(path: &Path, id: &str) -> Result<Found> {
    let harness = Harness::of(path)
        .ok_or_else(|| Error::Other(format!("{} isn't a Cursor, OpenCode or Goose database", path.display())))?;
    let listed = harness.sessions(path, true)?;
    let mut id = id.to_owned();
    if id.is_empty() {
        let [only] = &listed[..] else {
            let n = listed.len();
            return Err(Error::Other(format!(
                "{} holds {n} sessions; run `ct list` and pick one by number",
                path.display()
            )));
        };
        id.clone_from(&only.id);
    }
    let (msgs, model) = harness.read(path, &id)?;
    let title = listed.into_iter().rfind(|l| l.id == id).map(|l| l.title).unwrap_or_default();
    Ok(Found { harness, model, msgs, title })
}

/// The folder a session in a database ran in, if the harness records it.
#[must_use]
pub fn folder(path: &Path, id: &str) -> Option<String> {
    if id.is_empty() {
        return if Harness::of(path) == Some(Harness::Antigravity) { antigravity_folder(path) } else { None };
    }
    let db = open(path).ok()?;
    for table in ["session_v2", "session", "sessions"] {
        let mut q = db.prepare(&format!("pragma table_info({table})")).ok()?;
        let columns: HashSet<String> = q.query_map([], |r| r.get(1)).ok()?.collect::<rusqlite::Result<_>>().ok()?;
        for column in ["directory", "working_dir"].into_iter().filter(|c| columns.contains(*c)) {
            let sql = format!("select {column} from {table} where id=?");
            let found = db.query_row(&sql, [id], |r| text(r, 0)).optional().ok()?.flatten();
            if let Some(f) = found.filter(|f| !f.is_empty()) {
                return Some(f);
            }
        }
    }
    None
}

/// A title on one line.
#[must_use]
pub fn title_line(s: &str) -> String {
    strip(&one_line(s)).to_owned()
}
