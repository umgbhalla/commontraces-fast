//! A page of made-up steps with their colours, to look at: steps [WIDTH] [open] [dark|light]. And how long they take
//! to draw: steps time.

#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use ct_cli::ui::render::{Look, apart, code, step};
use ct_cli::viewer::text::Colours;
use ct_trace::{Body, FileChange, Status, Step, What, Who, text};

#[path = "../tests/steps/mod.rs"]
mod steps;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |s: &str| args.iter().any(|a| a == s);
    let width = args.iter().find_map(|a| a.parse().ok()).unwrap_or(80);
    let look = Look { width, open: has("open"), folder: steps::FOLDER, home: "/home/mia", now: 1090.0 };
    if has("time") {
        return time(look);
    }
    let vars: Vec<(String, String)> = std::env::vars().collect();
    let mut colours = Colours::of(|n| vars.iter().find(|v| v.0 == n).map(|v| &*v.1));
    if has("dark") || has("light") {
        colours.dark = Some(has("dark"));
    }
    let all = steps::session();
    all.iter().for_each(|s| drop(step(s, &look)));
    code::wait(Duration::from_secs(20));
    let drawn: Vec<(&Step, Vec<_>)> = all.iter().map(|s| (s, step(s, &look))).collect();
    for (i, (s, lines)) in drawn.iter().enumerate() {
        if i > 0 && apart(drawn[i - 1].0, drawn[i - 1].1.len() > 1, s, lines.len() > 1) {
            println!();
        }
        for l in lines {
            println!("{}", l.text.line(0, colours));
        }
    }
}

fn time(look: Look) {
    let many = |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
    let all = |s: String| Body { head: s, ..Body::default() };
    let ran = |output| What::Ran {
        command: "cargo test".into(),
        folder: String::new(),
        about: String::new(),
        exit: Some(1),
        output,
        errors: Body::default(),
        background: false,
    };
    let log = |n| many(n, &|i| format!("\x1b[32mtest\x1b[0m part {i} of this log ... ok and some more words\n"));
    let diff =
        format!("@@ -1 +1 @@\n{}", many(3000, &|i| format!("-    let a{i} = one({i});\n+    let a{i} = two({i});\n")));
    let hunks = text::hunks(&diff);
    let edited = What::Edited {
        files: vec![FileChange { path: "a.rs".into(), added: 3000, removed: 3000, hunks, ..FileChange::default() }],
        said: Body::default(),
    };
    let words = "Some words with **bold** and `code` and [a link](https://example.org) in a row of them. ";
    let prose =
        many(1500, &|i| format!("{words}{words}\n\n- one {i}\n- two\n\n| a | b |\n|--|--|\n| {i} | {words} |\n\n"));
    let json =
        format!("[{}{{}}]", many(4000, &|i| format!("{{\"id\": {i}, \"name\": \"part {i}\", \"tags\": [1, 2]}},")));
    let tool =
        What::Tool { server: "a".into(), name: "b".into(), input: "{}".into(), output: all(json), pictures: vec![] };
    let read = What::Read {
        paths: vec!["a.rs".into()],
        lines: None,
        text: all(many(3000, &|i| format!("    let a{i} = one({i}, \"two\"); // three\n"))),
        pictures: vec![],
    };
    let said = |s| What::Said { who: Who::Agent, text: all(s), pictures: vec![] };
    let took = |what: &What, name: &str| {
        let s = Step { status: Status::Unknown, ..steps::of(what.clone()) };
        for open in [false, true] {
            let look = Look { open, ..look };
            let first = Instant::now();
            let n = step(&s, &look).len();
            let first = first.elapsed();
            code::wait(Duration::from_secs(20));
            let mut each: Vec<Duration> = (0..15)
                .map(|_| {
                    let t = Instant::now();
                    drop(step(&s, &look));
                    t.elapsed()
                })
                .collect();
            each.sort();
            println!(
                "{name:<24} {:<7} {n:>5} lines   first {first:>10.1?}   then {:>10.1?}",
                if open { "open" } else { "closed" },
                each[7]
            );
        }
    };
    for (kind, list) in steps::all() {
        took(&list[0].what, kind);
    }
    took(&ran(all(log(200))), "a log of 200 lines");
    took(&ran(all(log(40_000))), "a log of 40,000 lines");
    took(&ran(all("x".repeat(3_000_000))), "a line of 3 MB");
    took(&edited, "a diff of 6,000 lines");
    took(&read, "a file of 3,000 lines");
    took(&said(prose), "markdown of 400 KB");
    took(&tool, "JSON of 200 KB");
}
