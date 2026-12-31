//! Discovery: where harnesses keep sessions on this machine.

use std::io::Read;
use std::path::{Path, PathBuf};

use jiff::civil::{Date, DateTime};
use jiff::{ToSpan, Zoned};

use crate::env::Env;
use crate::folders::{fnmatch, folder_in};
use crate::sqlite::{self, Harness};

/// One place a harness keeps sessions: a folder, and what is a session below it. In the pattern ** is any
/// number of folders, and * doesn't match a name that starts with a dot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub harness: &'static str,
    pub base: PathBuf,
    pub pattern: String,
    /// The harness that wrote the databases here, when they are databases.
    pub database: Option<Harness>,
}

/// Every place to look, whether or not it exists.
#[must_use]
pub fn sources(env: &Env) -> Vec<Source> {
    let home = Path::new(&env.home);
    let at = |var: &str, or: PathBuf| env.var(var).map_or(or, PathBuf::from);
    let appdata = env.var("APPDATA").map(PathBuf::from);
    let library = home.join("Library/Application Support");
    let data = at("XDG_DATA_HOME", home.join(".local/share"));
    let mut out = Vec::new();

    let mut db = |harness: Harness, base: PathBuf, pattern: &str| {
        out.push(Source { harness: harness.name(), base, pattern: pattern.into(), database: Some(harness) });
    };
    for base in [Some(at("XDG_CONFIG_HOME", home.join(".config"))), Some(library.clone()), appdata.clone()]
        .into_iter()
        .flatten()
    {
        db(Harness::Cursor, base.join("Cursor/User/globalStorage"), "state.vscdb");
    }
    db(Harness::CursorCli, home.join(".cursor/chats"), "*/*/store.db");
    db(Harness::OpenCode, at("OPENCODE_DATA_DIR", data.join("opencode")), "opencode*.db");
    if let Some(root) = env.var("GOOSE_PATH_ROOT") {
        db(Harness::Goose, Path::new(root).join("data/sessions"), "sessions.db");
    } else {
        db(Harness::Goose, data.join("goose/sessions"), "sessions.db");
        db(Harness::Goose, library.join("Block/goose/sessions"), "sessions.db");
        if let Some(base) = &appdata {
            db(Harness::Goose, base.join("Block/goose/data/sessions"), "sessions.db");
            db(Harness::Goose, base.join("Block/goose/sessions"), "sessions.db");
        }
    }
    for app in ["antigravity-cli", "antigravity"] {
        db(Harness::Antigravity, home.join(".gemini").join(app).join("conversations"), "*.db");
    }

    let mut files = |harness: &'static str, base: PathBuf, pattern: &str| {
        out.push(Source { harness, base, pattern: pattern.into(), database: None });
    };
    let codex = at("CODEX_HOME", home.join(".codex"));
    files("claude-code", at("CLAUDE_CONFIG_DIR", home.join(".claude")).join("projects"), "**/*.jsonl");
    files("codex", codex.join("sessions"), "**/*.jsonl");
    files("codex", codex.join("archived_sessions"), "**/*.jsonl");
    files("gemini-cli", home.join(".gemini/tmp"), "*/chats/*.json");
    files("qwen-code", home.join(".qwen/projects"), "*/chats/*.jsonl");
    files("pi", home.join(".pi/agent/sessions"), "**/*.jsonl");
    files("factory-droid", home.join(".factory/sessions"), "**/*.jsonl");
    files("copilot-cli", home.join(".copilot/session-state"), "**/*.jsonl");
    files("gemini-cli-log", home.join(".gemini/tmp"), "*/chats/*.jsonl");
    files("continue", home.join(".continue/sessions"), "*.json");
    files("cline", home.join(".cline/data/tasks"), "*/api_conversation_history.json");
    for base in [Some(home.join(".config")), Some(library), appdata].into_iter().flatten() {
        for app in ["Code", "Code - Insiders", "Cursor", "Windsurf", "VSCodium"] {
            for ext in ["saoudrizwan.claude-dev", "rooveterinaryinc.roo-cline", "kilocode.kilo-code"] {
                let tasks = base.join(app).join("User/globalStorage").join(ext).join("tasks");
                files("cline", tasks, "*/api_conversation_history.json");
            }
        }
    }
    out
}

impl Source {
    /// The files here now, in no particular order.
    #[must_use]
    pub fn files(&self, include_sub: bool) -> Vec<PathBuf> {
        let (mut out, parts) = (Vec::new(), self.pattern.split('/').collect::<Vec<_>>());
        walk(&self.base, &parts, include_sub, &mut Vec::new(), &mut out);
        out
    }

    /// Whether a file, which may be gone again, is one of this source's.
    #[must_use]
    pub fn holds(&self, path: &Path, include_sub: bool) -> bool {
        fn fits(names: &[String], parts: &[&str]) -> bool {
            match (names.split_first(), parts.split_first()) {
                (None, None) => true,
                (_, Some((&"**", rest))) => {
                    fits(names, rest)
                        || names.split_first().is_some_and(|(n, more)| !n.starts_with('.') && fits(more, parts))
                }
                (Some((n, names)), Some((p, parts))) => named(n, p) && fits(names, parts),
                _ => false,
            }
        }
        let Ok(rest) = path.strip_prefix(&self.base) else { return false };
        let names: Vec<String> = rest.iter().map(|n| n.to_string_lossy().into_owned()).collect();
        (include_sub || !is_sub(path)) && fits(&names, &self.pattern.split('/').collect::<Vec<_>>())
    }

    /// The sessions in one of this source's files. None for a file too small to hold one, and an error in words
    /// for a database that is locked or in a form ct doesn't know.
    pub fn sessions(&self, path: &Path, include_sub: bool) -> Result<Vec<Session>, String> {
        let Some(name) = path.to_str() else { return Err(format!("{}: its name isn't UTF-8", path.display())) };
        if let Some(db) = self.database {
            let found = db.sessions(path, include_sub).map_err(|e| format!("{name}: {e}"))?;
            return Ok(found
                .into_iter()
                .map(|l| Session {
                    harness: self.harness,
                    path: if l.id.is_empty() { name.to_owned() } else { format!("{name}#{}", l.id) },
                    size: l.size,
                    modified: l.mtime,
                    title: Some(l.title).filter(|t| !t.is_empty()),
                })
                .collect());
        }
        let Ok(at) = std::fs::metadata(path) else { return Ok(Vec::new()) };
        if !at.is_file() || at.len() <= 200 {
            return Ok(Vec::new());
        }
        let modified = sqlite::mtime(&at);
        Ok(vec![Session { harness: self.harness, path: name.to_owned(), size: at.len(), modified, title: None }])
    }
}

/// Whether a file belongs to a subagent, going by its folders.
fn is_sub(path: &Path) -> bool {
    path.parent().is_some_and(|p| p.iter().any(|n| n == "subagents"))
}

fn named(name: &str, pattern: &str) -> bool {
    if !pattern.contains('*') {
        return name == pattern;
    }
    !name.starts_with('.') && fnmatch(name, pattern)
}

/// above holds the real paths of the linked folders on the way here, so a link to a folder above it ends.
fn walk(dir: &Path, parts: &[&str], include_sub: bool, above: &mut Vec<PathBuf>, out: &mut Vec<PathBuf>) {
    let Some((&part, rest)) = parts.split_first() else { return };
    if !part.contains('*') {
        let next = dir.join(part);
        if !rest.is_empty() {
            walk(&next, rest, include_sub, above, out);
        } else if next.is_file() {
            out.push(next);
        }
        return;
    }
    let deep = part == "**";
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let (name, path) = (e.file_name(), e.path());
        let name = name.to_string_lossy();
        let Ok(kind) = e.file_type() else { continue };
        let is_dir = kind.is_dir() || (kind.is_symlink() && path.is_dir());
        if !is_dir {
            // the file a pattern ends in, here or below any number of folders
            let last = if deep { rest } else { parts };
            if last.len() == 1 && named(&name, last[0]) && (include_sub || !is_sub(&path)) {
                out.push(path);
            }
            continue;
        }
        if name.starts_with('.') || (!include_sub && name == "subagents") || !(deep || named(&name, part)) {
            continue;
        }
        let linked = kind.is_symlink();
        if linked {
            let Ok(real) = std::fs::canonicalize(&path) else { continue };
            let here = std::fs::canonicalize(dir).unwrap_or_default();
            if here.starts_with(&real) || above.contains(&real) {
                continue;
            }
            above.push(real);
        }
        walk(&path, if deep { parts } else { rest }, include_sub, above, out);
        if linked {
            above.pop();
        }
    }
}

/// One session on this machine, known without opening it unless it is in a database.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub harness: &'static str,
    /// The file, or "<database>#<id>".
    pub path: String,
    pub size: u64,
    /// When it last changed, in Unix seconds.
    pub modified: f64,
    /// Its title, where the harness keeps one. It is as the harness wrote it: not cleaned.
    pub title: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Discovered {
    /// Newest first.
    pub sessions: Vec<Session>,
    /// Databases that couldn't be read just now, and why.
    pub skipped: Vec<String>,
}

/// Every session on this machine.
#[must_use]
pub fn discover(env: &Env, include_sub: bool) -> Discovered {
    let all = std::sync::Mutex::new(Vec::new());
    let skipped = discover_each(env, include_sub, |found| {
        all.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(found);
    });
    let mut sessions = all.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
    sessions.sort_by(|a, b| b.modified.total_cmp(&a.modified).then_with(|| a.path.cmp(&b.path)));
    Discovered { sessions, skipped }
}

/// Look in each place on a thread of its own, and give what is found as it is found. Returns the databases that
/// couldn't be read, and why.
pub fn discover_each(env: &Env, include_sub: bool, give: impl Fn(Vec<Session>) + Sync) -> Vec<String> {
    let (places, give) = (sources(env), &give);
    let mut skipped = Vec::new();
    std::thread::scope(|scope| {
        let looks: Vec<_> = places
            .iter()
            .filter(|s| s.base.is_dir())
            .map(|s| {
                scope.spawn(move || {
                    let (mut found, mut skipped) = (Vec::new(), Vec::new());
                    for f in s.files(include_sub) {
                        match s.sessions(&f, include_sub) {
                            Ok(some) => found.extend(some),
                            Err(e) => skipped.push(e),
                        }
                    }
                    if !found.is_empty() {
                        give(found);
                    }
                    skipped
                })
            })
            .collect();
        for look in looks {
            match look.join() {
                Ok(some) => skipped.extend(some),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    skipped
}

/// The project folder a session ran in, if the harness records it.
#[must_use]
pub fn session_folder(name: &str) -> Option<String> {
    let (path, id) = sqlite::split_ref(name);
    let path = Path::new(path);
    if sqlite::is_database(path) {
        return sqlite::folder(path, id);
    }
    // It is nearly always in the first rows. A match found early is the one a longer read would find: a folder
    // cut off by the end of what was read has no quote after it, so nothing later could match.
    let (mut file, mut head) = (std::fs::File::open(path).ok()?, Vec::new());
    for upto in [8 * 1024, 64 * 1024, 256 * 1024_usize] {
        let want = upto - head.len();
        let got = file.by_ref().take(want as u64).read_to_end(&mut head).ok()?;
        let found = folder_in(&String::from_utf8_lossy(&head));
        if found.is_some() || got < want {
            return found;
        }
    }
    None
}

/// "claude" finds claude-code, "gemini" both of Gemini's formats, "droid" factory-droid.
#[must_use]
pub fn agent_matches(harness: &str, name: &str) -> bool {
    let name = ct_core::unicode::strip(name).to_lowercase();
    !name.is_empty() && (harness.starts_with(&name) || harness.split('-').any(|p| p == name))
}

/// How long ago something was, as lists show it.
#[must_use]
pub fn age(now: f64, then: f64) -> String {
    let s = (now - then).max(0.0) as u64;
    for (n, unit) in [(86400 * 30, "mo"), (86400, "d"), (3600, "h"), (60, "m")] {
        if s >= n {
            return format!("{}{unit}", s / n);
        }
    }
    "now".into()
}

/// A time from "7d", "12h", "yesterday", or a date like 2026-12-01, in now's time zone. As an end, a day means
/// through the end of that day.
pub fn parse_when(said: &str, end: bool, now: &Zoned) -> Result<f64, String> {
    let plain = ct_core::unicode::strip(said);
    let text = plain.to_lowercase();
    let seconds = |z: &Zoned| z.timestamp().as_nanosecond() as f64 / 1e9;
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let unit = match text[digits..].trim_start() {
        "m" => 60.0,
        "h" => 3600.0,
        "d" => 86400.0,
        "w" => 7.0 * 86400.0,
        "mo" => 30.0 * 86400.0,
        _ => 0.0,
    };
    if let (Ok(n), true) = (text[..digits].parse::<f64>(), unit > 0.0) {
        return Ok(seconds(now) - n * unit);
    }
    let day = match text.as_str() {
        "today" => Some(now.date()),
        "yesterday" => now.date().yesterday().ok(),
        t => plain_date(t),
    };
    let found = if let Some(day) = day {
        let day = if end { day.checked_add(1.day()).ok() } else { Some(day) };
        day.and_then(|d| d.to_zoned(now.time_zone().clone()).ok()).map(|z| seconds(&z))
    } else if let Ok(t) = plain.replacen(' ', "T", 1).parse::<jiff::Timestamp>() {
        Some(t.as_nanosecond() as f64 / 1e9)
    } else {
        let t = plain.parse::<DateTime>().ok();
        t.and_then(|t| t.to_zoned(now.time_zone().clone()).ok()).map(|z| seconds(&z))
    };
    found.ok_or_else(|| {
        format!(
            "Can't read {} as a time. Use 7d, 12h, yesterday, or a date like 2026-12-01.",
            ct_core::json::str_repr(said)
        )
    })
}

/// 2026-12-1 as well as 2026-12-01
fn plain_date(s: &str) -> Option<Date> {
    let parts: Vec<&str> = s.split('-').collect();
    let [y, m, d] = parts[..] else { return None };
    let number = |s: &str, len: std::ops::RangeInclusive<usize>| {
        (len.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse::<i16>().ok()).flatten()
    };
    let small = |s| number(s, 1..=2).and_then(|n| i8::try_from(n).ok());
    Date::new(number(y, 4..=4)?, small(m)?, small(d)?).ok()
}
