//! Which sessions are at work now: sessions/PID.json says so, as long as that process is there.

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use super::json::s;

pub struct Live {
    /// It is doing something, and not waiting for the person.
    pub busy: bool,
    /// Unix seconds.
    pub since: f64,
    pub name: String,
    /// The person gave it that name.
    pub named: bool,
}

/// The sessions whose process is there, by id.
pub fn all(home: &Path) -> HashMap<String, Live> {
    let Ok(dir) = std::fs::read_dir(home.join("sessions")) else { return HashMap::new() };
    // the files beside these are secret, so only PID.json is ever opened
    let ours = |p: &Path| {
        let name = p.file_name()?.to_str()?;
        name.strip_suffix(".json")?.parse::<i32>().ok()
    };
    let files = dir.flatten().map(|e| e.path()).filter_map(|p| Some((ours(&p)?, p)));
    files.filter(|(pid, _)| alive(*pid)).filter_map(|(_, p)| read(&p)).collect()
}

fn read(path: &Path) -> Option<(String, Live)> {
    let v: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let since = v.get("startedAt").and_then(Value::as_f64).unwrap_or(0.0) / 1000.0;
    let live = Live {
        busy: !matches!(s(&v, "status"), "" | "idle"),
        since,
        name: s(&v, "name").into(),
        named: s(&v, "nameSource") == "user",
    };
    Some((s(&v, "sessionId").into(), live))
}

fn alive(pid: i32) -> bool {
    use rustix::process::{Pid, test_kill_process};
    // one that isn't ours to signal is there too
    Pid::from_raw(pid)
        .filter(|p| p.as_raw_nonzero().get() > 0)
        .is_some_and(|p| test_kill_process(p) != Err(rustix::io::Errno::SRCH))
}
