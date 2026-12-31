//! The Rust against the Python: the answers recorded in fixtures/, and fresh ones for sessions made up here.

use std::path::Path;
use std::process::Command;

use ct_conformance::replay;

fn check(name: &str, cases: &str) {
    let (n, wrong) = replay(cases);
    assert!(n > 100, "{name} holds only {n} cases");
    assert!(
        wrong.is_empty(),
        "{name}: {} of {n} differ, the first ones:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(3)].join("\n")
    );
}

#[test]
fn fixtures_match() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    for name in ["by_hand.jsonl", "generated.jsonl", "python_tests.jsonl"] {
        check(name, &std::fs::read_to_string(dir.join(name)).unwrap());
    }
}

/// Runs the Python here and now. CT_SEED and CT_CASES choose others; CT_NO_PYTHON=1 leaves it out.
#[test]
fn fresh_sessions_match() {
    if std::env::var_os("CT_NO_PYTHON").is_some() {
        eprintln!("left out: CT_NO_PYTHON is set");
        return;
    }
    let var = |k: &str, or: &str| std::env::var(k).unwrap_or_else(|_| or.into());
    let (seed, count) = (var("CT_SEED", "20261231"), var("CT_CASES", "150"));
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(var("CT_PYTHON", "python3"))
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("ops.py"))
        .args(["generate", &seed, &count])
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("XDG_CACHE_HOME", home.path())
        .output()
        .expect("python3 runs the reference; set CT_NO_PYTHON=1 to go without");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    check(&format!("seed {seed}"), &String::from_utf8(out.stdout).unwrap());
}
