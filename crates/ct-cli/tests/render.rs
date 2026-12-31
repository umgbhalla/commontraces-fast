//! What each kind of step looks like. CT_SNAPSHOTS=write writes the snapshots.

#![allow(clippy::unwrap_used)]

use std::fmt::Write;
use std::path::Path;

use ct_cli::ui::render::{Line, Look, step, turn_line};
use ct_trace::{Body, FileChange, Hunk, Status, Step, Turn, What, Who};
use unicode_width::UnicodeWidthStr;

mod steps;

fn draw(s: &Step, width: usize, open: bool) -> Vec<Line> {
    step(s, &Look { width, open, folder: steps::FOLDER, home: "/home/mia", now: 1090.0 })
}

fn plain(lines: &[Line]) -> String {
    lines.iter().fold(String::new(), |all, l| all + l.text.as_str().trim_end() + "\n")
}

#[test]
fn each_kind_as_it_was() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/steps");
    let write = std::env::var("CT_SNAPSHOTS").is_ok_and(|v| v == "write");
    std::fs::create_dir_all(&folder).unwrap();
    for (kind, all) in steps::all() {
        let widths: &[usize] =
            if matches!(kind, "agent-said" | "ran" | "edited" | "agent") { &[80, 60, 120] } else { &[80] };
        let mut page = String::new();
        for width in widths {
            for open in [false, true] {
                let _ = writeln!(page, "======== {width} columns, {}", if open { "open" } else { "closed" });
                for s in &all {
                    let _ = writeln!(page, "{}", plain(&draw(s, *width, open)));
                }
            }
        }
        let path = folder.join(format!("{kind}.txt"));
        if write {
            std::fs::write(&path, page).unwrap();
        } else {
            let was = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(was == page, "{kind} looks different. CT_SNAPSHOTS=write writes it anew:\n{page}");
        }
    }
}

#[test]
fn never_wider_than_asked_and_never_empty() {
    for (kind, all) in steps::all() {
        for s in &all {
            for width in [0, 1, 7, 23, 40, 60, 80, 120, 200] {
                for open in [false, true] {
                    let lines = draw(s, width, open);
                    assert!(!lines.is_empty(), "{kind}");
                    for l in lines {
                        assert!(l.text.as_str().width() <= width, "{kind} at {width}: {:?}", l.text.as_str());
                    }
                }
            }
        }
    }
}

#[test]
fn hostile_and_huge_texts_cost_only_themselves() {
    let bad = "\x1b[2J\x1b]0;x\x07\u{202e}a\tb\r\x08| a |\n|--|\n| \u{1F469}\u{200D}\u{1F467} |\n```rs\n> - 1. #\n\0";
    let b = || Body::from(bad);
    let ran = |output: Body| What::Ran {
        command: bad.into(),
        folder: bad.into(),
        about: bad.into(),
        exit: Some(-9),
        output,
        errors: b(),
        background: true,
    };
    let hunk = Hunk { old: Some(usize::MAX - 1), new: None, lines: vec![('-', bad.into()), ('+', bad.into())] };
    let whats = [
        ran(b()),
        ran(Body { head: "x\n".repeat(100_000), ..Body::default() }),
        ran(Body { head: "é".repeat(500_000), ..Body::default() }),
        What::Said { who: Who::Agent, text: b(), pictures: vec![] },
        What::Said { who: Who::Agent, text: Body { head: "- a\n".repeat(50_000), ..b() }, pictures: vec![] },
        What::Said { who: Who::Person, text: b(), pictures: vec![] },
        What::Edited {
            files: vec![FileChange { path: bad.into(), hunks: vec![hunk], ..FileChange::default() }],
            said: b(),
        },
        What::Tool { server: bad.into(), name: bad.into(), input: b(), output: b(), pictures: vec![] },
        What::Context { kind: bad.into(), text: b() },
    ];
    for what in whats {
        for open in [false, true] {
            let lines = draw(&steps::of(what.clone()), 60, open);
            assert!(lines.len() <= 3010, "{}", lines.len());
            assert!(lines.iter().all(|l| !l.text.as_str().contains(char::is_control)));
        }
    }
}

#[test]
fn a_turn_on_one_line() {
    let look = Look { width: 30, open: false, folder: "", home: "", now: 1090.0 };
    let turn = |asked: &str, status, took| Turn {
        asked: asked.into(),
        status,
        took,
        started: Some(1000.0),
        ..Turn::default()
    };
    let say = |t: &Turn| turn_line(t, 3, &look).text.as_str().to_owned();
    assert_eq!(say(&turn("fix the gate", Status::Done, Some(720.0))), "  3 fix the gate       12m 00s");
    assert_eq!(say(&turn("fix the gate, please, today", Status::Failed, None)), "  3 fix the gate, please, … ✗ ");
    assert_eq!(say(&turn("", Status::Running, None)), "  3 (nobody asked)    ▸ 1m 30s");
}
