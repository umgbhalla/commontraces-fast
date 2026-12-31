//! The reader's row parsers against the converters: what a converter finds in an undamaged session has to be in
//! the rows' events, and a row that is cut anywhere shows the start of what it says.

#![allow(clippy::unwrap_used)] // clippy.toml allows it in tests, but not in what they call

use std::path::Path;
use std::process::Command;

use ct_cli::sqlite::{self, Harness};
use ct_core::convert::{self, IMG, Msg, content, field, msg};
use ct_core::json::{self, Style, Value, dumps};
use ct_core::unicode::is_space;
use ct_core::view::{Event, Format, Kind, main_argument, unix_time};

const WHOLE: usize = 1 << 30;

/// Text as the two are compared: without space, marks for pictures, and the ways to write the same JSON.
fn plain(s: &str) -> String {
    let mut s: String = s.chars().map(|c| if c as u32 >= 0x10_D800 { '\u{FFFD}' } else { c }).collect();
    for words in [
        IMG,
        "[image]",
        "[reasoning]",
        "The conversation history before this point was compacted into the following summary:",
        "The following is a summary of a branch that this conversation came back from:",
    ] {
        s = s.replace(words, "");
    }
    if let Some(v) = json::loads(s.trim()).ok().filter(|v| v.as_dict().is_some() || v.as_list().is_some()) {
        s = dumps(&v, Style::PLAIN);
    }
    let s = s.to_lowercase().replace("infinity", "inf").replace("<summary>", "").replace("</summary>", "");
    // the shared format numbers its pictures, and the converters say when a tool failed
    let marks = regex::Regex::new(r"\[image \d+\]|error: ?").unwrap();
    marks.replace_all(&s, "").replace(IMG, "").chars().filter(|c| !is_space(*c)).collect()
}

/// The same for what a tool was given or gave back, with the ways to write nothing.
fn exchanged(s: &str) -> String {
    Some(plain(s)).filter(|s| !["{}", "null", "[completed]"].contains(&&**s)).unwrap_or_default()
}

/// Each kind of thing said, one after the other.
#[derive(Debug, Default, PartialEq)]
struct Spoken {
    user: String,
    assistant: String,
    system: String,
    thinking: String,
    results: String,
    calls: Vec<[String; 3]>,
}

fn of_messages(msgs: &[Msg]) -> Spoken {
    let mut out = Spoken::default();
    for m in msgs {
        let said = plain(content(m));
        match field(m, "role").as_str().unwrap() {
            "user" => out.user += &said,
            "assistant" => out.assistant += &said,
            "system" => out.system += &said,
            // what the converters write for a tool that gave nothing back, or hasn't yet
            _ if matches!(content(m), "[no result]" | "[running]") => {}
            _ => out.results += &(plain(&field(m, "toolCallId").py_str().replace("None", "")) + &exchanged(content(m))),
        }
        // Gemini's thoughts, of which the converter writes one with nothing in it as None
        let think = plain(field(m, "reasoningContent").as_str().unwrap_or(""));
        out.thinking += &think.replace(":none", ":").replace(":3", ":");
        for c in field(m, "toolCalls").as_list().unwrap_or_default() {
            let f = c.at("function");
            let name = |v: &Value| v.as_str().unwrap_or("").to_owned();
            out.calls.push([name(c.at("id")), name(f.at("name")), exchanged(&name(f.at("arguments")))]);
        }
    }
    out
}

fn of_events(events: &[(Format, Event)]) -> Spoken {
    let mut out = Spoken::default();
    for (format, e) in events {
        let developer = *format == Format::OpenAi && e.kind == Kind::System && e.aside;
        if e.aside && !developer {
            continue;
        }
        // user turns are kept without what the harness put in them
        let cleaned = || plain(content(&msg("user", &e.text, vec![])));
        match e.kind {
            Kind::User | Kind::Summary => out.user += &cleaned(),
            Kind::System if developer => out.user += &cleaned(),
            Kind::System => out.system += &cleaned(),
            Kind::Assistant => out.assistant += &plain(&e.text),
            Kind::Thinking => out.thinking += &plain(&e.text).replace(":none", ":").replace(":3", ":"),
            Kind::Result if matches!(&*e.text, "[no result]" | "[running]") => {}
            Kind::Result => out.results += &(plain(&e.call) + &exchanged(&e.text)),
            Kind::Call => out.calls.push([e.call.clone(), e.tool.clone(), exchanged(&e.text)]),
        }
    }
    out
}

/// A session's rows: their layout, and each one's text.
fn rows(raw: &str) -> Option<(Format, Vec<&str>)> {
    let lines: Vec<&str> = raw.lines().filter(|l| !l.is_empty()).collect();
    if let Some(f) = lines.iter().filter_map(|l| Format::of_line(l.as_bytes())).min() {
        return Some((f, lines));
    }
    let (f, places) = Format::of_document(raw.as_bytes())?;
    Some((f, places.into_iter().map(|p| &raw[p]).collect()))
}

/// The rows pi goes on from: see convert::pi_branch.
fn on_branch<'a>(rows: &[&'a str]) -> Vec<&'a str> {
    let read: Vec<Value> = rows.iter().map(|r| json::loads(r).unwrap()).collect();
    let mut at = read.iter().rposition(|r| !r.at("type").is("session"));
    if read.iter().any(|r| !r.at("type").is("session") && r.at("id").as_str().is_none()) {
        return rows.to_vec();
    }
    let mut on = Vec::new();
    while let Some(i) = at.filter(|i| !on.contains(i)) {
        on.push(i);
        let parent = read[i].at("parentId").as_str();
        at = parent.and_then(|p| read.iter().rposition(|r| r.at("id").is(p) && !r.at("type").is("session")));
    }
    on.sort_unstable();
    on.into_iter().map(|i| rows[i]).collect()
}

/// A row that stops early, and text that is limited, show the start of what is there.
fn check_cuts(format: Format, role: &str, row: &[u8], whole: &[Event]) {
    for most in [0, 1, 7, 60] {
        let some = format.events(row, role, most);
        for e in &some {
            assert!(e.text.len() <= most.max(300), "{e:?}");
        }
        for (e, all) in some.iter().zip(whole).filter(|_| some.len() == whole.len()) {
            assert!(all.text.starts_with(&e.text), "{e:?}\n{all:?}");
            assert_eq!((e.kind, &e.call, &e.tool, e.time), (all.kind, &all.call, &all.tool, all.time));
            assert!(e.cut || e.text == all.text, "{e:?}\n{all:?}");
        }
    }
    let step = (row.len() / 25).max(1);
    for n in (0..row.len()).step_by(step) {
        for e in format.events(&row[..n], role, WHOLE) {
            assert!(e.text.len() <= row.len() + 40);
        }
        let _ = Format::of_line(&row[..n]);
    }
}

fn python(script: &str, args: &[&str], home: &Path) -> String {
    let var = std::env::var("CT_PYTHON").unwrap_or_else(|_| "python3".into());
    let mut python = Command::new(var);
    python.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join(script)).args(args).env_clear();
    python.env("PATH", std::env::var_os("PATH").unwrap()).env("HOME", home);
    let out = python.output().expect("python3 makes up the sessions; set CT_NO_PYTHON=1 to go without");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn seed() -> String {
    std::env::var("CT_SEED").unwrap_or_else(|_| "20261231".into())
}

#[test]
fn rows_say_what_the_converters_find() {
    if std::env::var_os("CT_NO_PYTHON").is_some() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let count: usize = std::env::var("CT_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(150);
    let (mut n, mut seen) = (0, std::collections::BTreeSet::new());
    for line in python("ops.py", &["sessions", &seed(), &count.to_string()], dir.path()).lines() {
        let raw = json::loads(line).unwrap();
        let raw = raw.as_str().unwrap();
        // cut-off files and broken escapes are for the converters; a change to earlier rows is for the reader
        let Ok(session) = convert::detect(raw) else { continue };
        let torn = |l: &str| !l.is_empty() && json::loads(l).is_err();
        // blocks of a kind no agent writes
        let odd =
            [r#""content": {"#, r#""content": 3"#, r#""hex": "zz""#, r#""hex": "895""#].iter().any(|s| raw.contains(s));
        if odd || raw.contains("$patch") || (json::loads(raw).is_err() && raw.lines().any(torn)) {
            continue;
        }
        let Some((format, mut all)) = rows(raw) else {
            assert!(session.msgs.is_empty(), "{raw}");
            continue;
        };
        seen.insert(format);
        if format == Format::Pi {
            all = on_branch(&all);
        }
        let mut events = Vec::new();
        for row in all {
            let said = format.events(row.as_bytes(), "", WHOLE);
            check_cuts(format, "", row.as_bytes(), &said);
            assert!(said.iter().all(|e| !e.cut), "{row}");
            events.extend(said.into_iter().map(|e| (format, e)));
        }
        let (ours, mut theirs) = (of_events(&events), of_messages(&session.msgs));
        if format == Format::Continue {
            // the converter leaves out thinking that no answer came after
            assert!(ours.thinking.len() >= theirs.thinking.len());
            theirs.thinking.clone_from(&ours.thinking);
        }
        assert_eq!(ours, theirs, "{format:?} {raw}");
        n += 1;
    }
    assert!(n > count / 2 && seen.len() == 9, "{n} sessions, {seen:?}");
}

#[test]
fn database_rows_say_what_the_readers_find() {
    if std::env::var_os("CT_NO_PYTHON").is_some() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    python("machine.py", &[&seed(), "12", "clean"], dir.path());
    let mut seen = std::collections::BTreeMap::new();
    let (mut pages, mut swept) = (0, 0);
    let mut folders = vec![dir.path().to_owned()];
    while let Some(folder) = folders.pop() {
        for e in std::fs::read_dir(folder).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                folders.push(path);
                continue;
            }
            let Some(harness) = Harness::of(&path) else { continue };
            let mut one_by_one = vec![];
            for s in harness.sessions(&path, true).unwrap() {
                harness.rows(&path, &s.id, |r| one_by_one.push((s.id.clone(), r))).unwrap();
                let (msgs, _) = harness.read(&path, &s.id).unwrap();
                let mut events = Vec::new();
                let mut add = |r: sqlite::DbRow| {
                    let said = r.format.events(&r.data, &r.role, WHOLE);
                    check_cuts(r.format, &r.role, &r.data, &said);
                    events.extend(said.into_iter().map(|e| (r.format, e)));
                };
                harness.rows(&path, &s.id, &mut add).unwrap();
                // read by their keys, the rows are the same
                if let Some(p) = sqlite::Paged::open(harness, &path, &s.id).unwrap() {
                    let mut whole = vec![];
                    harness.rows(&path, &s.id, |r| whole.push(r)).unwrap();
                    let paged: Vec<_> = (0..p.keys.len()).filter_map(|n| p.get(n).unwrap()).collect();
                    assert_eq!(paged, whole, "{} {}", path.display(), s.id);
                    pages += usize::from(!whole.is_empty());
                }
                let (ours, theirs) = (of_events(&events), of_messages(&msgs));
                assert_eq!(ours, theirs, "{} {}", path.display(), s.id);
                *seen.entry(harness.name()).or_insert(0) += 1;
            }
            // looked through all together, they are the same too
            let mut together = vec![];
            for part in 0..5 {
                let mut give = |id, row| together.push((id, row));
                if !harness.sweep(&path, (part, 5), &|_| true, &|| false, &mut give).unwrap() {
                    break;
                }
            }
            if matches!(harness, Harness::OpenCode | Harness::Goose) {
                let listed: std::collections::HashSet<_> = one_by_one.iter().map(|r| r.0.clone()).collect();
                together.retain(|r| listed.contains(&r.0));
                for all in [&mut together, &mut one_by_one] {
                    all.sort_by(|a, b| (&a.0, &a.1.role, &a.1.data).cmp(&(&b.0, &b.1.role, &b.1.data)));
                    all.dedup();
                }
                assert_eq!(together, one_by_one, "{}", path.display());
                swept += one_by_one.len();
            }
        }
    }
    assert!(pages > 15 && swept > 100, "{pages} {swept}");
    assert!(seen.len() == 5 && seen.values().all(|n| *n > 5), "{seen:?}");
}

#[test]
fn details() {
    let events = |f: Format, row: &str| f.events(row.as_bytes(), "", 100);
    let e = events(
        Format::ClaudeCode,
        r#"{"type":"user","timestamp":"2026-12-31T10:00:00.500Z","message":{"role":"user","content":[
            {"type":"tool_result","tool_use_id":"t1","is_error":true,"content":[{"type":"text","text":"no"},
             {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAABBBB"}}]},
            {"type":"text","text":"go on"}]}}"#,
    );
    assert_eq!((e[0].kind, &*e[0].call, e[0].failed, &*e[0].text), (Kind::Result, "t1", true, "no"));
    assert_eq!((&*e[0].pictures[0].kind, e[0].pictures[0].bytes), ("image/png", Some(6)));
    assert_eq!((e[1].kind, &*e[1].text, e[1].time), (Kind::User, "go on", Some(1_798_711_200.5)));

    let e = events(
        Format::Codex,
        r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":"x"}}"#,
    );
    assert!(e[0].aside && e[0].kind == Kind::System);
    let e = events(Format::ClaudeCode, r#"{"type":"user","isCompactSummary":true,"message":{"content":"so far"}}"#);
    assert_eq!(e[0].kind, Kind::Summary);
    let e = events(
        Format::Pi,
        r#"{"type":"message","id":"b","parentId":"a","message":{"role":"toolResult","toolCallId":"c","isError":true,"content":[]}}"#,
    );
    assert_eq!((&*e[0].id, &*e[0].parent, e[0].failed), ("b", "a", true));
    let e = events(Format::OpenAi, r#"{"role":"user","content":"a\ud83d\ude00\ud83d \u00e9\q"}"#);
    assert_eq!(e[0].text, "a\u{1F600}\u{FFFD} \u{e9}q");

    // a torn character, and rows that aren't JSON
    let row = "{\"role\":\"user\",\"content\":\"caf\u{e9}".as_bytes();
    let e = Format::OpenAi.events(&row[..row.len() - 1], "", 100);
    assert_eq!((&*e[0].text, e[0].cut), ("caf", true));
    for row in [
        "",
        " ",
        "{",
        "[",
        "nope",
        "{\"a\"",
        "{\"a\":",
        "{:}",
        "{\"type\":}",
        "}{",
        "[[[[",
        "\u{0}",
        "{\"message\":{\"content\":[,]}}",
    ] {
        for f in [Format::ClaudeCode, Format::Codex, Format::Pi, Format::Goose, Format::CursorBubble, Format::Gemini] {
            assert!(events(f, row).is_empty(), "{row}");
        }
    }

    assert_eq!(main_argument(r#"{"description":"List","command":"ls\n-l"}"#), "ls -l");
    assert_eq!(main_argument(r#"{"command":["bash","-lc","cargo test"]}"#), "cargo test");
    assert_eq!(main_argument(r#"{"command":["ls","-l"]}"#), "ls -l");
    assert_eq!(main_argument(r#"{"other":[1,2]}"#), "1 2".replace("1 2", " "));
    assert_eq!(main_argument("*** Begin Patch\n*** Update"), "*** Begin Patch *** Update");

    assert_eq!(unix_time("1970-01-01"), Some(0.0));
    assert_eq!(unix_time("2024-02-29T23:59:59+05:30"), Some(1_709_231_399.0));
    assert_eq!(unix_time("2026-12-19 10:00"), Some(1_797_674_400.0));
    for bad in ["", "soon", "2026-02-29", "2026-13-01", "2026-12-19T25:00", "2026-12-19T10:00:00 x"] {
        assert_eq!(unix_time(bad), None, "{bad}");
    }
}
