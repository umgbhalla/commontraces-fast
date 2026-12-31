//! A session read row by row, with only the ends of its long texts kept, against the same session read whole.

use std::path::Path;

use ct_core::convert::detect_and_convert;
use ct_core::json::{Style, Value, dumps, loads};
use ct_core::slim::Slim;
use ct_core::{pictures, trace, unicode};

const ID: &str = "00000000000000aa";

/// The same row with something long in the middle of each text of several words.
fn longer(v: &mut Value, n: &mut usize) {
    match v {
        Value::Str(s) if s.len() > 12 => {
            let half = s.len() / 2;
            if let Some((i, _)) = s.match_indices(' ').find(|(i, _)| *i >= half) {
                *n += 1;
                let more =
                    format!(" a \"long\" one\n\t{{\\}} {n} é中\u{1}\u{7f}😀 {}", "and so on ".repeat(30 + *n % 7));
                s.insert_str(i, &more);
            }
        }
        Value::List(l) => l.iter_mut().for_each(|v| longer(v, n)),
        Value::Dict(d) => d.values_mut().for_each(|v| longer(v, n)),
        _ => {}
    }
}

fn what(s: &ct_core::convert::Session, long: usize) -> String {
    let roles: Vec<String> = s.msgs.iter().map(|m| format!("{:?}", m.get("role"))).collect();
    let first = unicode::head(trace::first_said(&s.msgs), 100);
    let (turns, images) = (trace::turns(&s.msgs), pictures::attachments(&s.msgs).count());
    format!("{:?} {:?} {long} {turns} {images} {first:?} {roles:?}", s.harness, s.model)
}

#[test]
fn row_by_row_is_the_same() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let (mut same, mut cut) = (0, 0);
    for name in ["by_hand.jsonl", "generated.jsonl", "python_tests.jsonl"] {
        for case in std::fs::read_to_string(dir.join(name)).unwrap().lines() {
            let case = loads(case).unwrap();
            let raw = case.at("args").as_list().and_then(|a| a.first()).and_then(Value::as_str).unwrap_or_default();
            if !matches!(case.at("op").as_str(), Some("session" | "convert" | "drop_pictures")) {
                continue;
            }
            let Ok(Some(mut rows)) = ct_core::convert::lines(raw, true) else { continue };
            for lengthen in [false, true] {
                if lengthen {
                    rows.iter_mut().for_each(|r| longer(r, &mut cut));
                }
                let raw: Vec<String> = rows.iter().map(|r| dumps(r, Style::PLAIN)).collect();
                let mut slim = Slim::new(256);
                assert!(raw.iter().all(|l| slim.line(l)));
                let Some((slim, long)) = slim.finish(ID) else { continue };
                let whole = detect_and_convert(&raw.join("\n"), true).unwrap();
                let bare = pictures::without_pictures(&whole.msgs);
                let all = unicode::len(&trace::to_sts(&whole.harness, &whole.model, &bare, "", ID));
                assert_eq!(what(&slim, long), what(&whole, all), "{}", raw.join("\n"));
                same += 1;
            }
        }
    }
    assert!(same > 200 && cut > 200, "{same} compared, {cut} texts made longer");
}

/// A last line that was cut off is left out, and any other that isn't JSON makes it no session in rows.
#[test]
fn lines_that_are_not_json() {
    let row = r#"{"role": "user", "content": "hello there"}"#;
    let read = |all: &[&str]| {
        let mut s = Slim::new(256);
        all.iter().all(|l| s.line(l)).then(|| s.finish(ID).map(|s| s.0.msgs.len())).flatten()
    };
    assert_eq!(read(&[row, "", row, " \n"]), Some(2));
    assert_eq!(read(&[row, "{\"role\": \"us", "\n"]), Some(1));
    assert_eq!(read(&[row, "{\"role\": \"us", row]), None);
    assert_eq!(read(&["[", row]), None);
    assert_eq!(read(&[]), None);
}
