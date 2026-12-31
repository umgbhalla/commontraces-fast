//! Makes the machine that conformance/machine.py made up, and compares what ct finds and reads there with what
//! the Python found and read.

#![allow(clippy::unwrap_used)] // clippy.toml allows it in tests, but not in what they call

use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

use ct_cli::env::Env;
use ct_cli::prep::prep;
use ct_cli::viewer::tree::{Found, Tree};
use ct_cli::{folders, sources, sqlite};
use ct_core::json::{self, Value};
use ct_core::rules::Kind;
use ct_core::{convert, dict, pictures, trace};

fn make(home: &str, line: &Value) {
    let path = line.at("file").as_str().unwrap().replacen('~', home, 1);
    std::fs::create_dir_all(Path::new(&path).parent().unwrap()).unwrap();
    if let Some(sql) = line.at("sql").as_str() {
        rusqlite::Connection::open(&path).unwrap().execute_batch(sql).unwrap();
    } else if let Some(hex) = line.at("bytes").as_str() {
        std::fs::write(&path, convert::from_hex(hex).unwrap()).unwrap();
    } else {
        std::fs::write(&path, line.at("text").as_str().unwrap()).unwrap();
    }
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(line.at("mtime").as_i64().unwrap().try_into().unwrap());
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
}

fn read(path: &str) -> Result<Value, String> {
    let (file, id) = sqlite::split_ref(path);
    let mut found = sqlite::read(Path::new(file), id).map_err(|e| e.to_string())?;
    pictures::finish(&mut found.msgs, true).map_err(|e| e.to_string())?;
    let harness = found.harness.name().into();
    let sts = trace::to_sts(&harness, &found.model, &found.msgs, &found.title, "0000000000000000");
    let sha = trace::msgs_sha(&found.msgs).map_err(|e| e.to_string())?;
    Ok(dict! { "harness" => harness, "model" => found.model, "title" => found.title, "sts" => sts, "sha" => sha }
        .into())
}

fn answer(env: &Env, op: &str, args: &[Value]) -> Result<Value, String> {
    let text = |i: usize| args[i].as_str().unwrap();
    let path = |i: usize| text(i).replacen('~', &env.home, 1);
    let tilde = |s: &str| s.replace(&env.home, "~");
    Ok(match op {
        "discover" => {
            let sub = args[0].truthy();
            let found = sources::discover(env, sub, true);
            let places = sources::sources(env);
            for s in &found.sessions {
                let file = Path::new(sqlite::split_ref(&s.path).0);
                assert!(
                    places.iter().any(|p| p.harness == s.harness && p.holds(file, sub)),
                    "no source holds {}",
                    s.path
                );
            }
            if !sub {
                // the viewer's way of finding them, which doesn't measure databases
                let mut tree = Tree::new(sources::sources(env));
                tree.check_dirs(|_| {});
                let mut out = Found::default();
                for d in tree.stale_databases(&mut out) {
                    let how = tree.sources[usize::from(d.source)].database.unwrap();
                    let listing = how.quick_sessions(Path::new(&*d.path)).map_err(|e| e.to_string());
                    tree.listed(d, listing, std::time::Duration::ZERO, &mut out);
                }
                let mut quick: Vec<_> = tree.names().into_iter().map(|(h, n)| (h, n.to_string())).collect();
                let mut full: Vec<_> = found.sessions.iter().map(|s| (s.harness, s.path.clone())).collect();
                quick.sort();
                full.sort();
                assert_eq!(quick, full);
            }
            assert!(found.sessions.is_sorted_by(|a, b| a.modified >= b.modified));
            let mut all: Vec<_> =
                found.sessions.iter().map(|s| (s.harness, tilde(&s.path), s.size, s.modified)).collect();
            all.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
            let own = |h: &str| h == "cursor-cli" || h == "antigravity"; // the size of the database file itself
            all.into_iter()
                .map(|(h, p, size, t)| {
                    Value::List(vec![
                        h.into(),
                        p.into(),
                        if own(h) { Value::Null } else { (size as i64).into() },
                        t.into(),
                    ])
                })
                .collect::<Vec<_>>()
                .into()
        }
        "listed" => {
            let p = path(0);
            let p = Path::new(&p);
            let listed = sqlite::Harness::of(p).unwrap().sessions(p, true).map_err(|e| e.to_string())?;
            let row = |l: sqlite::Listed| {
                Value::List(vec![l.mtime.into(), l.id.into(), l.title.into(), (l.size as i64).into()])
            };
            listed.into_iter().map(row).collect::<Vec<_>>().into()
        }
        "folder" => sources::session_folder(&path(0)).map(|f| tilde(&f)).into(),
        "read" => read(&path(0))?,
        "prep" => {
            let c = prep(env, &path(0), true, Some(false), &mut |_| {})?;
            let (head, rows) = c.text.split_once('\n').unwrap();
            let Ok(Value::Dict(mut head)) = json::loads(head) else { panic!("{head}") };
            assert!(head.shift_remove("id").is_some_and(|id| id.as_str().unwrap().len() == 16));
            let taken = c.red.replaced().map(|r| {
                let kind = if r.kind == Kind::Secret { "secret" } else { "pii" };
                let row = [r.placeholder.as_str(), &r.value, kind].map(Value::from).into_iter();
                Value::List(row.chain([(r.times as i64).into()]).collect())
            });
            let taken: Vec<Value> = taken.collect();
            let left: Vec<Value> = c.left.iter().map(|n| (*n as i64).into()).collect();
            let head = json::dumps_plain(&Value::Dict(head));
            dict! { "harness" => c.harness, "head" => head, "rows" => rows, "taken" => taken, "left" => left }.into()
        }
        "folder_matches" => folders::folder_matches(env, &path(0), text(1)).into(),
        "agent_matches" => {
            let all = [
                "claude-code",
                "codex",
                "gemini-cli",
                "qwen-code",
                "pi",
                "factory-droid",
                "copilot-cli",
                "gemini-cli-log",
                "continue",
                "cline",
                "cursor",
                "cursor-cli",
                "opencode",
                "goose",
                "antigravity",
            ];
            let fit = all.into_iter().filter(|h| sources::agent_matches(h, text(0)));
            fit.map(Value::from).collect::<Vec<_>>().into()
        }
        "parse_when" => {
            let zone = jiff::tz::TimeZone::get("America/New_York").unwrap();
            let now = jiff::Timestamp::UNIX_EPOCH.to_zoned(zone);
            sources::parse_when(text(0), args[1].truthy(), &now)?.into()
        }
        other => panic!("no op {other}"),
    })
}

/// Numbers are compared as numbers: the Python's times are whole or not, by how they were kept.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::List(a), Value::List(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        _ => a == b || matches!((a.as_f64(), b.as_f64()), (Some(a), Some(b)) if (a - b).abs() < 1e-6),
    }
}

fn check(what: &str, lines: &str) {
    let dir = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(dir.path()).unwrap().to_str().unwrap().to_owned();
    let env = Env::of(&home, &[("COMMONTRACES_GITLEAKS", "off")]);
    let (mut n, mut refused, mut wrong) = (0, 0, Vec::new());
    for line in lines.lines() {
        let case = json::loads(line).unwrap();
        if case.at("file").truthy() {
            make(&home, &case);
            continue;
        }
        n += 1;
        let (op, args) = (case.at("op").as_str().unwrap(), case.at("args").as_list().unwrap());
        let ours = answer(&env, op, args);
        let failed = case.at("err").truthy();
        // Where a damaged database has something else in the place of text, the Python may hand it on as it is.
        // ct refuses the session and says so. In a few places it is the Python that stops, and ct reads on.
        if (op == "read" || op == "prep")
            && (ours.is_ok() && failed || ours.as_ref().is_err_and(|e| e.contains("isn't laid out the way")))
        {
            refused += 1;
            continue;
        }
        if match &ours {
            Ok(v) => failed || !same(v, case.at("ok")),
            Err(_) => !failed,
        } {
            let theirs = if failed { "an error".into() } else { case.at("ok").py_str() };
            let ours = ours.map_or_else(|e| format!("error: {e}"), |v| v.py_str());
            wrong.push(format!("{op} {}\n   rust: {ours}\n python: {theirs}", case.at("args").py_str()));
        }
    }
    assert!(n > 100, "{what} holds only {n} cases");
    assert!(refused * 50 < n, "{what}: {refused} of {n} refused");
    assert!(
        wrong.is_empty(),
        "{what}: {} of {n} differ, the first ones:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(4)].join("\n")
    );
}

#[test]
fn recorded_machine_matches() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/machine.jsonl");
    check("machine.jsonl", &std::fs::read_to_string(path).unwrap());
}

#[test]
fn fresh_machine_matches() {
    if std::env::var_os("CT_NO_PYTHON").is_some() {
        return;
    }
    let var = |k: &str, or: &str| std::env::var(k).unwrap_or_else(|_| or.into());
    let seed = var("CT_SEED", "20261231");
    let dir = tempfile::tempdir().unwrap();
    let mut python = Command::new(var("CT_PYTHON", "python3"));
    python.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("machine.py")).args([&seed, &var("CT_MACHINE", "12")]);
    for (k, _) in std::env::vars_os() {
        let k = k.to_string_lossy();
        if k.starts_with("XDG_")
            || ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "OPENCODE_DATA_DIR", "GOOSE_PATH_ROOT", "APPDATA"].contains(&&*k)
        {
            python.env_remove(&*k);
        }
    }
    let home = std::fs::canonicalize(dir.path()).unwrap();
    let out = python.env("HOME", home).env("TZ", "America/New_York").output().expect("python3 runs the reference");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    check(&format!("machine seed {seed}"), &String::from_utf8(out.stdout).unwrap());
}
