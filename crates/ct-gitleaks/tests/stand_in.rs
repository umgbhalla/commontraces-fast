//! gitleaks going wrong in every way must be an error. A small script stands in for it.

#![cfg(unix)]
#![allow(clippy::unwrap_used)] // clippy.toml allows it in tests, but not in what they call

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use ct_core::redact::Redactor;
use ct_gitleaks::{Error, Gitleaks};

const TRACE: &str = "{\"type\": \"session\", \"harness\": \"codex\", \"id\": \"0\"}\n{\"type\": \"message\", \"message\": {\"role\": \"user\", \"content\": \"it wants zq-plum-7781-fennel to let you in\\nzq-plum-7781-fennel\"}}\n";

fn stand_in(script: &str) -> (tempfile::TempDir, Gitleaks) {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("gitleaks");
    std::fs::write(&exe, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    (dir, Gitleaks::new(exe))
}

fn hits(script: &str) -> Result<Vec<ct_gitleaks::Hit>, Error> {
    stand_in(script).1.hits(TRACE)
}

#[test]
fn every_failure_is_an_error() {
    assert!(matches!(Gitleaks::new("/nonexistent/gitleaks").hits(TRACE), Err(Error::Run(_))));
    let failed = |script: &str| match hits(script) {
        Err(Error::Failed(why)) => why,
        other => panic!("{script}: {other:?}"),
    };
    assert_eq!(failed("cat >/dev/null; echo oh no >&2; echo '[]'; exit 3"), "oh no");
    assert_eq!(failed("cat >/dev/null; echo '[]'; kill -9 $$"), "");
    assert!(failed("cat >/dev/null").contains("no report"));
    for junk in ["null", "{}", "[1]", "[{\"RuleID\"", "Killed"] {
        assert!(failed(&format!("cat >/dev/null; printf '%s' '{junk}'")).contains("report"), "{junk}");
    }
}

#[test]
fn one_that_stops_reading_is_an_error() {
    let (_dir, g) = stand_in("exec 0<&-; echo '[]'");
    let long = "word ".repeat(400_000);
    assert!(matches!(g.hits(&long), Err(Error::Failed(why)) if why.contains("didn't read all")));
}

#[test]
fn one_that_hangs_is_stopped() {
    let (_dir, g) = stand_in("exec sleep 60");
    let began = Instant::now();
    let limit = Duration::from_millis(300);
    assert_eq!(g.with_timeout(limit).hits(TRACE), Err(Error::Timeout(limit)));
    assert!(began.elapsed() < Duration::from_secs(20));
}

#[test]
fn what_it_finds_goes_everywhere_and_the_rest_is_said() {
    // it flags the value while it is there, and a short one that can't be taken out alone
    let (_dir, g) = stand_in(
        r#"in=$(cat); n=$(printf '%s\n' "$in" | sed -n '/it wants/=')
short="{\"RuleID\":\"b\",\"Secret\":\"let\",\"StartLine\":$n}"
case "$in" in
  *zq-plum*) echo "[{\"RuleID\":\"a\",\"Secret\":\"zq-plum-7781-fennel\",\"StartLine\":$n},$short]" ;;
  *) echo "[$short,{\"RuleID\":\"c\",\"Secret\":\"[SECRET_1]\",\"StartLine\":$n}]" ;;
esac"#,
    );
    let (mut red, mut text) = (Redactor::new(), TRACE.to_owned());
    let report = g.clean(&mut red, &mut text).unwrap();
    assert_eq!(text, TRACE.replace("zq-plum-7781-fennel", "[SECRET_1]"));
    assert_eq!((report.replaced, report.left, report.rules), (1, vec![2], vec!["b".to_owned()]));
}

#[test]
fn nothing_to_read_needs_no_run() {
    assert_eq!(Gitleaks::new("/nonexistent/gitleaks").hits(" \n").unwrap(), []);
}
