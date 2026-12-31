//! The rollouts: where a thread's log is, and its lines, packed or not.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The thread's id, from rollout-2026-01-31T10-11-12-ID.jsonl or .jsonl.zst.
pub fn id_of(name: &str) -> Option<&str> {
    let stem = name.strip_prefix("rollout-")?;
    let stem = stem.strip_suffix(".jsonl").or_else(|| stem.strip_suffix(".jsonl.zst"))?;
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    (id.as_bytes()[8] == b'-').then_some(id)
}

pub fn packed(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "zst")
}

/// Every folder that has rollouts in it: the days of sessions/, and archived_sessions/.
fn folders(home: &Path) -> Vec<PathBuf> {
    let inside = |p: &Path| -> Vec<PathBuf> {
        let Ok(all) = fs::read_dir(p) else { return vec![] };
        all.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
    };
    let months = inside(&home.join("sessions")).iter().flat_map(|y| inside(y)).collect::<Vec<_>>();
    let mut out: Vec<PathBuf> = months.iter().flat_map(|m| inside(m)).collect();
    out.push(home.join("archived_sessions"));
    out
}

/// The log of every thread on the disk, by its id, and its size. Only names and sizes are read.
pub fn all(home: &Path) -> HashMap<String, (PathBuf, u64)> {
    let folders = folders(home);
    let each = folders.len().div_ceil(8).max(1);
    let look = |some: &[PathBuf]| {
        let mut out = vec![];
        for e in some.iter().filter_map(|f| fs::read_dir(f).ok()).flat_map(|d| d.flatten()) {
            let name = e.file_name();
            let Some(id) = name.to_str().and_then(id_of) else { continue };
            out.push((id.to_string(), (e.path(), e.metadata().map_or(0, |m| m.len()))));
        }
        out
    };
    let mut out = HashMap::new();
    std::thread::scope(|s| {
        let at_work: Vec<_> = folders.chunks(each).map(|some| s.spawn(move || look(some))).collect();
        for (id, file) in at_work.into_iter().filter_map(|w| w.join().ok()).flatten() {
            // While Codex packs one there are both. The unpacked one is the one it writes to.
            let better = out.get(&id).is_none_or(|(old, _): &(PathBuf, u64)| packed(old));
            if better {
                out.insert(id, file);
            }
        }
    });
    out
}

/// Where a thread's log is now. The database says where it was before it was packed or archived.
pub fn find(home: &Path, id: &str, said: Option<&Path>) -> Option<PathBuf> {
    let either = |p: PathBuf| -> Option<PathBuf> {
        let p = if packed(&p) { p.with_extension("") } else { p };
        let zst = p.with_extension("jsonl.zst");
        [p, zst].into_iter().find(|p| p.is_file())
    };
    if let Some(said) = said {
        let archived = said.file_name().map(|n| home.join("archived_sessions").join(n));
        if let Some(p) = either(said.into()).or_else(|| either(archived?)) {
            return Some(p);
        }
    }
    all(home).remove(id).map(|(p, _)| p)
}

/// The lines of a log one after the other, each with the place it starts at.
pub struct Lines {
    from: Box<dyn BufRead + Send>,
    pub at: u64,
    line: Vec<u8>,
    /// The rest couldn't be unpacked.
    pub broken: bool,
}

impl Lines {
    pub fn open(path: &Path, at: u64) -> std::io::Result<Lines> {
        let mut file = File::open(path)?;
        let from: Box<dyn BufRead + Send> = if packed(path) {
            let mut unpack = zstd::stream::read::Decoder::new(file)?;
            unpack.window_log_max(31)?;
            let mut from = BufReader::with_capacity(1 << 18, unpack);
            std::io::copy(&mut (&mut from).take(at), &mut std::io::sink())?;
            Box::new(from)
        } else {
            file.seek(SeekFrom::Start(at))?;
            Box::new(BufReader::with_capacity(1 << 18, file))
        };
        Ok(Lines { from, at, line: vec![], broken: false })
    }

    /// Pass over the rest of a line.
    pub fn skip(&mut self) {
        self.line.clear();
        self.at += self.from.read_until(b'\n', &mut self.line).unwrap_or(0) as u64;
    }

    /// The next line and where it starts. One that isn't finished yet isn't given, and isn't counted in at.
    pub fn next(&mut self) -> Option<(u64, &[u8])> {
        self.line.clear();
        if self.from.read_until(b'\n', &mut self.line).is_err() {
            self.broken = true;
            return None;
        }
        let whole = self.line.last() == Some(&b'\n');
        if self.line.is_empty() || (!whole && serde_json::from_slice::<serde::de::IgnoredAny>(&self.line).is_err()) {
            return None;
        }
        let at = self.at;
        self.at += self.line.len() as u64;
        Some((at, self.line.trim_ascii_end()))
    }
}

/// Some lines of a log, by where they start and how long they are, in that order. A packed log is unpacked once.
pub fn some(path: &Path, mut places: Vec<(u64, u64)>) -> std::io::Result<Vec<(u64, Vec<u8>)>> {
    places.sort_unstable();
    places.dedup();
    let mut out = vec![];
    let mut lines: Option<Lines> = None;
    for (at, len) in places {
        let mut from = match lines.take() {
            Some(mut l) if packed(path) => {
                std::io::copy(&mut (&mut l.from).take(at.saturating_sub(l.at)), &mut std::io::sink())?;
                l.at = at;
                l
            }
            _ => Lines::open(path, at)?,
        };
        let mut line = vec![];
        (&mut from.from).take(len).read_to_end(&mut line)?;
        from.at += line.len() as u64;
        out.push((at, line));
        lines = Some(from);
    }
    Ok(out)
}

/// Whether the last thing the log says of a turn is that it began.
pub fn turn_is_open(path: &Path) -> bool {
    /// A turn's start that is further back than this isn't looked for.
    const FAR: u64 = 32 << 20;
    const STEP: u64 = 1 << 20;
    let Ok(mut file) = File::open(path) else { return false };
    let size = file.metadata().map_or(0, |m| m.len());
    let mut end = size;
    while end > 0 && size - end < FAR {
        let start = end.saturating_sub(STEP);
        // A little more than the step, so that a mark on the edge isn't missed.
        let mut some = vec![0; (end - start) as usize + 64.min((size - end) as usize)];
        if file.seek(SeekFrom::Start(start)).is_err() || file.read_exact(&mut some).is_err() {
            return false;
        }
        let last = |kinds: &[&str]| {
            kinds.iter().filter_map(|k| memchr::memmem::rfind(&some, format!("\"type\":\"{k}\"").as_bytes())).max()
        };
        let began = last(&["task_started", "turn_started"]);
        let ended = last(&["task_complete", "turn_complete", "turn_aborted"]);
        if began.is_some() || ended.is_some() {
            return began > ended;
        }
        end = start;
    }
    false
}

/// Whether a program has this thread open to write to it. None when that can't be known.
pub fn held(home: &Path, id: &str) -> Option<bool> {
    use rustix::process::{Flock, FlockType, fcntl_getlk};
    let lock = File::open(home.join("thread-writer-locks").join(format!("{id}.lock"))).ok()?;
    // This only asks who has the lock, it takes none. Linux doesn't tell of locks of this kind.
    let who = fcntl_getlk(&lock, &Flock::from(FlockType::WriteLock)).ok()?;
    if who.is_none() && !cfg!(target_os = "macos") { None } else { Some(who.is_some()) }
}

/// Whether the thread is at work now: a turn is open, and the program it runs in is still there.
pub fn running(home: &Path, id: &str, path: &Path) -> bool {
    if packed(path) {
        return false;
    }
    let there = held(home, id).unwrap_or_else(|| {
        // Without the lock: something was written a moment ago.
        let age = fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        age.is_some_and(|a| a < Duration::from_secs(120))
    });
    there && turn_is_open(path)
}
