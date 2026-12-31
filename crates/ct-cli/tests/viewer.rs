//! The viewer in a real terminal: ct runs on a pty, and what it writes is read by a terminal emulator.

#![cfg(unix)]
#![allow(clippy::unwrap_used)] // clippy.toml allows it in tests, but not in what they call

use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use rustix_openpty::rustix::termios::Winsize;

#[derive(Clone, Default)]
struct Heard(std::sync::Arc<std::sync::Mutex<Vec<String>>>);
impl EventListener for Heard {
    fn send_event(&self, e: Event) {
        self.0.lock().unwrap().push(format!("{e:?}"));
    }
}

struct Size(usize, usize);
impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.1
    }
    fn screen_lines(&self) -> usize {
        self.1
    }
    fn columns(&self) -> usize {
        self.0
    }
}

struct Viewer {
    child: Child,
    keys: File,
    from: Receiver<Vec<u8>>,
    term: Term<Heard>,
    parser: Processor,
    heard: Heard,
    raw: Vec<u8>,
    size: (usize, usize),
}

impl Viewer {
    fn start(home: &Path, columns: u16, rows: u16) -> Viewer {
        Viewer::with(home, columns, rows, &[])
    }

    fn with(home: &Path, columns: u16, rows: u16, vars: &[(&str, &str)]) -> Viewer {
        let size = Winsize { ws_row: rows, ws_col: columns, ws_xpixel: 0, ws_ypixel: 0 };
        let pty = rustix_openpty::openpty(None, Some(&size)).unwrap();
        let end = || Stdio::from(pty.user.try_clone().unwrap());
        let child = Command::new(env!("CARGO_BIN_EXE_ct"))
            .env_clear()
            .env("HOME", home)
            .env("TZ", "UTC")
            .env("TERM", "xterm-256color")
            .env("COMMONTRACES_OFFLINE", "1")
            .env("CT_VIEWER", "old")
            .envs(vars.iter().copied())
            .current_dir(home)
            .stdin(end())
            .stdout(end())
            .stderr(end())
            .spawn()
            .unwrap();
        let (to, from) = channel();
        let mut read = File::from(pty.controller.try_clone().unwrap());
        std::thread::spawn(move || {
            let mut b = vec![0; 1 << 16];
            while let Ok(n @ 1..) = read.read(&mut b) {
                if to.send(b[..n].to_vec()).is_err() {
                    return;
                }
            }
        });
        let (heard, size) = (Heard::default(), (usize::from(columns), usize::from(rows)));
        let term = Term::new(Config::default(), &Size(size.0, size.1), heard.clone());
        let keys = File::from(pty.controller);
        Viewer { child, keys, from, term, parser: Processor::new(), heard, raw: vec![], size }
    }

    fn row(&self, row: usize) -> String {
        let line = &self.term.grid()[Line(row as i32)];
        let cells = (0..self.size.0).map(|c| &line[Column(c)]);
        let text: String = cells.filter(|c| !c.flags.contains(Flags::WIDE_CHAR_SPACER)).map(|c| c.c).collect();
        text.trim_end().to_owned()
    }

    fn screen(&self) -> String {
        (0..self.size.1).map(|r| self.row(r) + "\n").collect()
    }

    /// Wait for the screen to be what it should.
    fn until(&mut self, what: &str, fits: impl Fn(&str) -> bool) -> String {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let s = self.screen();
            if fits(&s) {
                return s;
            }
            let left = end.saturating_duration_since(Instant::now());
            match self.from.recv_timeout(left) {
                Ok(b) => {
                    self.raw.extend(&b);
                    self.parser.advance(&mut self.term, &b);
                }
                Err(_) => panic!("never came: {what}\n{s}"),
            }
        }
    }

    fn has(&mut self, text: &str) -> String {
        self.until(text, |s| s.contains(text))
    }

    fn keys(&mut self, s: &str) {
        self.keys.write_all(s.as_bytes()).unwrap();
    }

    /// Wait for ct to end, and for the terminal to be as it was.
    fn ends(mut self) {
        let end = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                break s;
            }
            assert!(Instant::now() < end, "ct is still running");
            std::thread::sleep(Duration::from_millis(5));
        };
        while let Ok(b) = self.from.recv_timeout(Duration::from_millis(200)) {
            self.parser.advance(&mut self.term, &b);
        }
        assert!(status.success(), "{status}");
        let m = *self.term.mode();
        assert!(!m.contains(TermMode::ALT_SCREEN) && m.contains(TermMode::SHOW_CURSOR | TermMode::LINE_WRAP));
        assert!(!m.intersects(TermMode::MOUSE_MODE | TermMode::BRACKETED_PASTE | TermMode::SGR_MOUSE));
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn quoted(s: &str) -> String {
    ct_core::json::dumps(&s.into(), ct_core::json::Style::PLAIN)
}

fn user(text: &str, folder: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"uuid\":\"u\",\"cwd\":{},\"timestamp\":\"2026-12-01T12:04:00Z\",\"message\":{{\"role\":\"user\",\"content\":{}}}}}\n",
        quoted(folder),
        quoted(text)
    )
}

fn assistant(blocks: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"uuid\":\"a\",\"timestamp\":\"2026-12-01T12:05:00Z\",\"message\":{{\"role\":\"assistant\",\"content\":[{blocks}]}}}}\n"
    )
}

fn result(id: &str, text: &str, failed: bool) -> String {
    format!(
        "{{\"type\":\"user\",\"uuid\":\"r\",\"timestamp\":\"2026-12-01T12:05:02.1Z\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"{id}\",\"is_error\":{failed},\"content\":{}}}]}}}}\n",
        quoted(text)
    )
}

/// A session, and when it was last changed: so many seconds ago.
fn put(home: &Path, name: &str, text: &str, ago: u64) {
    let path = home.join(".claude/projects/p").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text).unwrap();
    let at = std::time::SystemTime::now() - Duration::from_secs(ago);
    File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
}

fn talk(home: &Path) -> String {
    let work = home.join("hub/parser").to_string_lossy().into_owned();
    let call = |id: &str, command: &str| {
        format!("{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"Bash\",\"input\":{{\"command\":\"{command}\"}}}}")
    };
    user("Fix the parser so empty input works", &work)
        + &assistant("{\"type\":\"thinking\",\"thinking\":\"the guard may be late\"}")
        + &assistant("{\"type\":\"text\",\"text\":\"The guard runs before the check.\"}")
        + &assistant(&call("t1", "cargo test -p parser"))
        + &result("t1", "running 3 tests\nall passed", false)
        + &assistant(&call("t2", "cargo fmt --check"))
        + &result("t2", "Diff in src/parse.rs", true)
        + &user("Thank you", &work)
}

#[test]
fn a_session_from_the_list_to_its_calls_and_back() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    put(home, "one.jsonl", &talk(home), 5);
    put(home, "two.jsonl", &user(&"why does search miss 中文 ".repeat(9), "/srv/kb"), 7300);
    for (columns, rows) in [(80, 24), (120, 40), (200, 60)] {
        let mut v = Viewer::start(home, columns, rows);
        let s = v.until("both titles", |s| s.contains("Fix the parser") && s.contains("why does search"));
        assert!(s.lines().next().unwrap().trim_end().ends_with("raw, on this Mac") || !cfg!(target_os = "macos"));
        assert!(s.starts_with(" 2 sessions ") && s.contains(" now  claude   ~/hub/parser"), "{s}");
        assert!(s.contains(" 2h   claude   /srv/kb"), "{s}");
        v.keys("\r");
        let s = v.has("Thank you");
        for want in [
            "you  1 Dec 12:04",
            "claude  1 Dec 12:05",
            "> thinking  the guard may",
            "> Bash  cargo test -p parser",
            "ok 2.1s",
            "failed 2.1s",
        ] {
            assert!(s.contains(want) || rows == 24, "{want}\n{s}");
        }
        assert!(!s.contains("all passed") && s.contains("raw, on this"), "{s}");
        // to the first call, by its place on the screen
        for _ in 0..2 {
            v.keys("k");
        }
        v.keys("\r");
        v.until("the call opened", |s| s.contains("command: cargo") && s.contains("it "));
        v.keys("\x7f");
        v.until("the call folded", |s| !s.contains("command: cargo"));
        v.keys("?");
        v.has("ctrl-c");
        v.keys(" qq");
        v.ends();
    }
}

#[test]
fn a_filter_and_a_mouse() {
    let home = tempfile::tempdir().unwrap();
    for n in 0..300 {
        put(
            home.path(),
            &format!("s{n}.jsonl"),
            &user(&format!("task number {n}: Größe{}", " and more".repeat(20)), "/w/x"),
            n * 60,
        );
    }
    let mut v = Viewer::start(home.path(), 90, 24);
    v.has("300 sessions");
    v.has("task number 7:");
    v.keys("/217 GRÖSSE");
    v.has("0 fit");
    v.keys("\x7f\x7f\x7f\x7f\x7f\x7fgrö");
    let s = v.has("   1 fit");
    assert!(s.contains("task number 217") && !s.contains("task number 7:"), "{s}");
    v.keys("\r\x1b");
    v.until("no filter", |s| !s.contains("filter:"));
    v.keys("G");
    v.has("task number 299:");
    v.keys("g");
    v.has("task number 0:");
    v.keys("\x1b[<65;5;5M"); // the wheel, then a click on the third row
    v.keys("\x1b[<0;5;5M\r");
    v.until("the third session", |s| s.contains("you  1 Dec") && s.contains("task number 2:"));
    v.keys("\x03");
    v.ends();
}

/// Nothing in a session, its folder or its name reaches the terminal as a control.
#[test]
fn hostile_text_is_only_shown() {
    let home = tempfile::tempdir().unwrap();
    let evil = "\x1b]0;owned\x07\x1b[2J\x1b[?1049l\u{9b}31m\u{202e}gnp.exe \x1b[6n\x1bPq\x1b\\ 👨‍👩‍👧‍👦 end";
    let text =
        user(evil, &format!("/tmp/{evil}")) + &assistant(&format!("{{\"type\":\"text\",\"text\":{}}}", quoted(evil)));
    put(home.path(), "a\x1b[31mb.jsonl", &text, 5);
    let mut v = Viewer::start(home.path(), 160, 30);
    let s = v.until("both", |s| s.matches("^[]0;owned^G^[[2J").count() >= 3);
    assert!(s.contains("<9B>31m<202E>gnp.exe"), "{s}");
    v.keys("\r");
    v.has("enter opens a line");
    let heard = v.heard.0.lock().unwrap().clone();
    assert!(!heard.iter().any(|e| e.contains("owned") || e.contains("PtyWrite") || e.contains("Title")), "{heard:?}");
    assert!(v.term.mode().contains(TermMode::ALT_SCREEN) && !v.term.mode().contains(TermMode::SHOW_CURSOR));
    let raw = String::from_utf8_lossy(&v.raw).into_owned();
    assert!(!raw.contains("\x1b]") && !raw.contains("\x1bP") && !raw.contains('\u{9b}') && !raw.contains('\u{202e}'));
    v.keys("qq");
    v.ends();
}

#[test]
fn a_long_session_reads_the_same_both_ways() {
    let home = tempfile::tempdir().unwrap();
    let mut text = String::new();
    for n in 0..3000 {
        text += &user(&format!("message {n} {}", "word ".repeat(n % 90)), "/w");
    }
    put(home.path(), "long.jsonl", &text, 5);
    let mut v = Viewer::start(home.path(), 90, 30);
    v.has("message 0");
    v.keys("\r");
    v.has("message 2999");
    v.keys("g");
    v.until("the start", |s| s.contains("message 0 ") || s.contains("message 0\n"));
    // down by pages: every message comes by
    let mut next = 0;
    while next < 400 {
        let s = v.until("the next message", |s| s.contains(&format!("message {next}")));
        while s.contains(&format!("message {next}")) {
            next += 1;
        }
        v.keys(" ");
    }
    v.keys("G");
    v.has("message 2999");
    v.has("100%");
    v.keys("bbbbbbbbbbbbbbbbbbbb");
    v.until("further up", |s| s.contains("message 292"));
    v.keys("\x03");
    v.ends();
}

#[test]
fn stops_on_a_signal_and_without_a_terminal() {
    let home = tempfile::tempdir().unwrap();
    let mut v = Viewer::start(home.path(), 80, 24);
    v.has("No agent sessions were found");
    let pid = rustix::process::Pid::from_child(&v.child);
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).unwrap();
    v.ends();
    let out = Command::new(env!("CARGO_BIN_EXE_ct")).env("HOME", home.path()).stdin(Stdio::null()).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Usage: ct"), "{out:?}");
    let wrote: Vec<_> = walk(home.path()).into_iter().filter(|p| p.is_file()).collect();
    let own = home.path().join(".cache/commontraces-ct");
    assert!(!wrote.is_empty() && wrote.iter().all(|p| p.starts_with(&own)), "{wrote:?}");
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        }
        out.push(p);
    }
    out
}

/// A database that nobody can read for now holds back nothing but its own sessions, and the list says so.
#[test]
fn a_stuck_database_holds_back_nothing_else() {
    let home = tempfile::tempdir().unwrap();
    for n in 0..50 {
        put(
            home.path(),
            &format!("s{n}.jsonl"),
            &user(&format!("task number {n}{}", " and more".repeat(20)), "/w/x"),
            n * 60,
        );
    }
    let path = home.path().join(".local/share/opencode/opencode.db");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "create table session (id text primary key, parent_id text, title text, time_updated integer, directory text);
         create table message (id text primary key, session_id text, data text);
         create table part (id text primary key, message_id text, session_id text, data text);
         insert into session values ('a', null, 'From the database', 4000000000000, '/w');
         insert into part values ('1', 'm', 'a', '{}');
         begin exclusive;",
    )
    .unwrap();
    let began = Instant::now();
    let mut v = Viewer::start(home.path(), 120, 40);
    let s = v.until("the files", |s| s.contains("still reading opencode") && s.contains("task number 30"));
    assert!(s.starts_with(" 50 sessions so far") && began.elapsed() < Duration::from_secs(3), "{s}");
    db.execute_batch("commit").unwrap();
    let s = v.has("From the database");
    assert!(s.starts_with(" 51 sessions "), "{s}");
    v.until("all read", |s| !s.contains("still reading"));
    v.keys("q");
    v.ends();
}

/// The second start shows what is there now, not what was there the first time.
#[test]
fn a_second_start_shows_what_is_there_now() {
    let home = tempfile::tempdir().unwrap();
    let name = |n: u64| format!("s{n}.jsonl");
    let task = |n: u64, what: &str| user(&format!("{what} number {n}{}", " and more".repeat(20)), "/w/x");
    for n in 0..30 {
        put(home.path(), &name(n), &task(n, "task"), n * 60 + 60);
    }
    let mut v = Viewer::start(home.path(), 160, 40);
    v.has("task number 29");
    v.until("all titles", |s| !s.contains("reading titles"));
    v.keys("q");
    v.ends();
    assert!(home.path().join(".cache/commontraces-ct/sessions.list").is_file());
    std::fs::remove_file(home.path().join(".claude/projects/p").join(name(3))).unwrap();
    put(home.path(), &name(4), &task(4, "changed"), 1);
    put(home.path(), &name(99), &task(99, "new"), 30);
    let mut v = Viewer::start(home.path(), 160, 40);
    let s = v.has(" 30 sessions   live"); // before that the count is of last time, and it says so
    assert!(!s.contains("task number 3 ") && s.contains("task number 5 "), "{s}");
    let s = v.until("titles", |s| {
        ["changed number 4", "new number 99", "task number 0"].iter().all(|t| s.contains(t))
            && !s.contains("task number 4 ")
    });
    assert!(
        s.find("changed number 4") < s.find("new number 99") && s.find("new number 99") < s.find("task number 0"),
        "{s}"
    );
    v.keys("q");
    v.ends();
}

fn append(home: &Path, name: &str, text: &str) {
    let path = home.join(".claude/projects/p").join(name);
    File::options().append(true).open(path).unwrap().write_all(text.as_bytes()).unwrap();
}

/// The list shows what happens to the sessions while it is on the screen.
#[test]
fn the_list_is_live() {
    let home = tempfile::tempdir().unwrap();
    let task = |n: u64, what: &str| user(&format!("{what} number {n}{}", " and more".repeat(20)), "/w/x");
    for n in 0..60 {
        put(home.path(), &format!("s{n}.jsonl"), &task(n, "task"), n * 60 + 120);
    }
    let dir = home.path().join(".claude/projects/p");
    let mut v = Viewer::start(home.path(), 160, 40);
    v.until("all", |s| s.starts_with(" 60 sessions   live") && s.contains("task number 0 "));
    // the picked one stays picked while others go past it
    v.keys("j");
    v.has("task number 1 and more and more and more");
    let place = |s: &str, what: &str| s.lines().position(|l| l[..l.len().min(90)].contains(what));
    // one that isn't on the screen, by a writer that keeps it open
    let mut held = File::options().append(true).open(dir.join("s50.jsonl")).unwrap();
    held.write_all(assistant("{\"type\":\"text\",\"text\":\"on it\"}").as_bytes()).unwrap();
    v.until("50 is first", |s| place(s, "task number 50") == Some(2) && place(s, "task number 1 ") == Some(4));
    put(home.path(), "new.jsonl", &task(7, "fresh"), 0);
    v.until("a new one", |s| s.starts_with(" 61 sessions") && s.contains("fresh number 7"));
    std::fs::create_dir_all(home.path().join(".codex/sessions/2026/12/31")).unwrap();
    let codex = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"i\",\"cwd\":\"/w/codex\"}}\n".to_owned()
        + "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"an agent that was not here before\"}]}}\n";
    std::fs::write(home.path().join(".codex/sessions/2026/12/31/rollout-1.jsonl"), codex).unwrap();
    v.until("a new agent", |s| s.starts_with(" 62 sessions") && s.contains("an agent that was not"));
    // rewritten in the same size, replaced, cut, removed
    put(home.path(), "s10.jsonl", &task(10, "tusk"), 0);
    v.has("tusk number 10");
    put(home.path(), "x.tmp", &task(11, "moved"), 0);
    std::fs::rename(dir.join("x.tmp"), dir.join("s11.jsonl")).unwrap();
    v.until("a replaced one", |s| s.contains("moved number 11") && !s.contains("task number 11 "));
    File::options().write(true).open(dir.join("s12.jsonl")).unwrap().set_len(0).unwrap();
    v.until("a cut one", |s| s.starts_with(" 61 sessions") && !s.contains("task number 12 "));
    std::fs::remove_file(dir.join("s13.jsonl")).unwrap();
    let s = v.until("a removed one", |s| s.starts_with(" 60 sessions") && !s.contains("task number 13 "));
    assert!(s.lines().any(|l| l.contains("task number 1 and more")), "{s}");
    v.keys("q");
    v.ends();
}

/// The reader shows what happens to the open session.
#[test]
fn the_reader_is_live() {
    let home = tempfile::tempdir().unwrap();
    let say = |n: usize| assistant(&format!("{{\"type\":\"text\",\"text\":\"line {n}.\"}}"));
    let first = user(&"what is going on here ".repeat(12), "/w/x");
    let all = |n: usize| first.clone() + &(0..n).map(say).collect::<String>();
    put(home.path(), "a.jsonl", &all(300), 0);
    let path = home.path().join(".claude/projects/p/a.jsonl");
    let mut v = Viewer::start(home.path(), 120, 30);
    v.has("line 299.");
    v.keys("\r");
    v.until("following", |s| s.contains("following") && s.contains("of 301 rows"));
    let mut held = File::options().append(true).open(&path).unwrap();
    held.write_all(say(300).as_bytes()).unwrap();
    v.has("line 300.");
    // a line in two writes, cut within a character
    let odd = assistant("{\"type\":\"text\",\"text\":\"größer.\"}");
    let cut = odd.find('ö').unwrap() + 1;
    held.write_all(&odd.as_bytes()[..cut]).unwrap();
    std::thread::sleep(Duration::from_millis(1300));
    held.write_all(&odd.as_bytes()[cut..]).unwrap();
    let s = v.has("größer.");
    assert!(!s.contains('\u{fffd}') && !s.contains("isn't JSON"), "{s}");
    // up from the end, nothing moves
    v.keys("bb");
    let still = v.until("up", |s| !s.contains("größer.") && !s.contains("following"));
    append(home.path(), "a.jsonl", &(say(301) + &say(302) + &say(303)));
    let s = v.has("3 new below");
    let lines = |s: &str| {
        s.lines()
            .filter(|l| l.contains("line ") && !l.contains("q back"))
            .map(|l| l[l.len() / 2..].to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(lines(&s), lines(&still));
    v.keys("G");
    v.until("the end", |s| s.contains("line 303.") && s.contains("following") && !s.contains("new below"));
    // an end without a line end is shown when it has been still for a while
    held.write_all(say(304).trim_end().as_bytes()).unwrap();
    v.until("an open end", |s| s.contains("line 304.") && s.contains("unterminated"));
    held.write_all(b"\n").unwrap();
    v.until("a closed end", |s| s.contains("line 304.") && !s.contains("unterminated"));
    // cut, replaced, rewritten in the same size, removed and made again
    held.set_len(all(200).len() as u64).unwrap();
    v.until("cut", |s| s.contains("line 199.") && !s.contains("line 304."));
    let new = home.path().join("new");
    std::fs::write(&new, all(150)).unwrap();
    std::fs::rename(&new, &path).unwrap();
    v.until("replaced", |s| s.contains("line 149.") && !s.contains("line 199."));
    std::fs::write(&path, all(150).replace("line 149.", "LINE 149.")).unwrap();
    v.until("rewritten", |s| s.contains("LINE 149.") && !s.contains("line 149."));
    std::fs::remove_file(&path).unwrap();
    v.until("removed", |s| s.contains("its file is gone") && s.contains("LINE 149."));
    std::fs::write(&path, all(120)).unwrap();
    v.until("there again", |s| s.contains("line 119.") && !s.contains("LINE 149.") && !s.contains("gone"));
    append(home.path(), "a.jsonl", &say(500));
    v.has("line 500.");
    v.keys("qq");
    v.ends();
}

/// A result far from its call, a call without one, and the way from one thing the person said to the next.
#[test]
fn far_apart() {
    let home = tempfile::tempdir().unwrap();
    let call = |id: &str| {
        assistant(&format!(
            "{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"Bash\",\"input\":{{\"command\":\"run {id}\"}}}}"
        ))
    };
    let filler: String = (0..3000)
        .map(|n| assistant(&format!("{{\"type\":\"text\",\"text\":\"filler {n}. {}\"}}", "x".repeat(300))))
        .collect();
    let text = user(&"the first thing I said ".repeat(12), "/w/x")
        + &call("far")
        + &call("lost")
        + &filler
        + &result("far", "at last", true)
        + &user("the second thing", "/w/x")
        + &filler
        + &user("the third thing", "/w/x");
    put(home.path(), "a.jsonl", &text, 0);
    let mut v = Viewer::start(home.path(), 120, 30);
    v.has("the third thing");
    v.keys("\r[");
    v.until("the second", |s| s.contains("the second thing") && s.contains("filler 0."));
    v.keys("[");
    let s = v.until("the first", |s| s.contains("the first thing I said") && s.contains("no result yet"));
    let line = |s: &str, what: &str| s.lines().find(|l| l.contains(what)).unwrap().to_owned();
    assert!(line(&s, "run far").contains("failed") && line(&s, "run lost").contains("no result yet"), "{s}");
    append(home.path(), "a.jsonl", &result("lost", "found", false));
    v.until("its result", |s| line(s, "run lost").contains("ok") && s.contains("new below"));
    v.keys("[");
    v.has("You said nothing further that way.");
    v.keys("]]");
    v.until("the third", |s| s.contains("the third thing"));
    v.keys("qq");
    v.ends();
}

/// Words are found wherever they are: far away, in a result that is folded under its call, and far into a long text.
#[test]
fn looking_for_words() {
    let home = tempfile::tempdir().unwrap();
    let call =
        assistant("{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"Bash\",\"input\":{\"command\":\"cat notes\"}}");
    let filler = |from: usize| -> String {
        (from..from + 4000)
            .map(|n| assistant(&format!("{{\"type\":\"text\",\"text\":\"filler {n}. {}\"}}", "x".repeat(300))))
            .collect()
    };
    let long = "some words that go on\n".repeat(20_000) + "the Marmot \"sleeps\" here";
    let text = user(&"a question to begin with ".repeat(12), "/w/x")
        + &call
        + &result("t1", "one\ntwo\nthe marmot \"sleeps\" there\nfour", false)
        + &filler(0)
        + &user(&long, "/w/x")
        + &filler(4000)
        + &user("that is all", "/w/x");
    put(home.path(), "a.jsonl", &text, 0);
    let mut v = Viewer::start(home.path(), 120, 30);
    v.has("that is all");
    v.keys("\r/marmot \"sl");
    v.has("look for: marmot \"sl_");
    v.keys("\r");
    let s = v.until("the last place", |s| s.contains("the Marmot \"sleeps\" here") && s.contains("2 of 2 "));
    assert!(!s.contains("filler"), "{s}");
    v.keys("N");
    let s = v.until("the first place", |s| s.contains("the marmot \"sleeps\" there") && s.contains("1 of 2 "));
    assert!(s.contains("v Bash  cat notes"), "{s}");
    v.keys("N");
    v.has("That is the last place it is in.");
    v.keys("n");
    v.until("on again", |s| s.contains("the Marmot \"sleeps\" here") && s.contains("2 of 2 "));
    append(home.path(), "a.jsonl", &user("another marmot \"slept\"", "/w/x"));
    v.has("2 of 3 ");
    v.keys("n");
    v.until("what came later", |s| s.contains("another marmot") && s.contains("3 of 3 "));
    v.keys("/Marmot\r");
    v.until("capitals", |s| s.contains("the Marmot \"sleeps\" here") && s.contains("1 of 1 "));
    v.keys("/no such words\r");
    v.has("It isn't in this session.");
    v.keys("\x1b");
    v.until("no search", |s| s.contains("enter opens a line"));
    v.keys("qq");
    v.ends();
}

/// A session in a database is live too, also when a row that was there changes.
#[test]
fn a_live_database() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(".local/share/opencode/opencode.db");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "pragma journal_mode=wal;
         create table session (id text primary key, parent_id text, title text, time_updated integer, directory text);
         create table message (id text primary key, session_id text, time_created integer, data text);
         create table part (id text primary key, message_id text, session_id text, time_updated integer, data text);
         insert into session values ('a', null, 'In a database', 4000000000000, '/w');
         insert into message values ('m', 'a', 1, '{\"role\":\"assistant\"}');",
    )
    .unwrap();
    let part = |n: usize, text: &str| {
        let data = format!("{{\"type\":\"text\",\"text\":\"{text}\"}}");
        db.execute("insert or replace into part values (?, 'm', 'a', ?, ?)", (format!("p{n:05}"), n as i64, data))
            .unwrap();
    };
    db.execute_batch("begin").unwrap();
    for n in 0..5000 {
        part(n, &format!("part {n}."));
    }
    db.execute_batch("commit").unwrap();
    let mut v = Viewer::start(home.path(), 120, 30);
    v.has("part 4999.");
    v.keys("\r");
    part(5000, "being wri");
    v.has("being wri");
    part(5000, "being written, and done");
    v.has("being written, and done");
    v.keys("g");
    v.until("the start", |s| s.contains("part 0.") && !s.contains("part 4999."));
    part(5001, "and one more");
    v.until("new", |s| s.contains("1 new below") && s.contains("part 0."));
    v.keys("/part 2500\r");
    // from the start there is nothing before it, so it goes on
    v.until("found", |s| s.contains("part 2500.") && s.contains("1 of 1 "));
    v.keys("G");
    v.has("and one more");
    v.keys("\x1bqq");
    v.ends();
}

/// A program that stands in for gitleaks.
#[cfg(unix)]
fn stand_in(home: &Path, name: &str, script: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = home.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_string_lossy().into_owned()
}

/// The cleaned view shows what cleaning made, says that it is that, and shows nothing when gitleaks didn't read it.
#[cfg(unix)]
#[test]
fn the_cleaned_view() {
    let home = tempfile::tempdir().unwrap();
    let key = concat!("sk-ant-", "api03-Zk3v9QmT7xLw2RbN8cYd5HfJ1gPs6UaE");
    let text = user("write to ann.lee@corp-mail.io please", "/w/x")
        + &assistant(&format!("{{\"type\":\"text\",\"text\":\"with {key} as the key\"}}"));
    put(home.path(), "a.jsonl", &text, 0);
    let works = stand_in(home.path(), "works", "cat > /dev/null; sleep 0.3; echo '[]'");
    let fails = stand_in(home.path(), "fails", "cat > /dev/null; echo broken >&2; exit 3");

    let mut v = Viewer::with(home.path(), 140, 30, &[("COMMONTRACES_GITLEAKS", &works)]);
    v.has(key);
    v.keys("c");
    let s = v.has("cleaning this session");
    assert!(!s.contains(key) && s.contains("raw, on this Mac") | s.contains("raw, on this machine"), "{s}");
    let s = v.has("list raw, session cleaned");
    assert!(s.contains("2 values taken out, names not looked for") && s.contains("[EMAIL_1]"), "{s}");
    assert!(!s.contains(key) && !s.contains("may still have"), "{s}");
    v.keys("\r/as the KEY\r");
    v.has("It isn't in this session.");
    v.keys("/as the key\r");
    v.has("1 of 1 ");
    // what is written now isn't in it
    append(home.path(), "a.jsonl", &user("something new", "/w/x"));
    v.keys("\x1bc");
    let s = v.has("something new");
    assert!(s.contains(key) && !s.contains("session cleaned"), "{s}");
    v.keys("qq");
    v.ends();

    // with the privacy model there, names go too
    let model = home.path().join(".cache/commontraces-ct/model-env");
    std::fs::create_dir_all(model.join("bin")).unwrap();
    std::fs::write(model.join("kinds"), "onnx").unwrap();
    let tag = "{\"field\": 0, \"start\": 0, \"end\": 5, \"label\": \"PERSON\", \"score\": 0.9}";
    for (does, says) in [
        (
            format!("cat > /dev/null; echo '@progress 1 2' >&2; sleep 0.3; echo '[{tag}]'"),
            "3 values taken out, names too",
        ),
        ("cat > /dev/null; echo broken >&2; exit 1".into(), "names may still be in it: the model stopped"),
    ] {
        let made = stand_in(home.path(), "python", &does);
        std::fs::rename(made, model.join("bin/python")).unwrap();
        let mut v = Viewer::with(home.path(), 140, 30, &[("COMMONTRACES_GITLEAKS", &works)]);
        v.has(key);
        v.keys("c");
        let s = v.has(says);
        assert_eq!(s.contains("[PERSON_1] to [EMAIL_1]"), says.contains("too"), "{s}");
        v.keys("qq");
        v.ends();
    }
    std::fs::remove_dir_all(model).unwrap();

    let mut v = Viewer::with(home.path(), 90, 24, &[("COMMONTRACES_GITLEAKS", &fails)]);
    v.has("live");
    v.keys("c");
    v.has("Open a session first.");
    v.keys("\r");
    v.has(key);
    v.keys("c");
    let s = v.has("It can't be shown cleaned: gitleaks stopped with an error: broken.");
    assert!(!s.contains(key) && !s.contains("EMAIL") && !s.contains("cleaned, on"), "{s}");
    v.keys("c");
    v.has(key);
    v.keys("qq");
    v.ends();

    let mut v = Viewer::with(home.path(), 90, 24, &[("COMMONTRACES_GITLEAKS", "off")]);
    v.has("live");
    v.keys("\rc");
    let s = v.has("gitleaks is turned off");
    assert!(s.contains("cleaned, on this") && !s.contains(key), "{s}");
    v.keys("qq");
    v.ends();
}

/// The list can be narrowed to the sessions that have some words in them, and goes on being right.
#[test]
fn looking_in_every_session() {
    let home = tempfile::tempdir().unwrap();
    for i in 0..60 {
        let more = if i % 20 == 7 { "the Marmot sleeps" } else { "nothing much" };
        let text =
            user(&format!("session {i:02}"), "/w/x") + &user(more, "/w/x") + &user(&"and on ".repeat(200), "/w/x");
        put(home.path(), &format!("s{i:02}.jsonl"), &text, 100 + i);
    }
    let mut v = Viewer::start(home.path(), 140, 30);
    v.has(" 60 sessions   live");
    v.keys("smarmot sl");
    v.has("look in all sessions for: marmot sl_");
    v.keys("\r");
    v.has("said: marmot sl   in 3   106k searched");
    v.until("the titles", |s| ["session 07", "session 27", "session 47"].iter().all(|n| s.contains(n)));
    let s = v.until("the place in it", |s| s.contains("session 07") && s.contains("the Marmot sleeps"));
    assert!(s.contains("session 27") && s.contains("session 47") && !s.contains("session 08"), "{s}");
    // one more says it now
    append(home.path(), "s30.jsonl", &user("a marmot slept", "/w/x"));
    v.has("session 30");
    v.keys("g\r"); // what was picked stays picked until then
    v.has("a marmot slept");
    v.has("1 of 1 ");
    v.keys("q/27");
    v.until("both ways", |s| s.contains("session 27") && !s.contains("session 47"));
    v.keys("\r\x1b");
    let s = v.until("only the filter", |s| !s.contains("said:"));
    assert!(s.contains("filter: 27"), "{s}");
    v.keys("\x1b");
    v.until("all again", |s| s.contains("session 08") && s.contains("session 09"));
    v.keys("sno such words\r");
    v.has("No session that fits has these words in it.");
    v.keys("q");
    v.ends();
}

/// A bug in ct costs the session it shows in: the list, the other sessions and the terminal stay as they are.
#[cfg(debug_assertions)]
#[test]
fn a_bug_costs_one_session() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    for (i, name) in ["one", "buggy", "two"].into_iter().enumerate() {
        put(home, &format!("{name}.jsonl"), &user(&format!("said in {name}"), "/w/x").repeat(3), 60 * (i as u64 + 1));
    }
    let bug = "ct has a bug at guard.rs:";
    for (columns, place) in [(80, "open"), (80, "draw"), (160, "open"), (160, "draw")] {
        let mut v = Viewer::with(home, columns, 24, &[("CT_TEST_BUG", place)]);
        v.has("said in buggy");
        v.keys("j\r");
        v.has(bug);
        // the next one is as always
        v.keys("qj\r");
        let s = v.until(place, |s| !s.contains(bug) && s.contains("you  1 Dec") && s.contains("said in two"));
        assert!(!s.contains("quotes what"), "{s}");
        v.keys(if columns == 80 { "qq" } else { "\u{3}" });
        v.ends();
    }
    // looking in every session: the others are still looked in
    let mut v = Viewer::with(home, 80, 24, &[("CT_TEST_BUG", "find")]);
    v.has("said in buggy");
    v.keys("ssaid in\r");
    v.until("the two others", |s| {
        s.contains("said in one") && s.contains("said in two") && !s.contains("said in buggy")
    });
    v.keys("\u{3}");
    v.ends();
    // a title that can't be read says so, and is read at the next start
    std::fs::remove_dir_all(home.join(".cache")).unwrap();
    let mut v = Viewer::with(home, 80, 24, &[("CT_TEST_BUG", "label")]);
    let s = v.has(bug);
    assert!(!s.contains("said in buggy"), "{s}");
    v.has("said in two");
    v.keys("q");
    v.ends();
    let mut v = Viewer::start(home, 80, 24);
    v.has("said in buggy");
    v.keys("q");
    v.ends();
}
