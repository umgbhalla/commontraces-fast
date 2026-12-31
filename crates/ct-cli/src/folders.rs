//! Folders: which projects' sessions to show and share.

use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::config::Choice;
use crate::env::Env;

/// os.path.normpath
#[must_use]
pub fn normal(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let mut out = PathBuf::new();
    for c in Path::new(path).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            Component::ParentDir if out.has_root() => {}
            c => out.push(c),
        }
    }
    if out.as_os_str().is_empty() { ".".into() } else { out.to_string_lossy().into_owned() }
}

/// os.path.abspath
#[must_use]
pub fn absolute(env: &Env, path: &str) -> String {
    normal(&env.cwd.join(path).to_string_lossy())
}

fn comparable(env: &Env, p: &str) -> String {
    let p = env.expand(p);
    let p = if p.is_empty() { p } else { normal(&p) };
    if cfg!(windows) { p.to_lowercase().replace('\\', "/") } else { p.replace('\\', "/") }
}

/// Whether a folder is the one a setting names, or below it. The setting may be a pattern.
#[must_use]
pub fn folder_matches(env: &Env, folder: &str, pattern: &str) -> bool {
    let (f, pat) = (comparable(env, folder), comparable(env, pattern));
    let below = pat.trim_end_matches('/').to_owned() + "/";
    if pat.contains(['*', '?', '[']) {
        return fnmatch(&f, &pat) || fnmatch(&f, &(below + "*"));
    }
    f == pat || f.starts_with(&below)
}

/// fnmatch.fnmatchcase: * crosses folders, and [ starts a set only when something closes it.
#[must_use]
pub fn fnmatch(name: &str, pattern: &str) -> bool {
    let (name, pat): (Vec<char>, Vec<char>) = (name.chars().collect(), pattern.chars().collect());
    let (mut n, mut p, mut star) = (0, 0, None);
    loop {
        let step = match pat.get(p) {
            Some('*') => {
                star = Some((n, p + 1));
                p += 1;
                continue;
            }
            None if n == name.len() => return true,
            None => None,
            Some(&c) => name.get(n).and_then(|&x| match c {
                '?' => Some(1),
                '[' => match set(&pat[p..]) {
                    Some((len, not, inside)) => (in_set(inside, x) != not).then_some(len),
                    None => (x == '[').then_some(1),
                },
                c => (x == c).then_some(1),
            }),
        };
        if let Some(len) = step {
            n += 1;
            p += len;
        } else if let Some((from, after)) = star.filter(|&(from, _)| from < name.len()) {
            star = Some((from + 1, after));
            (n, p) = (from + 1, after);
        } else {
            return false;
        }
    }
}

/// The set a pattern starts with: (how long it is, whether it's turned round, what is in it).
fn set(pat: &[char]) -> Option<(usize, bool, &[char])> {
    let not = pat.get(1) == Some(&'!');
    let from = 1 + usize::from(not);
    let end = from + 1 + pat.get(from + 1..)?.iter().position(|&c| c == ']')?;
    Some((end + 1, not, &pat[from..end]))
}

fn in_set(set: &[char], c: char) -> bool {
    let mut i = 0;
    while i < set.len() {
        if i + 2 < set.len() && set[i + 1] == '-' {
            if (set[i]..=set[i + 2]).contains(&c) {
                return true;
            }
            i += 3;
        } else {
            if set[i] == c {
                return true;
            }
            i += 1;
        }
    }
    false
}

/// How a folder the user named is stored: absolute, with ~ for home. A pattern that starts with * matches
/// anywhere and is kept as it is; any other relative name is under the current folder.
#[must_use]
pub fn folder_arg(env: &Env, f: &str) -> String {
    let f = ct_core::unicode::strip(f);
    if f.starts_with('*') {
        return f.into();
    }
    env.short(&absolute(env, &env.expand(f))).into_owned()
}

/// Whether sessions from a folder are shown and shared.
#[must_use]
pub fn folder_allowed(env: &Env, folder: Option<&str>, choice: &Choice) -> bool {
    let any = |list: &[String]| folder.is_some_and(|f| !f.is_empty() && list.iter().any(|x| folder_matches(env, f, x)));
    !any(&choice.exclude) && (choice.include.is_empty() || any(&choice.include))
}

/// The folder that a session file says it ran in, from the start of the file.
#[must_use]
pub fn folder_in(head: &str) -> Option<String> {
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        let space =
            r"[\x09-\x0D\x1C-\x20\x{85}\x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}]*";
        let name = "cwd|working_dir|workingDirectory|workspaceRoot|project_root|projectRoot|directory";
        let value = r#"((?:/|~/|[A-Za-z]:\\\\)(?:[^"\\]|\\.){0,400})"#;
        Regex::new(&format!(r#""(?:{name})"{space}:{space}"{value}""#)).unwrap_or_else(|e| panic!("{e}"))
    });
    let said = &KEY.captures(head)?[1];
    let read = ct_core::json::loads(&format!("\"{said}\""));
    Some(read.ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_else(|| said.to_owned()))
}
