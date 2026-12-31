//! ct beside the Python cli: both are run in one made-up home folder, and what they print, write and leave with is held
//! against each other. What the Python keeps there has to be byte for byte the same after ct has been at it.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ct_core::json::{Value, loads};

struct Home {
    dir: tempfile::TempDir,
    vars: Vec<(String, String)>,
}

#[derive(Debug)]
struct Said {
    code: i32,
    out: String,
    err: String,
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// Python 3.14 knows the same letters as ct; an older one is good enough for these.
fn has_python() -> bool {
    std::env::var_os("CT_NO_PYTHON").is_none()
}

impl Home {
    /// A home folder with made-up sessions of every agent.
    fn new(seed: &str, count: &str) -> Home {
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

    fn with(mut self, k: &str, v: &str) -> Home {
        self.vars.push((k.into(), v.into()));
        self
    }

    fn path(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn run(&self, c: &mut Command) -> Said {
        c.env_clear().env("HOME", self.path()).env("PATH", std::env::var_os("PATH").unwrap());
        c.env("TZ", "America/New_York").env("COMMONTRACES_OFFLINE", "1").env("PYTHONDONTWRITEBYTECODE", "1");
        c.envs(self.vars.iter().cloned()).stdin(Stdio::null()).current_dir(self.path());
        let o = c.output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        Said { code: o.status.code().unwrap_or(-1), out: text(o.stdout), err: text(o.stderr) }
    }

    fn ct(&self, args: &[&str]) -> Said {
        self.run(Command::new(env!("CARGO_BIN_EXE_ct")).args(args))
    }

    fn python(&self, args: &[&str]) -> Said {
        // Its random ids can be all digits, which its rules may take for a card number. Here they never are.
        let start = "import runpy, secrets, sys; secrets.token_hex = lambda n: 'ab' * n; del sys.argv[0]; \
                     runpy.run_path(sys.argv[0], run_name='__main__')";
        self.run(Command::new("python3").args(["-c", start]).arg(repo().join("cli/commontraces.py")).args(args))
    }

    /// Everything in what the Python cli keeps, and in the agents' own files.
    fn theirs(&self) -> BTreeMap<PathBuf, (Vec<u8>, std::time::SystemTime)> {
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
fn as_ct(s: &str) -> String {
    s.replace(".cache/commontraces/", ".cache/commontraces-ct/")
        .replace("`commontraces ", "`ct ")
        .replace(": commontraces upload", ": ct upload")
        .replace("commontraces redact", "ct redact")
        .replace("commontraces upload", "ct upload")
}

/// Numbers are compared as numbers.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::List(a), Value::List(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b)),
        (Value::Dict(a), Value::Dict(b)) => a.keys().eq(b.keys()) && a.iter().zip(b).all(|(a, b)| same(a.1, b.1)),
        _ => a == b || matches!((a.as_f64(), b.as_f64()), (Some(a), Some(b)) if (a - b).abs() < 1e-3),
    }
}

/// What a person sees has no control characters in it; the Python prints them.
fn visible(s: &str) -> String {
    s.chars().map(|c| if c.is_control() && c != '\n' { '\u{fffd}' } else { c }).collect()
}

fn alike(h: &Home, args: &[&str]) -> (Said, Said) {
    let (ours, theirs) = (h.ct(args), h.python(args));
    assert_eq!(ours.code, theirs.code, "{args:?}\n{}{}\n{}{}", ours.out, ours.err, theirs.out, theirs.err);
    let out = as_ct(&theirs.out);
    match (loads(&ours.out), loads(&out)) {
        (Ok(a), Ok(b)) if args.contains(&"--json") => {
            assert!(same(&a, &b), "{args:?}\n   ct: {}\npython: {out}", ours.out);
        }
        _ => assert_eq!(visible(&ours.out), visible(&out), "{args:?}: ct first"),
    }
    (ours, theirs)
}

/// A cleaned file without its first line, which has an id picked at random.
fn body(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap().split_once('\n').unwrap().1.to_owned()
}

#[test]
fn listing_and_cleaning_are_as_the_python_does_them() {
    if !has_python() {
        return;
    }
    let h = Home::new("11", "5");
    let all = ["list", "--json", "-n", "100000"];
    let (listed, _) = alike(&h, &all);
    let rows = loads(&listed.out).unwrap();
    let rows = rows.as_list().unwrap();
    assert!(rows.len() > 40, "{}", rows.len());
    let middle = rows[rows.len() / 2].at("modified").as_f64().unwrap() as i64;
    let day =
        jiff::Timestamp::from_second(middle).unwrap().to_zoned(jiff::tz::TimeZone::get("America/New_York").unwrap());
    let day = day.strftime("%Y-%m-%d").to_string();
    // the second time from what was kept
    alike(&h, &all);
    for args in [
        &["list"][..],
        &["list", "-n", "3"],
        &["list", "-n", "0"],
        &["list", "-n", "-2", "--json"],
        &["list", "--all", "--json"],
        &["list", "--no-check", "-n", "7"],
        &["list", "--agent", "claude"],
        &["list", "--agent", "gemini", "--agent", "goose", "--json"],
        &["list", "--since", &day, "--json"],
        &["list", "--until", &day],
        &["list", "--since", &day, "--until", &day],
        &["list", "--since", "1h"],
        &["list", "--since", "1h", "--json"],
        &["list", "--folder", "/home/maren/oss"],
        &["list", "--folder", "/home/maren/*", "--json"],
        &["list", "--by-folder"],
        &["list", "--by-folder", "--json", "-n", "2"],
        &["list", "--by-folder", "-n", "2"],
        &["folders"],
        &["folders", "--json"],
        &["log"],
        &["log", "--json"],
        &["gitleaks"],
        &["gitleaks", "status", "--json"],
        &["model", "--json"],
    ] {
        if args == ["log"] || args == ["model", "--json"] {
            let (ours, theirs) = (h.ct(args), h.python(args));
            assert_eq!(ours.code, theirs.code, "{ours:?}");
            continue;
        }
        if args == ["gitleaks"] {
            assert!(h.ct(args).out.starts_with("gitleaks 8.30.1: turned off (COMMONTRACES_GITLEAKS)\n"));
            continue;
        }
        alike(&h, args);
    }
    for args in [
        &["list", "--since", "soon"][..],
        &["list", "--since", "1h", "--until", "3h"],
        &["list", "--agent", "nobody"],
        &["prep", "99999", "--json"],
        &["redact", "no.jsonl", "x"],
        &["list", "--what"],
        &["nothing"],
    ] {
        let (ours, theirs) = (h.ct(args), h.python(args));
        assert_eq!(
            (ours.code, ours.out.is_empty()),
            (theirs.code, theirs.out.is_empty()),
            "{args:?} {ours:?} {theirs:?}"
        );
        if ours.code == 1 {
            let words =
                as_ct(&theirs.err).replace("commontraces reads", "ct reads").replace("commontraces list", "ct list");
            assert_eq!(ours.err, words, "{args:?}");
        }
    }

    // each session, cleaned by both
    std::fs::create_dir(h.path().join("ours")).unwrap();
    let mut pictures = 0;
    for (i, r) in rows.iter().enumerate() {
        let n = (i + 1).to_string();
        if r.at("messages").as_i64() == Some(0) {
            continue;
        }
        alike(&h, &["check", &n, "--json"]);
        let file = |who: &str| h.path().join(format!("ours/{who}{i}.cleaned.jsonl"));
        let (ours, theirs) = (file("a"), file("b"));
        let made = |out: &Path| {
            [
                "prep".into(),
                n.clone(),
                "--no-model".into(),
                "--json".into(),
                "-o".into(),
                out.to_string_lossy().into_owned(),
            ]
        };
        let (a, b) = (made(&ours), made(&theirs));
        let (a, b) = (h.ct(&a.each_ref().map(String::as_str)), h.python(&b.each_ref().map(String::as_str)));
        let b_out = b.out.replace(&format!("ours/b{i}."), &format!("ours/a{i}."));
        let (x, y) = (loads(&a.out).unwrap(), loads(&b_out).unwrap());
        assert!(same(&x, &y), "{n}\n   ct: {}\npython: {b_out}", a.out);
        assert_eq!(body(&ours), body(&theirs), "{n}");
        let review = |p: &Path, who: &str| {
            let t = std::fs::read_to_string(p.to_string_lossy().replace(".cleaned.jsonl", ".review.json")).unwrap();
            as_ct(&t).replace(&format!("ours/{who}{i}."), "ours/x.")
        };
        assert_eq!(review(&ours, "a"), review(&theirs, "b"), "{n}");
        let folder = |who: &str| {
            let d = h.path().join(format!("ours/{who}{i}.images"));
            let all = std::fs::read_dir(d).into_iter().flatten().flatten();
            all.map(|f| (f.file_name(), std::fs::read(f.path()).unwrap())).collect::<BTreeMap<_, _>>()
        };
        assert_eq!(folder("a"), folder("b"), "{n}");
        // and once more, from the file itself, with a picture taken out
        if let Some(first) = folder("a").keys().next() {
            pictures += 1;
            for who in ["a", "b"] {
                std::fs::remove_file(h.path().join(format!("ours/{who}{i}.images")).join(first)).unwrap();
            }
        }
        let again = |out: &Path| ["prep".to_owned(), out.to_string_lossy().into_owned(), "--json".into()];
        let (a, b) = (again(&ours), again(&theirs));
        let (a, b) = (h.ct(&a.each_ref().map(String::as_str)), h.python(&b.each_ref().map(String::as_str)));
        let b_out = b.out.replace(&format!("ours/b{i}."), &format!("ours/a{i}."));
        assert!(same(&loads(&a.out).unwrap(), &loads(&b_out).unwrap()), "{n}\n   ct: {}\npython: {b_out}", a.out);
        // taking words out of it by hand
        let words = ["the", "a", "no such words in it", "tests", "[EMAIL_1]"];
        let take = |p: &Path| {
            let p = p.to_string_lossy().into_owned();
            [
                vec!["redact".to_owned(), p, "--as".into(), "my thing".into(), "--json".into()],
                words.map(str::to_owned).to_vec(),
            ]
            .concat()
        };
        let (a, b) = (take(&ours), take(&theirs));
        let of = |v: &[String]| v.iter().map(String::as_str).collect::<Vec<_>>().join("\u{1}");
        let split = |s: String| s.split('\u{1}').map(str::to_owned).collect::<Vec<_>>();
        let (a, b) = (split(of(&a)), split(of(&b)));
        let a = h.ct(&a.iter().map(String::as_str).collect::<Vec<_>>());
        let b = h.python(&b.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(a.out, b.out.replace(&format!("ours/b{i}."), &format!("ours/a{i}.")), "{n} {}{}", a.err, b.err);
        assert_eq!(body(&ours), body(&theirs), "{n}");
    }
    assert!(pictures > 2, "{pictures}");
    // in words, into the cache folder
    let (n, _) = rows.iter().enumerate().find(|(_, r)| r.at("harness").is("claude-code")).unwrap();
    alike(&h, &["check", &(n + 1).to_string()]);
    alike(&h, &["prep", &(n + 1).to_string(), "--no-model"]);
}

#[test]
fn folders_chosen_in_either_count_in_ct() {
    if !has_python() {
        return;
    }
    let h = Home::new("12", "3");
    assert_eq!(h.python(&["exclude", "/home/maren/work"]).code, 0);
    let (ours, _) = alike(&h, &["list", "--json", "-n", "1000"]);
    assert!(!ours.out.contains("/home/maren/work"));
    assert_eq!(h.python(&["include", "/home/maren/oss"]).code, 0);
    alike(&h, &["list", "--json", "-n", "1000"]);
    let before = h.theirs();
    let said = h.ct(&["exclude", "/home/maren/oss/x", "some/where"]);
    let own = h.path().join("some/where");
    let own = own.strip_prefix(h.path()).unwrap().display().to_string();
    assert!(said.out.contains(&format!("exclude: /home/maren/oss/x, ~/{own}, /home/maren/work\n")), "{}", said.out);
    assert!(
        said.out.contains("Set in commontraces, and changed there: /home/maren/oss, /home/maren/work"),
        "{}",
        said.out
    );
    let left = h.ct(&["list", "--json", "-n", "1000"]).out;
    assert!(left.contains("/home/maren/oss/tool") && !left.contains("/home/maren/oss/x"), "{left}");
    h.ct(&["exclude", "--remove", "some/where"]);
    assert!(!h.ct(&["folders"]).out.contains("where"));
    h.ct(&["folders", "--reset"]);
    alike(&h, &["folders", "--json"]);
    assert_eq!(h.theirs().keys().collect::<Vec<_>>(), before.keys().collect::<Vec<_>>());
}

/// No command changes what the Python cli keeps, its hooks, or a session.
#[test]
fn nothing_of_the_pythons_changes() {
    if !has_python() {
        return;
    }
    let h = Home::new("13", "3");
    for args in [&["exclude", "/nowhere"][..], &["list"], &["prep", "1", "--no-model"], &["prep", "2", "--no-model"]] {
        assert_eq!(h.python(args).code, 0, "{args:?}");
    }
    let config = h.path().join(".config/commontraces/config.json");
    let token = "ct_test_0123456789abcdef";
    let site = "http://127.0.0.1:9";
    std::fs::write(
        &config,
        format!("{{\"token\": \"{token}\", \"name\": \"x\", \"site\": \"{site}\", \"exclude\": [\"/nowhere\"]}}"),
    )
    .unwrap();
    std::fs::write(h.path().join(".config/commontraces/uploads.jsonl"), "{\"time\": 1, \"url\": \"theirs\"}\n")
        .unwrap();
    std::fs::create_dir_all(h.path().join(".cache/commontraces/gitleaks/8.30.1")).unwrap();
    std::fs::write(h.path().join(".cache/commontraces/gitleaks/8.30.1/gitleaks"), "theirs").unwrap();
    std::fs::create_dir_all(h.path().join(".cache/commontraces/model-env/bin")).unwrap();
    std::fs::write(h.path().join(".cache/commontraces/model-env/bin/python"), "theirs").unwrap();
    std::fs::create_dir_all(h.path().join(".local/bin")).unwrap();
    std::fs::write(h.path().join(".local/bin/commontraces"), "theirs").unwrap();
    let hook = "{\"hooks\": {\"SessionStart\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"commontraces remind --for claude-code\"}]}]}}";
    std::fs::create_dir_all(h.path().join(".claude")).unwrap();
    std::fs::write(h.path().join(".claude/settings.json"), hook).unwrap();
    let before = h.theirs();
    let own = h.path().join("ours");
    std::fs::create_dir(&own).unwrap();
    let out = own.join("a.cleaned.jsonl").to_string_lossy().into_owned();
    for args in [
        &["list"][..],
        &["list", "--json", "--all"],
        &["list", "--by-folder"],
        &["check", "1"],
        &["prep", "1"],
        &["prep", "1", "--json", "-o", &out],
        &["redact", &out, "the"],
        &["folders"],
        &["include", "/a"],
        &["exclude", "/b"],
        &["folders", "--reset"],
        &["model"],
        &["model", "use", "openai/privacy-filter"],
        &["model", "skip"],
        &["model", "remove"],
        &["gitleaks"],
        &["gitleaks", "remove"],
        &["log"],
        &["bench"],
        &["logout"],
        &["--help"],
        &["--version"],
        &[],
        // nothing answers at that site
        &["login"],
        &["whoami", "--json"],
        &["upload", "1", "--json"],
        &["publish", "abc", "--yes", "--json"],
        &["delete", "abc", "--yes", "--json"],
        &["update"],
        &["update", "status", "--json"],
        &["remind", "status"],
        &["auto", "status"],
        &["hook", "--agent", "claude-code"],
        &["mcp"],
        &["tui"],
    ] {
        let said = h.ct(args);
        assert!(!said.out.contains(token) && !said.err.contains(token), "{args:?}");
        assert!(!said.err.contains("panicked"), "{args:?} {}", said.err);
        let after = h.theirs();
        let changed: Vec<_> = before.iter().filter(|(p, b)| after.get(*p) != Some(b)).map(|b| b.0).collect();
        let new: Vec<_> = after.keys().filter(|p| !before.contains_key(*p)).collect();
        assert!(changed.is_empty() && new.is_empty(), "{args:?} changed {changed:?} and made {new:?}");
    }
}

fn said_of(people: &str) -> String {
    let row = |kind: &str, text: &str| {
        format!(
            "{{\"type\":\"{kind}\",\"uuid\":\"u\",\"sessionId\":\"s\",\"cwd\":\"/w/x\",\"message\":{{\"role\":\"{kind}\",\"content\":\"{text}\"}}}}\n"
        )
    };
    row("user", people) + &row("assistant", "Noted. I'll write to them, and to nobody else, once the tests pass.")
}

/// The real model, read by ct's worker and by the Python cli, tags the same. CT_MODEL_HOME names a home folder where
/// ct model install has been run.
#[test]
fn the_privacy_model_takes_out_what_it_does_in_the_python() {
    let Some(from) = std::env::var_os("CT_MODEL_HOME").map(PathBuf::from).filter(|_| has_python()) else {
        eprintln!("left out: CT_MODEL_HOME isn't set");
        return;
    };
    let h = Home::new("14", "3");
    for (what, to) in [
        (".cache/commontraces-ct/model-env", ".cache/commontraces-ct/model-env"),
        (".cache/commontraces-ct/model-env", ".cache/commontraces/model-env"),
        (".cache/huggingface", ".cache/huggingface"),
    ] {
        std::fs::create_dir_all(h.path().join(to).parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(from.join(what), h.path().join(to)).unwrap();
    }
    let place = h.path().join(".claude/projects/p");
    std::fs::create_dir_all(&place).unwrap();
    let people = "Please email Maren Halvorsen, who lives at 12 Rosenkrantz Street in Bergen. \u{4e2d}\u{6587} \u{1F469}\u{200D}\u{1F467} Her \
                  colleague Tobias Lindqvist (born 4 May 1981) works at Nordlys Shipping. Bash and Claude aren't people.";
    std::fs::write(place.join("people.jsonl"), said_of(people)).unwrap();
    std::fs::write(place.join("long.jsonl"), said_of(&format!("{} {people}", "all is well here, go on. ".repeat(400))))
        .unwrap();
    let listed = loads(&h.ct(&["list", "--json", "-n", "1000"]).out).unwrap();
    let (mut names, mut unsure) = (0, 0);
    std::fs::create_dir(h.path().join("ours")).unwrap();
    for (i, r) in listed.as_list().unwrap().iter().enumerate().filter(|(_, r)| r.at("messages").as_i64() != Some(0)) {
        let path = r.at("path").as_str().unwrap();
        let out = |who: &str| h.path().join(format!("ours/{who}{i}.cleaned.jsonl")).to_string_lossy().into_owned();
        let a = h.ct(&["prep", path, "--model", "--json", "-o", &out("a")]);
        let b = h.python(&["prep", path, "--model", "--json", "-o", &out("b")]);
        let b_out = b.out.replace(&format!("ours/b{i}."), &format!("ours/a{i}."));
        let (x, y) = (loads(&a.out).unwrap(), loads(&b_out).unwrap());
        assert!(same(&x, &y), "{path}\n   ct: {}{}\npython: {b_out}{}", a.out, a.err, b.err);
        assert_eq!(body(Path::new(&out("a"))), body(Path::new(&out("b"))), "{path}");
        names += x.at("model").at("replaced").as_i64().unwrap();
        unsure += x.at("model").at("unsure").as_list().unwrap().len();
        if path.contains("people") || path.contains("long") {
            let text = body(Path::new(&out("a")));
            assert!(
                !text.contains("Halvorsen") && !text.contains("Lindqvist") && !text.contains("Rosenkrantz"),
                "{text}"
            );
        }
    }
    eprintln!("the model took out {names} values and left {unsure} to look at");
    assert!(names > 5);
}

/// A model that isn't there, one that works and one that stops: what ct says, and that a name is never left in without
/// a word about it.
#[test]
fn a_model_that_may_not_run() {
    let dir = tempfile::tempdir().unwrap();
    let h = Home { dir, vars: vec![] }.with("COMMONTRACES_GITLEAKS", "off");
    let place = h.path().join(".claude/projects/p");
    std::fs::create_dir_all(&place).unwrap();
    let path = place.join("a.jsonl");
    std::fs::write(&path, said_of("\u{4e2d}\u{6587} ask Maren Halvorsen, or perhaps Tobias, and ann.lee@corp-mail.io"))
        .unwrap();
    let path = path.to_string_lossy().into_owned();
    let out = h.path().join("a.cleaned.jsonl").to_string_lossy().into_owned();
    let prep = |more: &[&str]| h.ct(&[&["prep", &path, "-o", &out][..], more].concat());
    let text = || std::fs::read_to_string(&out).unwrap();

    let said = prep(&[]);
    assert!(
        said.code == 0
            && said.out.contains("privacy model: didn't run (it isn't installed: `ct model install` adds it)")
    );
    assert!(text().contains("Maren Halvorsen") && text().contains("[EMAIL_1]"));
    std::fs::remove_file(&out).unwrap();
    let said = prep(&["--model"]);
    assert!(said.code == 1 && said.err.contains("couldn't run: it isn't installed"), "{said:?}");
    assert!(!Path::new(&out).exists());

    let env = h.path().join(".cache/commontraces-ct/model-env");
    let python = |body: &str| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(env.join("bin")).unwrap();
        std::fs::write(env.join("kinds"), "onnx").unwrap();
        let at = env.join("bin/python");
        std::fs::write(&at, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    // the first text is what the person said: "中文 ask Maren Halvorsen, or perhaps Tobias, ..."
    python(
        "cat > /dev/null; echo '@progress 5 10' >&2; echo '[{\"field\": 0, \"start\": 7, \"end\": 22, \"label\": \"PERSON\", \
         \"score\": 0.9}, {\"field\": 0, \"start\": 35, \"end\": 41, \"label\": \"PERSON\", \"score\": 0.31}]'",
    );
    let said = prep(&["--model"]);
    assert!(said.out.contains("replaced 1, left in 1 it wasn't sure of"), "{said:?}");
    assert!(said.out.contains("[PERSON_1]  Maren Halvorsen"), "{said:?}");
    assert!(text().contains("ask [PERSON_1], or perhaps Tobias, and [EMAIL_1]"), "{}", text());
    let review = loads(&std::fs::read_to_string(out.replace(".cleaned.jsonl", ".review.json")).unwrap()).unwrap();
    let u = &review.at("unsure").as_list().unwrap()[0];
    assert!(u.at("text").is("Tobias") && u.at("line").as_i64() == Some(2), "{}", review.py_str());
    assert!(!review.py_str().contains("Maren"));
    assert!(prep(&["--no-model"]).out.contains("privacy model: didn't run (it was turned off for this run)"));

    for (does, why) in [
        (
            "cat > /dev/null; echo 'Traceback' >&2; echo 'ValueError: no such file' >&2; exit 1",
            "ValueError: no such file",
        ),
        ("cat > /dev/null", "the model gave no answer"),
        (
            "cat > /dev/null; echo '[{\"field\": 9, \"start\": 0, \"end\": 1, \"label\": \"X\", \"score\": 1}]'",
            "can't be read",
        ),
    ] {
        python(does);
        let said = prep(&[]);
        assert!(
            said.code == 0 && said.out.contains("privacy model: didn't run (") && said.out.contains(why),
            "{said:?}"
        );
        std::fs::remove_file(&out).unwrap();
        let said = prep(&["--model"]);
        assert!(said.code == 1 && said.err.contains(why) && !Path::new(&out).exists(), "{said:?}");
    }
}

/// Stopped when the test ends, however that is.
struct Running(std::process::Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// --live prints what is new and what changes, and nothing else.
#[test]
fn a_list_that_stays() {
    use std::io::{BufRead, BufReader};
    let dir = tempfile::tempdir().unwrap();
    let place = dir.path().join(".claude/projects/p");
    std::fs::create_dir_all(&place).unwrap();
    let row = |text: &str, cwd: &str| {
        let pad = "and more ".repeat(20);
        format!(
            "{{\"type\":\"user\",\"uuid\":\"u\",\"sessionId\":\"s\",\"cwd\":\"{cwd}\",\"message\":{{\"role\":\"user\",\"content\":\"{text} {pad}\"}}}}\n"
        )
    };
    std::fs::write(place.join("old.jsonl"), row("the old one", "/w/x")).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_ct"))
        .args(["list", "--live", "--json", "--folder", "/w"])
        .env_clear()
        .env("HOME", dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut child = Running(child);
    let lines = BufReader::new(child.0.stdout.take().unwrap()).lines();
    let (to, from) = std::sync::mpsc::channel();
    std::thread::spawn(move || lines.map_while(Result::ok).try_for_each(|l| to.send(l)));
    let next = || loads(&from.recv_timeout(std::time::Duration::from_secs(20)).expect("no line came")).unwrap();
    let old = next();
    assert!(
        old.at("first").as_str().unwrap().starts_with("the old one") && old.at("n").as_i64() == Some(1),
        "{}",
        old.py_str()
    );
    std::thread::sleep(std::time::Duration::from_millis(1200));
    std::fs::write(place.join("other.jsonl"), row("somewhere else", "/elsewhere")).unwrap();
    std::fs::write(place.join("new.jsonl"), row("the new one", "/w/y")).unwrap();
    let new = next();
    assert!(new.at("first").as_str().unwrap().starts_with("the new one"), "{}", new.py_str());
    let both = row("the old one", "/w/x") + &row("again", "/w/x");
    std::fs::write(place.join("old.jsonl"), both).unwrap();
    let again = next();
    assert_eq!((again.at("messages").as_i64(), again.at("n").as_i64()), (Some(2), Some(1)), "{}", again.py_str());
}
