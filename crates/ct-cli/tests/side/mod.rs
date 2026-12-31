//! ct beside the Python cli, both in one made-up home folder.

#![allow(dead_code, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ct_core::json::{Value, loads};

const NOWHERE: &str = "http://127.0.0.1:9";

/// How the Python cli is started: python3 -c START cli/commontraces.py ... Its random ids can be all digits, which its
/// rules may take for a card number. Here they never are. What it asks goes to stdout,
/// not to stderr.
pub const START: &str = "import builtins, runpy, secrets, sys\n\
    secrets.token_hex = lambda n: 'ab' * n\n\
    def ask(q=''):\n  print(q, end='', flush=True)\n  return sys.stdin.readline().rstrip('\\n')\n\
    builtins.input = ask\ndel sys.argv[0]\nrunpy.run_path(sys.argv[0], run_name='__main__')";

pub struct Home {
    pub dir: tempfile::TempDir,
    pub vars: Vec<(String, String)>,
}

#[derive(Debug)]
pub struct Said {
    pub code: i32,
    pub out: String,
    pub err: String,
}

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// Python 3.14 knows the same letters as ct; an older one is good enough for these.
pub fn has_python() -> bool {
    std::env::var_os("CT_NO_PYTHON").is_none()
}

impl Home {
    /// A home folder with made-up sessions of every agent.
    pub fn new(seed: &str, count: &str) -> Home {
        let dir = tempfile::tempdir().unwrap();
        let h = Home { dir, vars: vec![] }.with("COMMONTRACES_GITLEAKS", "off");
        let made =
            h.run(Command::new("python3").arg(repo().join("conformance/machine.py")).args([seed, count, "clean"]));
        assert_eq!(made.code, 0, "{}", made.err);
        // what makes them asks the Python cli, which may have kept something
        for d in [".cache/commontraces", ".config/commontraces"] {
            let _ = std::fs::remove_dir_all(h.path().join(d));
        }
        h
    }

    pub fn with(mut self, k: &str, v: &str) -> Home {
        self.vars.push((k.into(), v.into()));
        self
    }

    pub fn path(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    pub fn run(&self, c: &mut Command) -> Said {
        self.run_with(c, &[])
    }

    pub fn run_with(&self, c: &mut Command, vars: &[(&str, &str)]) -> Said {
        self.run_typing(c, vars, "")
    }

    /// Run it with this on its stdin, which isn't a terminal.
    pub fn run_typing(&self, c: &mut Command, vars: &[(&str, &str)], typed: &str) -> Said {
        c.env_clear().env("HOME", self.path()).env("PATH", std::env::var_os("PATH").unwrap());
        c.env("TZ", "America/New_York").env("COMMONTRACES_OFFLINE", "1").env("PYTHONDONTWRITEBYTECODE", "1");
        // nothing listens there: no test may reach the real site
        c.env("COMMONTRACES_SITE", NOWHERE).env("HTTPS_PROXY", NOWHERE).env("https_proxy", NOWHERE);
        c.envs(self.vars.iter().cloned()).envs(vars.iter().copied()).current_dir(self.path());
        let input = if typed.is_empty() { Stdio::null() } else { Stdio::piped() };
        let mut child = c.stdin(input).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let typing = child.stdin.take().map(|mut to| {
            let typed = typed.to_owned();
            std::thread::spawn(move || to.write_all(typed.as_bytes()))
        });
        let o = child.wait_with_output().unwrap();
        if let Some(t) = typing {
            let _ = t.join().unwrap();
        }
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        Said { code: o.status.code().unwrap_or(-1), out: text(o.stdout), err: text(o.stderr) }
    }

    pub fn ct(&self, args: &[&str]) -> Said {
        self.run(Command::new(env!("CARGO_BIN_EXE_ct")).args(args))
    }

    pub fn python(&self, args: &[&str]) -> Said {
        self.run(Command::new("python3").args(["-c", START]).arg(repo().join("cli/commontraces.py")).args(args))
    }

    /// Everything in what the Python cli keeps, and in the agents' own files.
    pub fn theirs(&self) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
        let (mut out, mut folders) = (BTreeMap::new(), vec![self.path()]);
        while let Some(d) = folders.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.file_name().is_some_and(|n| n == "commontraces-ct") {
                    continue;
                }
                if p.is_dir() {
                    folders.push(p);
                    continue;
                }
                let name = p.to_string_lossy().into_owned();
                if !name.ends_with("-wal") && !name.ends_with("-shm") && !name.contains("/ours/") {
                    let at = std::fs::metadata(&p).unwrap().modified().unwrap();
                    out.insert(p.clone(), (std::fs::read(&p).unwrap(), at));
                }
            }
        }
        out
    }
}

/// The Python's words as ct says them.
pub fn as_ct(s: &str) -> String {
    s.replace(".cache/commontraces/", ".cache/commontraces-ct/")
        .replace("`commontraces ", "`ct ")
        .replace(": commontraces upload", ": ct upload")
        .replace("commontraces redact", "ct redact")
        .replace("commontraces upload", "ct upload")
        .replace("), so only the rules cleaned this one.", "), so names may still be in it.")
        .replace("), so only the cli's own patterns looked for secrets.", ").")
        .replace("`commontraces`", "`ct`")
}

/// Numbers are compared as numbers.
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::List(a), Value::List(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        (Value::Dict(a), Value::Dict(b)) => a.keys().eq(b.keys()) && a.iter().zip(b).all(|(a, b)| same(a.1, b.1)),
        _ => a == b || matches!((a.as_f64(), b.as_f64()), (Some(a), Some(b)) if (a - b).abs() < 1e-3),
    }
}

/// What a person sees has no control characters in it; the Python prints them.
pub fn visible(s: &str) -> String {
    s.chars().map(|c| if c.is_control() && c != '\n' { '\u{fffd}' } else { c }).collect()
}

pub fn alike(h: &Home, args: &[&str]) -> (Said, Said) {
    let (ours, theirs) = (h.ct(args), h.python(args));
    compare(args, &ours, &theirs);
    (ours, theirs)
}

/// Both left with the same code, and said the same.
pub fn compare(args: &[&str], ours: &Said, theirs: &Said) {
    assert_eq!(ours.code, theirs.code, "{args:?}\n{}{}\n{}{}", ours.out, ours.err, theirs.out, theirs.err);
    let out = as_ct(&theirs.out);
    match (loads(&ours.out), loads(&out)) {
        (Ok(a), Ok(b)) if args.contains(&"--json") => {
            assert!(same(&a, &b), "{args:?}\n   ct: {}\npython: {out}", ours.out);
        }
        _ => assert_eq!(visible(&ours.out), visible(&out), "{args:?}: ct first"),
    }
}

/// A cleaned file without its first line, which has an id picked at random.
pub fn body(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap().split_once('\n').unwrap().1.to_owned()
}

/// A session of Claude Code's in which this was said.
pub fn said_of(people: &str) -> String {
    let row = |kind: &str, text: &str| {
        format!(
            "{{\"type\":\"{kind}\",\"uuid\":\"u\",\"sessionId\":\"s\",\"cwd\":\"/w/x\",\"message\":{{\"role\":\"{kind}\",\"content\":\"{text}\"}}}}\n"
        )
    };
    row("user", people) + &row("assistant", "Noted. I'll write to them, and to nobody else, once the tests pass.")
}
