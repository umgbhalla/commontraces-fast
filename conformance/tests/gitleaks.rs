//! The gitleaks pass against the Python's, with the real gitleaks. It runs where the pinned release is on PATH or
//! CT_GITLEAKS names it, and says so where it isn't.

#![allow(clippy::unwrap_used)] // clippy.toml allows it in tests, but not in what they call

use std::path::{Path, PathBuf};
use std::process::Command;

use ct_core::json::{self, Value};
use ct_core::redact::Redactor;
use ct_gitleaks::{Gitleaks, VERSION};

fn real() -> Option<PathBuf> {
    let named = std::env::var_os("CT_GITLEAKS").map(PathBuf::from);
    let on_path =
        || std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join("gitleaks")).find(|p| p.is_file());
    let exe = named.or_else(on_path)?;
    let version = Command::new(&exe).arg("version").output().ok()?;
    (String::from_utf8_lossy(&version.stdout).trim() == VERSION).then_some(exe)
}

#[test]
fn finds_and_replaces_what_the_python_does() {
    let Some(exe) = real().filter(|_| std::env::var_os("CT_NO_PYTHON").is_none()) else {
        eprintln!("left out: it needs python3 and gitleaks {VERSION}");
        return;
    };
    let var = |k: &str, or: &str| std::env::var(k).unwrap_or_else(|_| or.into());
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(var("CT_PYTHON", "python3"))
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("gitleaks.py"))
        .args([var("CT_SEED", "20261231"), var("CT_GITLEAKS_CASES", "12")])
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("XDG_CACHE_HOME", home.path())
        .env("COMMONTRACES_GITLEAKS", &exe)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let g = Gitleaks::new(exe);
    let mut found = 0;
    for line in String::from_utf8(out.stdout).unwrap().lines() {
        let case = json::loads(line).unwrap();
        let text = case.at("text").as_str().unwrap();
        let hits = g.hits(text).unwrap();
        found += hits.len();
        let ours: Vec<Value> = hits
            .into_iter()
            .map(|h| Value::List(vec![h.rule.into(), h.value.into(), (h.line as i64).into(), h.replace.into()]))
            .collect();
        assert_eq!(&Value::List(ours), case.at("hits"), "{text}");
        let (mut red, mut out) = (Redactor::new(), text.to_owned());
        let report = g.clean(&mut red, &mut out).unwrap();
        assert_eq!(Some(&*out), case.at("out").as_str());
        assert_eq!(Some(report.replaced as i64), case.at("replaced").as_i64(), "{text}");
        let left: Vec<Value> = report.left.iter().map(|n| (*n as i64).into()).collect();
        assert_eq!(&Value::List(left), case.at("left"));
        let rules: Vec<Value> = report.rules.into_iter().map(Value::from).collect();
        assert_eq!(&Value::List(rules), case.at("rules"));
    }
    assert!(found > 5, "gitleaks found only {found}");
}
