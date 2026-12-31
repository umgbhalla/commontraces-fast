//! Marks and notes on steps, in ct's own folder: one file for each session that has any. The harnesses' own files are
//! never touched.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use ct_core::dict;
use ct_core::json::{Map, Value, dumps, loads};

/// The marked steps of a session by their ids, and what was written on each: "" for only a mark.
pub type Notes = BTreeMap<String, String>;

fn path(folder: &Path, session: &str) -> PathBuf {
    folder.join(format!("{:016x}.json", crate::viewer::catalog::hash(session.as_bytes())))
}

fn parse(text: &str) -> Option<(String, Notes)> {
    let v = loads(text).ok()?;
    let v = v.as_dict()?;
    let notes = v.get("steps")?.as_dict()?.iter();
    let notes = notes.map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect::<Option<_>>()?;
    Some((v.get("session")?.as_str()?.to_owned(), notes))
}

/// # Errors
/// When there is a file and it isn't one of these: then nothing is written over it.
pub fn load(folder: &Path, session: &str) -> Result<Notes, String> {
    let path = path(folder, session);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Notes::new()),
        Err(e) => return Err(format!("your notes can't be read: {e}")),
    };
    match parse(&text) {
        Some((id, notes)) if id == session => Ok(notes),
        _ => Err(format!("{} isn't a file of notes", path.display())),
    }
}

/// What is done to a step.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Mark it, or take the mark away. A mark with words on it stays.
    Mark,
    /// Write on it. No words take the mark away too.
    Write(String),
}

/// Change the mark of a step. The file says what is there now: another ct may have written meanwhile.
///
/// # Errors
/// When it can't be written, or a mark has words on it.
pub fn change(folder: &Path, session: &str, step: &str, change: Change) -> Result<Notes, String> {
    let mut notes = load(folder, session)?;
    match (change, notes.get(step)) {
        (Change::Mark, None) => drop(notes.insert(step.to_owned(), String::new())),
        (Change::Mark, Some(words)) if !words.is_empty() => {
            return Err("there is a note on it: c changes it, and without words it goes".into());
        }
        (Change::Write(words), _) if !words.is_empty() => drop(notes.insert(step.to_owned(), words)),
        (Change::Mark | Change::Write(_), _) => drop(notes.remove(step)),
    }
    let path = path(folder, session);
    let done = if notes.is_empty() {
        std::fs::remove_file(&path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
    } else {
        let steps: Map = notes.iter().map(|(k, v)| (k.clone(), Value::from(v.as_str()))).collect();
        let all: Value = dict! { "session" => session, "steps" => Value::Dict(steps) }.into();
        crate::env::write_private(&path, dumps(&all, ct_core::json::Style::PLAIN.indented(2)).as_bytes())
    };
    done.map_err(|e| format!("your notes can't be written: {e}"))?;
    Ok(notes)
}

/// How many marks each session has.
#[must_use]
pub fn counts(folder: &Path) -> HashMap<String, usize> {
    let files = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let texts = files.filter_map(|f| std::fs::read_to_string(f.path()).ok());
    texts.filter_map(|t| parse(&t)).map(|(id, notes)| (id, notes.len())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_and_notes_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let at = &dir.path().join("notes");
        assert!(load(at, "s").unwrap().is_empty() && counts(at).is_empty());
        change(at, "s", "one", Change::Mark).unwrap();
        change(at, "s", "two", Change::Write("why \"this\"?\n".into())).unwrap();
        change(at, "t", "x", Change::Mark).unwrap();
        assert_eq!(load(at, "s").unwrap()["two"], "why \"this\"?\n");
        assert_eq!((counts(at)["s"], counts(at)["t"]), (2, 1));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(path(at, "s")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(change(at, "s", "two", Change::Mark).is_err() && load(at, "s").unwrap().len() == 2);
        change(at, "t", "x", Change::Mark).unwrap();
        assert!(!path(at, "t").exists());
        std::fs::write(path(at, "s"), "{}").unwrap();
        assert!(change(at, "s", "one", Change::Mark).is_err() && path(at, "s").exists());
    }
}
