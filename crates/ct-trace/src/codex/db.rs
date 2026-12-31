//! The databases of Codex, only ever read: state_N.sqlite knows the threads, thread_history_N.sqlite their items.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

/// The database of this name with the highest number: state_5.sqlite before state_4.sqlite.
pub fn newest(home: &Path, name: &str) -> Option<PathBuf> {
    let number = |p: &Path| -> Option<u32> {
        p.file_name()?.to_str()?.strip_prefix(name)?.strip_prefix('_')?.strip_suffix(".sqlite")?.parse().ok()
    };
    let all = std::fs::read_dir(home).ok()?.flatten().map(|e| e.path());
    all.filter_map(|p| Some((number(&p)?, p))).max().map(|(_, p)| p)
}

/// Open it to read. Codex writes to it at the same time, so nothing here waits long or keeps a transaction open.
pub fn open(path: &Path) -> Result<Connection, String> {
    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let wrong = |e: rusqlite::Error| format!("{name}: {e}");
    // In a file: address %, ? and # mean something.
    let at = path.to_string_lossy().replace('%', "%25").replace('?', "%3f").replace('#', "%23");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(format!("file:{at}?mode=ro"), flags).map_err(wrong)?;
    db.busy_timeout(Duration::from_millis(250)).map_err(wrong)?;
    Ok(db)
}

pub fn columns(db: &Connection, table: &str) -> Vec<String> {
    let Ok(mut ask) = db.prepare("select name from pragma_table_info(?)") else { return vec![] };
    let Ok(rows) = ask.query_map([table], |r| r.get(0)) else { return vec![] };
    rows.flatten().collect()
}

/// One item as thread_items has it.
pub struct Item {
    pub ordinal: i64,
    pub turn: String,
    pub json: String,
    pub started: Option<i64>,
    pub ended: Option<i64>,
}

const ITEM: &str = "select rollout_ordinal, turn_id, item_json, coalesce(started_at_ms, created_at_ms), completed_at_ms \
                    from thread_items where thread_id = ?1";
/// The same for a database from before items had a start and an end.
const OLD_ITEM: &str = "select rollout_ordinal, turn_id, item_json, created_at_ms, null \
                        from thread_items where thread_id = ?1";

/// The last items of a thread, or all of them, in their order.
pub fn items(db: &Connection, thread: &str, last: Option<usize>) -> Result<Vec<Item>, String> {
    let timed = columns(db, "thread_items").iter().any(|c| c == "started_at_ms");
    let limit = last.map_or(String::new(), |n| format!(" limit {n}"));
    let ask = format!("{} order by rollout_ordinal desc{limit}", if timed { ITEM } else { OLD_ITEM });
    let mut out = rows(db, &ask, thread, |r| {
        Ok(Item { ordinal: r.get(0)?, turn: r.get(1)?, json: r.get(2)?, started: r.get(3)?, ended: r.get(4)? })
    })?;
    out.reverse();
    Ok(out)
}

pub fn item(db: &Connection, thread: &str, ordinal: i64) -> Result<Item, String> {
    let ask = "select turn_id, item_json from thread_items where thread_id = ? and rollout_ordinal = ?";
    db.query_row(ask, (thread, ordinal), |r| {
        Ok(Item { ordinal, turn: r.get(0)?, json: r.get(1)?, started: None, ended: None })
    })
    .map_err(|e| e.to_string())
}

pub struct TurnRow {
    pub id: String,
    pub status: String,
    pub error: Option<String>,
    pub started: Option<f64>,
    pub took: Option<f64>,
}

pub fn turns(db: &Connection, thread: &str) -> Result<Vec<TurnRow>, String> {
    let ask = "select turn_id, status, error_json, started_at, duration_ms from thread_turns \
               where thread_id = ?1 order by rollout_ordinal";
    rows(db, ask, thread, |r| {
        let (started, took): (Option<i64>, Option<i64>) = (r.get(3)?, r.get(4)?);
        Ok(TurnRow {
            id: r.get(0)?,
            status: r.get(1)?,
            error: r.get(2)?,
            started: started.map(|s| s as f64),
            took: took.map(|ms| ms as f64 / 1000.0),
        })
    })
}

/// What is known of another thread that this one may speak of.
#[derive(Clone, Debug, Default)]
pub struct Other {
    pub id: String,
    pub path: String,
    pub name: String,
    pub role: String,
    pub model: String,
    pub task: String,
}

/// The threads around this one: those it started, the one that started it, and what else that one started.
pub fn around(db: &Connection, thread: &str) -> Result<Vec<Other>, String> {
    let ask = "with near(id) as (
                 select child_thread_id from thread_spawn_edges where parent_thread_id = ?1
                 union select parent_thread_id from thread_spawn_edges where child_thread_id = ?1
                 union select child_thread_id from thread_spawn_edges where parent_thread_id =
                   (select parent_thread_id from thread_spawn_edges where child_thread_id = ?1))
               select t.id, coalesce(agent_path, ''), coalesce(agent_nickname, ''), coalesce(agent_role, ''),
                 coalesce(model, ''), substr(first_user_message, 1, 4000)
               from near join threads t on t.id = near.id";
    rows(db, ask, thread, |r| {
        Ok(Other {
            id: r.get(0)?,
            path: r.get(1)?,
            name: r.get(2)?,
            role: r.get(3)?,
            model: r.get(4)?,
            task: r.get(5)?,
        })
    })
}

fn rows<T>(
    db: &Connection,
    ask: &str,
    thread: &str,
    read: impl Fn(&rusqlite::Row) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    let wrong = |e: rusqlite::Error| e.to_string();
    let mut ask = db.prepare(ask).map_err(wrong)?;
    // One row that can't be read costs only itself.
    let rows = ask.query_map([thread], |r| Ok(read(r))).map_err(wrong)?;
    let mut out = vec![];
    for r in rows {
        if let Ok(r) = r.map_err(wrong)? {
            out.push(r);
        }
    }
    Ok(out)
}
