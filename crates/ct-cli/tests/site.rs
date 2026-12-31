//! ct against the site itself, on 127.0.0.1 with a data folder of its own (conformance/local_site.py). Where the Python cli
//! can do the same, it does it against a second one, and what both say and what both sites hold afterwards is compared.
//!
//! CT_SITE_PYTHON names a Python with what server/requirements.txt lists. Without it python3 has to have that, or these
//! are left out, and say so.

#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use ct_core::json::{Style, Value, dumps, loads};

mod side;
use side::*;

struct Site {
    child: Child,
    to: Option<ChildStdin>,
    from: BufReader<ChildStdout>,
    url: String,
    _data: tempfile::TempDir,
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Site {
    fn start() -> Option<Site> {
        let python = std::env::var_os("CT_SITE_PYTHON").unwrap_or("python3".into());
        let can = Command::new(&python).args(["-c", "import fastapi, uvicorn, jinja2, multipart"]).output();
        if !has_python() || !can.is_ok_and(|o| o.status.success()) {
            assert!(std::env::var_os("CT_SITE_PYTHON").is_none(), "CT_SITE_PYTHON can't run the site");
            eprintln!("left out: no Python here has what server/requirements.txt lists");
            return None;
        }
        let data = tempfile::tempdir().unwrap();
        let mut child = Command::new(python)
            .arg(repo().join("conformance/local_site.py"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", data.path())
            .env("CP_DATA_DIR", data.path())
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let (to, from) = (child.stdin.take(), BufReader::new(child.stdout.take().unwrap()));
        let mut s = Site { child, to, from, url: String::new(), _data: data };
        s.url = s.read().as_str().unwrap().to_owned();
        Some(s)
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        self.from.read_line(&mut line).unwrap();
        loads(&line).unwrap()
    }

    fn ask(&mut self, what: &[&str]) -> Value {
        let line = dumps(&what.iter().map(|w| Value::from(*w)).collect::<Vec<_>>().into(), Style::ASCII);
        writeln!(self.to.as_mut().unwrap(), "{line}").unwrap();
        self.read()
    }

    fn next_drafts(&mut self, are: &str, n: usize) {
        writeln!(self.to.as_mut().unwrap(), "[\"{are}\", {n}]").unwrap();
        self.read();
    }

    fn user(&mut self, name: &str) -> String {
        self.ask(&["user", name]).as_str().unwrap().to_owned()
    }

    fn items(&mut self) -> Vec<Value> {
        self.ask(&["items"]).as_list().unwrap().to_vec()
    }
}

/// One home folder, and a site for each program.
struct Both {
    h: Home,
    ours: Site,
    theirs: Site,
    tokens: [String; 2],
}

impl Both {
    fn new(seed: &str, count: &str) -> Option<Both> {
        let (mut ours, mut theirs) = (Site::start()?, Site::start()?);
        let tokens = [ours.user("ann"), theirs.user("ann")];
        let h = Home::new(seed, count);
        for skip in [h.ct(&["model", "skip"]), h.python(&["model", "skip"])] {
            assert_eq!(skip.code, 0); // so that nobody is offered a model
        }
        Some(Both { h, ours, theirs, tokens })
    }

    fn run(&self, args: &[&str], typed: Option<&str>) -> (Said, Said) {
        let python = Path::new("python3");
        let script = repo().join("cli/commontraces.py");
        let run = |exe: &Path, first: &[&str], site: &Site, token: &str| {
            let mut c = Command::new(if typed.is_some() { python } else { exe });
            if let Some(t) = typed {
                c.arg(repo().join("conformance/keys.py")).arg(t).arg(exe);
            }
            c.args(first).args(args);
            let mut said = self.h.run_with(&mut c, &[("COMMONTRACES_SITE", &site.url), ("COMMONTRACES_TOKEN", token)]);
            (said.out, said.err) = (said.out.replace(&site.url, "SITE"), said.err.replace(&site.url, "SITE"));
            said
        };
        (
            run(Path::new(env!("CARGO_BIN_EXE_ct")), &[], &self.ours, &self.tokens[0]),
            run(python, &["-c", START, &script.to_string_lossy()], &self.theirs, &self.tokens[1]),
        )
    }

    fn alike(&self, args: &[&str]) -> Said {
        let (ours, theirs) = self.run(args, None);
        compare(args, &ours, &theirs);
        ours
    }

    fn typed(&self, typed: &str, args: &[&str]) -> Said {
        let (ours, theirs) = self.run(args, Some(typed));
        compare(args, &ours, &theirs);
        ours
    }

    fn sites_agree(&mut self) -> Vec<Value> {
        let (a, b) = (self.ours.items(), self.theirs.items());
        assert_eq!(a.len(), b.len());
        for (a, b) in a.iter().zip(&b) {
            assert_eq!(a.py_str(), b.py_str());
        }
        a
    }
}

fn row(kind: &str, text: &str, cwd: &str) -> String {
    format!(
        "{{\"type\":\"{kind}\",\"uuid\":\"u\",\"sessionId\":\"s\",\"cwd\":\"{cwd}\",\"message\":{{\"role\":\"{kind}\",\"content\":\"{text}\"}}}}\n"
    )
}

/// A session with this many turns.
fn talk(about: &str, cwd: &str, turns: usize) -> String {
    let one = |i: usize| {
        row("user", &format!("please look at {about}, part {i}, and say what is wrong with it"), cwd)
            + &row(
                "assistant",
                &format!("Part {i} of {about} opens a file that it never closes. I'll fix that now."),
                cwd,
            )
    };
    (0..turns).map(one).collect()
}

#[test]
fn sending_is_as_the_python_does_it() {
    let Some(mut b) = Both::new("21", "4") else { return };
    let listed = b.alike(&["list", "--json", "-n", "1000"]);
    let listed = loads(&listed.out).unwrap();
    let rows = listed.as_list().unwrap();
    let of = |harness: &str| {
        let i = rows.iter().position(|r| r.at("harness").is(harness) && r.at("messages").as_i64() > Some(1));
        (i.unwrap() + 1).to_string()
    };
    let (claude, codex) = (of("claude-code"), of("codex"));
    let last = rows.len();
    let some = format!("1-{}", last.min(20));
    b.alike(&["whoami"]);
    b.alike(&["whoami", "--json"]);
    b.alike(&["upload", &claude, "--json"]); // without --yes it stops
    b.alike(&["upload", &claude, "--publish"]);
    b.alike(&["upload", &claude, "--yes", "--title", "  no "]);
    b.alike(&["upload", &claude, "--yes", "--json", "--no-model", "--title", "a fine title", "--notes", "went well"]);
    b.alike(&["upload", &claude, "--yes", "--json"]); // it's there already
    b.alike(&["upload", &codex, "--yes", "--outcome", "worked", "--no-images"]);
    let all = b.alike(&["upload", &some, "--yes", "--json"]);
    assert!(all.out.matches("\"uploaded\": true").count() > 5, "{}", all.out);
    let again = b.alike(&["upload", &some, "--yes"]);
    assert!(again.out.contains("you've already uploaded this one"), "{}", again.out);
    b.alike(&["upload", "--agent", "goose", "--yes", "--publish"]);
    b.alike(&["upload", "--agent", "pi", "--yes", "--publish", "--anonymous", "--json"]);
    b.alike(&["upload", "--agent", "codex", "1", "--yes"]);
    b.alike(&["upload", "--folder", "/no/such", "--yes"]);
    b.alike(&["upload", "--folder", "/no/such", "--yes", "--json"]);
    b.alike(&["upload"]);
    b.alike(&["upload", "9-3", "--json"]);
    let (ours, theirs) = b.run(&["upload", "no-such-file.jsonl", "--yes", "--json"], None);
    assert!(ours.code == theirs.code && ours.out.contains("There's no file no-such-file.jsonl."), "{ours:?}");
    let items = b.sites_agree();
    assert!(items.iter().any(|i| i.at("n_images").as_i64() > Some(0)), "no pictures went up");
    let drafts: Vec<String> =
        items.iter().filter(|i| !i.at("published").truthy()).map(|i| i.at("pid").py_str()).collect();
    assert!(drafts.len() > 5);

    // publishing and deleting
    let link = format!("https://commontraces.org/item/{}.jsonl?x#y", drafts[1]);
    b.alike(&["publish", &drafts[0], "--json"]);
    b.alike(&["publish", &drafts[0], "--yes"]);
    b.alike(&["publish", &drafts[0], "--yes"]);
    b.alike(&["publish", &link, &drafts[0], &drafts[2], "--yes", "--json", "--anonymous"]);
    b.alike(&["publish", "../me", "--yes"]);
    b.alike(&["publish", &drafts[3], "--yes", "--json"]);
    b.alike(&["delete", &drafts[3], "--json"]);
    b.alike(&["delete", &drafts[3], "--yes", "--json"]);
    b.alike(&["delete", &drafts[4], &drafts[3], "--yes"]);
    b.alike(&["delete", "nothing", "--yes", "--json"]);
    b.alike(&["whoami"]);
    b.sites_agree();

    // at the keyboard
    let place = b.h.path().join(".claude/projects/p");
    std::fs::create_dir_all(&place).unwrap();
    for (name, turns) in [("one", 1), ("two", 2), ("three", 3), ("four", 1), ("five", 1)] {
        std::fs::write(place.join(format!("{name}.jsonl")), talk(name, "/w/x", turns)).unwrap();
    }
    let at = |name: &str| place.join(format!("{name}.jsonl")).to_string_lossy().into_owned();
    b.typed("n\n", &["upload", &at("one"), &at("two")]);
    b.typed("\n\n", &["upload", &at("one"), &at("two")]);
    b.typed("y\nyes\n", &["upload", "--anonymous", &at("three"), &at("four")]);
    b.typed("Mending the fifth part\nyes\n", &["upload", &at("five")]);
    let items = b.sites_agree();
    let drafts: Vec<String> =
        items.iter().filter(|i| !i.at("published").truthy()).map(|i| i.at("pid").py_str()).collect();
    b.typed("no\n", &["publish", &drafts[0]]);
    b.typed("yes\n", &["publish", &drafts[0], &drafts[1]]);
    b.typed("no\n", &["delete", &drafts[2]]);
    b.typed("yes\n", &["delete", &drafts[0]]);
    b.sites_agree();

    // folders that aren't shared from, and secrets
    b.run(&["exclude", "/w/x"], None);
    std::fs::write(place.join("six.jsonl"), talk("six", "/w/x", 1)).unwrap();
    b.alike(&["upload", &at("six"), "--yes", "--json"]);
    b.alike(&["upload", &at("six"), "--yes", "--force"]);
    b.run(&["exclude", "--remove", "/w/x"], None);
    b.run(&["include", "/w/y"], None);
    b.alike(&["upload", &at("six"), "--yes"]);
    b.run(&["include", "--remove", "/w/y"], None);
    std::fs::write(place.join("seven.jsonl"), talk("seven", "/w/x", 1)).unwrap();
    for (who, cache) in [("ct", "commontraces-ct"), ("python", "commontraces")] {
        let said = if who == "ct" { b.h.ct(&["prep", &at("seven")]) } else { b.h.python(&["prep", &at("seven")]) };
        assert_eq!(said.code, 0, "{who} {}", said.err);
        let p = b.h.path().join(format!(".cache/{cache}/seven.cleaned.jsonl"));
        let text = std::fs::read_to_string(&p).unwrap();
        std::fs::write(&p, text.replace("never closes", &format!("never closes, with {KEY}"))).unwrap();
    }
    let cleaned = |cache: &str| b.h.path().join(format!(".cache/{cache}/seven.cleaned.jsonl"));
    let ours = b.h.run_with(
        Command::new(env!("CARGO_BIN_EXE_ct")).args(["upload", "--yes", "--json"]).arg(cleaned("commontraces-ct")),
        &[("COMMONTRACES_SITE", &b.ours.url), ("COMMONTRACES_TOKEN", &b.tokens[0])],
    );
    assert!(ours.code == 1 && ours.out.contains("still look like secrets"), "{ours:?}");
    // and each program has kept a line for what it sent
    let log = |s: &str| {
        let all = loads(&as_ct(s)).unwrap();
        let rows = all.as_list().unwrap().iter().map(|r| {
            let mut r = r.as_dict().unwrap().clone();
            r.shift_remove("time").unwrap();
            Value::from(r).py_str()
        });
        rows.collect::<Vec<_>>()
    };
    let (ours, theirs) = b.run(&["log", "--json", "-n", "1000"], None);
    assert_eq!(log(&ours.out), log(&theirs.out));
    assert!(log(&ours.out).len() > 10);
    let agents = b.ours.ask(&["asked"]);
    let version = concat!("ct/", env!("CARGO_PKG_VERSION"));
    assert!(agents.as_list().unwrap().iter().all(|a| a.as_list().unwrap()[2].is(version)));
}

const KEY: &str = concat!("sk-ant-", "api03-Zk3v9QmT7xLw2RbN8cYd5HfJ1gPs6UaE");

/// What only ct does, or does better.
#[test]
fn what_may_not_leave() {
    let Some(mut s) = Site::start() else { return };
    let token = s.user("ann");
    let dir = tempfile::tempdir().unwrap();
    let h = Home { dir, vars: vec![] };
    let place = h.path().join(".claude/projects/p");
    std::fs::create_dir_all(&place).unwrap();
    let path = place.join("a.jsonl");
    std::fs::write(&path, talk("the parser", "/w/x", 2)).unwrap();
    let path = path.to_string_lossy().into_owned();
    let url = s.url.clone();
    let send = |off: &str, more: &[&str]| {
        let args = [&["upload", &path, "--yes", "--json"][..], more].concat();
        h.run_with(
            Command::new(env!("CARGO_BIN_EXE_ct")).args(args),
            &[("COMMONTRACES_SITE", &url), ("COMMONTRACES_TOKEN", &token), ("COMMONTRACES_GITLEAKS", off)],
        )
    };
    // gitleaks isn't here and may not be fetched
    let said = send("", &[]);
    assert!(said.code == 1 && said.out.contains("gitleaks couldn't look for secrets in it"), "{said:?}");
    let said = send("/usr/bin/false", &[]);
    assert!(said.code == 1 && said.out.contains("gitleaks couldn't look for secrets in it"), "{said:?}");
    // a secret in what goes beside it
    for (at, words) in [("--title", "the title looks"), ("--notes", "the notes looks")] {
        let said = send("off", &[at, &format!("use {KEY} for it")]);
        assert!(said.code == 1 && said.out.contains(words) && !said.out.contains(KEY), "{said:?}");
    }
    // a settings file that can't be read may exclude folders
    let theirs = h.path().join(".config/commontraces/config.json");
    std::fs::create_dir_all(theirs.parent().unwrap()).unwrap();
    std::fs::write(&theirs, "{\"exclude\": [").unwrap();
    let said = send("off", &["--force"]);
    assert!(said.code == 1 && said.out.contains("it may exclude folders"), "{said:?}");
    std::fs::write(&theirs, "{\"exclude\": [\"/w\"]}").unwrap();
    let said = send("off", &[]);
    assert!(said.code == 1 && said.out.contains("/w/x is excluded by your folder settings"), "{said:?}");
    std::fs::remove_file(&theirs).unwrap();
    assert!(s.items().is_empty());

    // the site fails: the first time without saving it, the second time after
    s.next_drafts("refuse", 1);
    let said = send("off", &[]);
    assert!(said.code == 0 && said.err.contains("(not now). Trying again in 3 seconds."), "{said:?}");
    std::fs::write(&path, talk("the lexer", "/w/x", 2)).unwrap();
    s.next_drafts("lose", 1);
    let said = send("off", &[]);
    let r = loads(&said.out).unwrap();
    assert!(said.code == 0 && r.at("uploaded").truthy(), "{said:?}");
    assert!(r.at("review_url").is(&format!("{url}/item/{}", r.at("id").py_str())), "{said:?}");
    assert_eq!(s.items().len(), 2);

    // with a bucket the file doesn't go through the site
    s.ask(&["bucket"]);
    s.ask(&["asked"]);
    std::fs::write(&path, talk("the linker \u{1F980}", "/w/x", 2)).unwrap();
    let said = send("off", &["--publish"]);
    let r = loads(&said.out).unwrap();
    assert!(said.code == 0 && r.at("published").truthy() && r.at("url").as_str().is_some(), "{said:?}");
    let asked = s.ask(&["asked"]);
    let put: Vec<&[Value]> =
        asked.as_list().unwrap().iter().filter_map(Value::as_list).filter(|a| a[0].is("PUT")).collect();
    assert!(put.len() == 1 && !put[0][3].truthy(), "the login went to the bucket: {}", asked.py_str());
    let items = s.items();
    assert!(
        items[2].at("file").as_str().unwrap().contains("the linker \u{1F980}") && items[2].at("published").truthy()
    );

    // a login the site doesn't know
    let said = h.run_with(
        Command::new(env!("CARGO_BIN_EXE_ct")).args(["whoami"]),
        &[("COMMONTRACES_SITE", &url), ("COMMONTRACES_TOKEN", "ct_wrong")],
    );
    assert!(said.code == 1 && said.err.starts_with("Error: this machine's login isn't valid"), "{said:?}");
}

#[test]
fn logging_in() {
    let Some(mut s) = Site::start() else { return };
    s.user("ann");
    let dir = tempfile::tempdir().unwrap();
    // over ssh no browser is opened
    let mut h = Home { dir, vars: vec![] }.with("SSH_CONNECTION", "1").with("COMMONTRACES_SITE", "");
    let config = h.path().join(".config/commontraces-ct/config.json");
    let kept = |key: &str| loads(&std::fs::read_to_string(&config).unwrap()).unwrap().at(key).clone();
    let url = s.url.clone();
    // for an agent: a link and a code now, and any later command finishes it
    let said = h.ct(&["--site", &url, "login", "--json"]);
    let d = loads(&said.out).unwrap();
    let code = d.at("code").as_str().unwrap();
    assert!(d.at("url").is(&format!("{url}/device?code={code}")), "{}", said.out);
    let said = h.ct(&["whoami", "--json"]);
    let waits = loads(&said.out).unwrap();
    assert!(said.code == 1 && waits.at("waiting_for_approval").at("code").is(code), "{said:?}");
    assert!(h.ct(&["whoami"]).out.contains(&format!("approve the code {code}")));
    s.ask(&["approve", code, "ann"]);
    let said = h.ct(&["whoami", "--json"]);
    assert!(said.code == 0 && loads(&said.out).unwrap().at("name").is("ann"), "{said:?}");
    let token = kept("token").as_str().unwrap().to_owned();
    assert!(token.starts_with("ct_") && kept("pending") == Value::Null);
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&config).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // it's for that site only
    assert_eq!(h.ct(&["--site", "http://127.0.0.1:9", "whoami"]).code, 1);
    h.ct(&["logout"]);
    assert!(kept("token") == Value::Null && kept("site").is(&url));
    assert_eq!(h.ct(&["whoami"]).code, 1);

    // refused, while it waits
    for (then, code_is, words) in [("deny", 1, "the login was cancelled"), ("approve", 0, "as ann.")] {
        let child = Command::new(env!("CARGO_BIN_EXE_ct"))
            .args(["login"])
            .env_clear()
            .env("HOME", h.path())
            .env("SSH_CONNECTION", "1")
            .env("COMMONTRACES_SITE", &url)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let began = Instant::now();
        let code = loop {
            assert!(began.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(50));
            if let Some(code) = std::fs::read_to_string(&config).ok().map(|t| loads(&t).unwrap()) {
                let code = code.at("pending").at("user_code").clone();
                if let Some(code) = code.as_str() {
                    break code.to_owned();
                }
            }
        };
        s.ask(&[then, &code, "ann"]);
        let o = child.wait_with_output().unwrap();
        let said = String::from_utf8(o.stdout).unwrap() + &String::from_utf8(o.stderr).unwrap();
        assert!(o.status.code() == Some(code_is) && said.contains(words), "{said}");
        assert!(!said.contains("ct_"), "{said}");
    }

    // the Python cli's login is taken over once, and only read
    std::fs::remove_file(&config).unwrap();
    let theirs = h.path().join(".config/commontraces/config.json");
    std::fs::create_dir_all(theirs.parent().unwrap()).unwrap();
    let text = format!("{{\"site\": \"{url}\", \"token\": \"{}\", \"name\": \"ann\"}}", s.user("bob"));
    std::fs::write(&theirs, &text).unwrap();
    assert!(h.ct(&["whoami"]).out.starts_with(&format!("bob on {url}: 0 published")));
    h.ct(&["logout"]);
    assert_eq!(h.ct(&["whoami"]).code, 1);
    assert_eq!(std::fs::read_to_string(&theirs).unwrap(), text);
    h.vars.clear();
}

/// Nothing reads the same here but the names of the two programs and what ct has of its own.
fn mcp_words(s: &str) -> String {
    as_ct(s).replace("as upload_session gave it", "as upload_draft gave it")
}

#[test]
fn an_agent_asks_over_mcp() {
    let Some(mut b) = Both::new("22", "2") else { return };
    let path = b.h.path().join(".claude/projects/p/talk.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, talk("the parser", "/w/x", 2)).unwrap();
    let path = path.to_string_lossy().into_owned();
    let call = |name: &str, args: &str| {
        format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{{\"name\":\"{name}\",\"arguments\":{args}}}}}"
        )
    };
    let first = vec![
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\"}}"
            .to_owned(),
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}".into(),
        "not json".into(),
        String::new(),
        "{\"jsonrpc\":\"2.0\",\"id\":\"x\",\"method\":\"ping\"}".into(),
        "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"resources/list\"}".into(),
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}".into(),
        call("list_sessions", "{\"by_folder\":true}"),
        call("list_sessions", "{\"limit\":3}"),
        call("list_sessions", "{\"agent\":\"codex\",\"limit\":\"2\"}"),
        call("list_sessions", "{\"folder\":\"/no/such\"}"),
        call("list_sessions", "{\"since\":\"soon\"}"),
        call("folders", "{}"),
        call("folders", "{\"exclude\":[\"/w/x\"]}"),
        call("prepare_session", &format!("{{\"session\":\"{path}\"}}")),
        call("folders", "{\"remove\":[\"/w/x\"]}"),
        call("prepare_session", &format!("{{\"session\":\"{path}\",\"use_model\":false}}")),
        call("prepare_session", "{\"session\":\"/no/such.jsonl\"}"),
        call("prepare_session", "{}"),
        call("nothing", "{}"),
        call("account", "{}"),
        call("login", "{}"),
        call("upload_draft", &format!("{{\"path\":\"{path}\",\"title\":\"the title\"}}")),
    ];
    let both = |b: &Both, lines: &[String]| {
        let run = |c: &mut Command, site: &Site, token: &str| {
            let vars = [("COMMONTRACES_SITE", &*site.url), ("COMMONTRACES_TOKEN", token)];
            let said = b.h.run_typing(c, &vars, &(lines.join("\n") + "\n"));
            assert_eq!(said.code, 0, "{said:?}");
            said.out.replace(&site.url, "SITE")
        };
        let ours = run(Command::new(env!("CARGO_BIN_EXE_ct")).arg("mcp"), &b.ours, &b.tokens[0]);
        let script = repo().join("cli/commontraces.py");
        let theirs = run(Command::new("python3").args(["-c", START]).arg(script).arg("mcp"), &b.theirs, &b.tokens[1]);
        (ours, theirs)
    };
    // a cleaned file has a random id in it, which counts for nothing, but its length has to be the same
    let check = |ours: &str, theirs: &str| {
        let theirs = mcp_words(theirs);
        assert_eq!(ours.lines().count(), theirs.lines().count());
        for (a, b) in ours.lines().zip(theirs.lines()) {
            let (mut x, mut y) = (loads(a).unwrap(), loads(b).unwrap());
            for v in [&mut x, &mut y] {
                if let Some(r) = v.as_dict_mut().unwrap().get_mut("result").and_then(Value::as_dict_mut) {
                    r.shift_remove("serverInfo");
                }
            }
            let text = |v: &Value| {
                let t =
                    v.at("result").at("content").as_list().and_then(|l| l[0].at("text").as_str().map(str::to_owned));
                t.and_then(|t| loads(&t).ok())
            };
            match (text(&x), text(&y)) {
                (Some(x), Some(y)) => assert!(same(&x, &y), "   ct: {a}\npython: {b}"),
                _ => {
                    let no_file = a.contains("/no/such.jsonl") && a.contains("isError"); // each in its own words
                    assert!(same(&x, &y) || no_file, "   ct: {a}\npython: {b}");
                }
            }
        }
    };
    let (ours, theirs) = both(&b, &first);
    check(&ours, &theirs);

    // what was prepared goes up, and out
    let line = ours.lines().find(|l| l.contains("folder_allowed\\\": true")).unwrap();
    let made =
        loads(loads(line).unwrap().at("result").at("content").as_list().unwrap()[0].at("text").as_str().unwrap())
            .unwrap();
    let cleaned = made.at("path").as_str().unwrap().to_owned();
    assert!(!line.contains("redacted"));
    let send = |cleaned: &str| {
        [
            call("upload_draft", &format!("{{\"path\":\"{cleaned}\"}}")),
            call(
                "upload_draft",
                &format!("{{\"path\":\"{cleaned}\",\"title\":\"mend the parser\",\"outcome\":\"worked\"}}"),
            ),
            call("upload_draft", &format!("{{\"path\":\"{cleaned}\",\"title\":\"mend the parser\"}}")),
            call("publish_draft", "{\"id\":\"t000000001\"}"),
            call("publish_draft", "{\"id\":\"t000000001\"}"),
        ]
    };
    let ours = both(&b, &send(&cleaned)).0;
    assert!(ours.contains("Saved as private draft t000000001") && ours.contains("Published: SITE/item/t000000001"));
    // the Python was asked for ct's file there, so ask it for its own
    b.theirs = Site::start().unwrap();
    b.tokens[1] = b.theirs.user("ann");
    let theirs = both(&b, &send(&cleaned.replace("commontraces-ct", "commontraces"))).1;
    check(&ours, &theirs);
    b.sites_agree();
    let odd = both(&b, &[call("publish_draft", "{\"id\":\"../../me\"}")]).0;
    assert!(odd.contains("publish_draft takes a draft's id"), "{odd}");
}

/// The hooks, with the real functions of the Python cli beside them.
#[test]
fn a_line_when_an_agent_starts() {
    if !has_python() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let h = Home { dir, vars: vec![] }.with("COMMONTRACES_GITLEAKS", "off").with("COMMONTRACES_NO_UPDATE", "1");
    for d in [".claude/projects/p", ".codex", ".gemini/config"] {
        std::fs::create_dir_all(h.path().join(d)).unwrap();
    }
    let at = |f: &str| h.path().join(f);
    let files = [".claude/settings.json", ".codex/hooks.json", ".gemini/config/hooks.json"];
    let read = || files.map(|f| std::fs::read_to_string(at(f)).unwrap_or_default());
    // as Python writes them, so that taking the hook out again leaves the same bytes
    let own = "{\n  \"model\": \"x\",\n  \"hooks\": {\n    \"SessionStart\": [\n      {\n        \"hooks\": [\n          {\n            \"type\": \"command\",\n            \"command\": \"echo h\u{ed}\"\n          }\n        ]\n      }\n    ],\n    \"Stop\": []\n  },\n  \"n\": 1.5\n}\n";
    std::fs::write(at(files[0]), own).unwrap();
    std::fs::write(at(files[1]), own).unwrap();
    let empty = read();

    // each program's hooks come and go without the other's being touched
    let python_words = |s: &str| {
        let s = as_ct(s).replace("`commontraces", "`ct");
        s.replace(&*h.path().to_string_lossy(), "~")
    };
    let (ours, theirs);
    {
        let said = h.ct(&["remind", "on"]);
        assert_eq!(said.code, 0, "{said:?}");
        ours = (said.out, read());
        assert_eq!(h.python(&["remind", "status"]).out.matches(": off").count(), 3);
        assert_eq!(h.python(&["remind", "off"]).out.matches(": already off").count(), 3);
        assert_eq!(read(), ours.1, "the Python touched ct's hooks");
        assert_eq!(h.ct(&["remind", "on"]).out.matches(": already on").count(), 3);
        assert_eq!(read(), ours.1);
        assert_eq!(h.ct(&["remind", "off"]).out.matches(": off").count(), 3);
        assert_eq!(read(), empty);
        let said = h.python(&["remind", "on"]);
        theirs = (said.out, read());
        assert_eq!(h.ct(&["remind", "status"]).out.matches(": off").count(), 3);
        assert_eq!(h.ct(&["remind", "off"]).out.matches(": already off").count(), 3);
        assert_eq!(read(), theirs.1, "ct touched the Python's hooks");
        // both at once
        h.ct(&["remind", "on"]);
        assert_eq!(h.python(&["remind", "off"]).out.matches(": off").count(), 3);
        assert_eq!(read(), ours.1);
        h.python(&["remind", "on"]);
        h.ct(&["remind", "off"]);
        assert_eq!(read(), theirs.1);
        h.python(&["remind", "off"]);
        assert_eq!(read(), empty);
    }
    assert_eq!(ours.0, python_words(&theirs.0));
    // the same files, but for the command and the name of Antigravity's entry
    for (a, b) in ours.1.iter().zip(&theirs.1) {
        let gone = |v: &Value| {
            let mut all = vec![];
            fn walk(v: &Value, out: &mut Vec<String>) {
                match v {
                    Value::Dict(d) => d.iter().for_each(|(k, v)| {
                        if k == "command" {
                            out.push(v.as_str().unwrap().into());
                        } else {
                            out.push(k.replace("commontraces", "ct"));
                            walk(v, out);
                        }
                    }),
                    Value::List(l) => l.iter().for_each(|v| walk(v, out)),
                    v => out.push(v.py_str()),
                }
            }
            walk(v, &mut all);
            all
        };
        let (a, b) = (gone(&loads(a).unwrap()), gone(&loads(b).unwrap()));
        assert_eq!(a.len(), b.len());
        let differ: Vec<_> = a.iter().zip(&b).filter(|(a, b)| a != b).collect();
        assert_eq!(differ.len(), 1, "{differ:?}");
        assert!(differ[0].0.contains(" hook --agent ") && !differ[0].0.contains(" remind --for "));
    }
    // damaged settings, and Codex's other file
    std::fs::write(at(files[0]), "{\"hooks\": 3}").unwrap();
    std::fs::write(at(files[2]), "{oops").unwrap();
    std::fs::remove_file(at(files[1])).unwrap();
    std::fs::write(at(".codex/config.toml"), "[hooks]\n").unwrap();
    let before = read();
    let (a, b) = (h.ct(&["remind", "on"]), h.python(&["remind", "on"]));
    assert_eq!((a.code, b.code), (1, 1), "{a:?}");
    assert!(a.out.contains("your hooks are in config.toml") && a.out.contains("hook --agent codex"), "{}", a.out);
    assert!(
        a.out.contains("aren't laid out the way ct knows") && a.out.ends_with("Nothing was changed.\n"),
        "{}",
        a.out
    );
    assert_eq!(read(), before);
    assert_eq!(h.ct(&["remind", "on", "emacs"]).code, 1);

    // the line itself
    let place = at(".claude/projects/p");
    let old = std::time::SystemTime::now() - Duration::from_secs(2 * 86400);
    let put = |name: &str, text: &str, when: std::time::SystemTime| {
        let p = place.join(name);
        std::fs::write(&p, text).unwrap();
        std::fs::File::options().append(true).open(&p).unwrap().set_modified(when).unwrap();
    };
    put("a.jsonl", &talk("a", "/w/x", 4), old);
    put("b.jsonl", &talk("b", "/w/x", 5), old);
    put("short.jsonl", &talk("c", "/w/x", 2), old);
    put("going.jsonl", &talk("d", "/w/x", 9), std::time::SystemTime::now());
    put("ancient.jsonl", &talk("e", "/w/x", 9), old - Duration::from_secs(20 * 86400));
    put("mine.jsonl", &talk("f", "/private", 9), old);
    h.ct(&["exclude", "/private"]);
    h.python(&["exclude", "/private"]);
    let (a, b) = (h.ct(&["hook", "--agent", "claude-code"]), h.python(&["remind", "--for", "claude-code"]));
    assert_eq!((a.code, &a.err[..]), (0, ""));
    assert_eq!(a.out, b.out.replace("commontraces", "ct"));
    assert!(a.out.contains("you have 2 finished sessions to share"), "{}", a.out);
    // only once, and Antigravity always gets JSON
    assert_eq!(h.ct(&["hook", "--agent", "claude-code"]).out, "");
    assert_eq!(h.ct(&["hook", "--agent", "antigravity"]).out, "{}\n");
    let status = h.ct(&["remind", "status"]).out;
    assert!(status.contains("The last line was just now. The next one can come in 23h"), "{status}");
    // one that is too big for the hook is read after it, and the next line has it
    std::fs::remove_file(at(".cache/commontraces-ct/remind.json")).unwrap();
    let pad = format!("a long word {}", "and more ".repeat(150_000));
    put("big.jsonl", &(talk("g", "/w/x", 4) + &row("assistant", &pad, "/w/x")), old);
    assert_eq!(h.ct(&["hook", "--agent", "codex"]).out, "");
    let began = Instant::now();
    let said = loop {
        let said = h.ct(&["hook", "--agent", "codex"]).out;
        if !said.is_empty() {
            break said;
        }
        assert!(began.elapsed() < Duration::from_secs(20), "no line came");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(said.contains("you have 3 finished sessions"), "{said}");
    // with nothing it can write to, and nothing it can read
    let odd = h.run_with(Command::new(env!("CARGO_BIN_EXE_ct")).args(["hook"]), &[("XDG_CACHE_HOME", "/dev/null/x")]);
    assert_eq!((odd.code, &odd.out[..], &odd.err[..]), (0, "", ""));
}

#[test]
fn drafts_that_go_up_by_themselves() {
    let Some(mut s) = Site::start() else { return };
    let dir = tempfile::tempdir().unwrap();
    let h = Home { dir, vars: vec![] }.with("COMMONTRACES_GITLEAKS", "off").with("COMMONTRACES_SITE", &s.url.clone());
    std::fs::create_dir_all(h.path().join(".claude/projects/p")).unwrap();
    let token = s.user("ann");
    let config = h.path().join(".config/commontraces-ct/config.json");
    assert!(h.ct(&["auto", "on", "--yes"]).err.contains("Log in first"));
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        format!("{{\"site\": \"{}\", \"token\": \"{token}\", \"exclude\": [\"/private\"]}}", s.url),
    )
    .unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(2 * 86400);
    let put = |name: &str, text: &str| {
        let p = h.path().join(format!(".claude/projects/p/{name}.jsonl"));
        std::fs::write(&p, text).unwrap();
        std::fs::File::options().append(true).open(&p).unwrap().set_modified(old).unwrap();
    };
    (0..6).for_each(|i| put(&format!("s{i}"), &talk(&format!("part {i}"), "/w/x", 4)));
    put("mine", &talk("mine", "/private", 4));
    let said = h.ct(&["auto", "on"]);
    assert!(said.code == 1 && said.err.contains("Pass --yes"), "{said:?}");
    let said = h.ct(&["auto", "on", "--yes"]);
    assert!(said.code == 0 && said.out.contains("Automatic drafts: on."), "{said:?}");
    assert!(
        std::fs::read_to_string(h.path().join(".claude/settings.json"))
            .unwrap()
            .contains("ct hook --agent claude-code")
    );
    let state = h.path().join(".cache/commontraces-ct/remind.json");
    let again = || {
        // as if a quarter of an hour had passed
        let mut st = loads(&std::fs::read_to_string(&state).unwrap()).unwrap();
        st.as_dict_mut().unwrap().insert("next".into(), Value::Int(0));
        std::fs::write(&state, dumps(&st, Style::ASCII)).unwrap();
        h.ct(&["hook", "--agent", "claude-code"]).out
    };
    let wait = |s: &mut Site, n: usize| {
        let began = Instant::now();
        while s.items().len() < n {
            assert!(began.elapsed() < Duration::from_secs(30), "{} drafts", s.items().len());
            std::thread::sleep(Duration::from_millis(100));
        }
        // until the uploader has let go
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(s.items().len(), n);
    };
    assert_eq!(h.ct(&["hook", "--agent", "claude-code"]).out, "");
    wait(&mut s, 5); // five at a run
    let line = again();
    assert!(line.contains("5 finished sessions were cleaned and uploaded as private drafts"), "{line}");
    wait(&mut s, 6);
    let items = s.items();
    assert!(items.iter().all(|i| i.at("auto").truthy() && !i.at("published").truthy()));
    assert!(!items.iter().any(|i| i.at("file").as_str().unwrap().contains("mine")));
    assert_eq!(again(), "", "one line a day");
    // a model that is there and stops: nobody reads these before they go, so it doesn't
    let env = h.path().join(".cache/commontraces-ct/model-env");
    std::fs::create_dir_all(env.join("bin")).unwrap();
    std::fs::write(env.join("kinds"), "onnx").unwrap();
    std::fs::write(env.join("bin/python"), "#!/bin/sh\nexit 1\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(env.join("bin/python"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    put("names", &talk("names", "/w/x", 4));
    again();
    let began = Instant::now();
    while !std::fs::read_to_string(&state).unwrap().split("\"tried\"").nth(1).unwrap().contains("names.jsonl") {
        assert!(began.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(s.items().len(), 6);
    let status = h.ct(&["auto", "status"]).out;
    assert!(status.starts_with("Automatic drafts: on\n") && status.contains("/account#drafts"), "{status}");
    let said = h.ct(&["auto", "off"]).out;
    assert!(said.contains("Automatic drafts: off.") && said.contains("Claude Code: off"), "{said}");
    assert!(!std::fs::read_to_string(h.path().join(".claude/settings.json")).unwrap().contains("ct hook"));
    let said = h.ct(&["auto", "one", "x"]);
    assert!(said.out.contains("automatic drafts are off"), "{said:?}");
}
