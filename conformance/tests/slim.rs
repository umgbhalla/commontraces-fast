//! A session read row by row, with only the ends of its long texts kept, against the same session read whole.

use std::path::Path;

use ct_core::convert::detect_and_convert;
use ct_core::json::{Style, Value, dumps, loads};
use ct_core::slim::Slim;
use ct_core::{pictures, trace, unicode};

const ID: &str = "00000000000000aa";
const ROUNDS: usize = 8;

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
    let first = unicode::one_line(trace::first_said(&s.msgs));
    let first = unicode::head(unicode::strip(&first), 100);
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
                let Ok(Some((slim, long))) = slim.finish(ID) else { continue };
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

/// Numbers that are the same every time.
struct Dice(u64);
impl Dice {
    fn below(&mut self, most: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % most
    }

    fn any_char(&mut self) -> char {
        let (from, to) = [
            (0, 0x80),
            (0x80, 0x800),
            (0x800, 0x1_0000),
            (0xE000, 0xF000), // these start with the byte that a picture's mark starts with
            (0x1_0000, 0x11_0000),
            (0x10_FF00, 0x11_0000),
        ][self.below(6)];
        char::from_u32((from + self.below(to - from)) as u32).unwrap_or('\u{FFFD}')
    }

    /// Something that a reader or a converter could take for something else.
    fn text(&mut self) -> String {
        let mut out = String::new();
        for _ in 0..self.below(14) {
            match self.below(12) {
                0 => out.push('\u{E000}'),
                1 => out.push('\u{10FFFD}'),
                2 => out += &format!("\u{10FFFD}{:016x}:9:9\"\u{10FFFD}", self.below(1 << 30)),
                3 => out += &format!("\u{10FFFD}{:016x}\"\u{10FFFD}", self.below(1 << 30)),
                4 => out += &["\"", "\\", "\n", " ", "\u{1}", "\u{2028}"][self.below(6)].repeat(self.below(900)),
                5 | 6 => {
                    let name = ["system-reminder", "environment_context", "user_query", "summary", "b"][self.below(5)];
                    out += &format!("<{}{name}{}", ["", "/"][self.below(2)], [">", ">", ""][self.below(3)]);
                }
                7 => out += &format!("[image {}]", self.below(4)),
                8 => out += &self.any_char().to_string().repeat(self.below(900)),
                _ => (0..self.below(900)).for_each(|_| out.push(self.any_char())),
            }
        }
        out
    }

    /// The same row with such texts in place of what was said in it, or in the middle of it.
    fn change(&mut self, v: &mut Value, key: &str) {
        match v {
            Value::Str(s) if ["text", "content", "thinking", "output", "input_text", "message"].contains(&key) => {
                let middle = s.char_indices().nth(s.chars().count() / 2).map_or(0, |(i, _)| i);
                match self.below(4) {
                    0 => {}
                    1 => s.insert_str(middle, &self.text()),
                    _ => *s = self.text(),
                }
            }
            Value::List(l) => l.iter_mut().for_each(|v| self.change(v, key)),
            Value::Dict(d) => d.iter_mut().for_each(|(k, v)| self.change(v, k)),
            _ => {}
        }
    }
}

#[test]
fn any_text_is_the_same() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures");
    let (mut dice, mut same, mut refused) = (Dice(5), std::collections::BTreeMap::new(), 0);
    for name in ["by_hand.jsonl", "generated.jsonl", "python_tests.jsonl"] {
        for case in std::fs::read_to_string(dir.join(name)).unwrap().lines() {
            let case = loads(case).unwrap();
            let raw = case.at("args").as_list().and_then(|a| a.first()).and_then(Value::as_str).unwrap_or_default();
            if !matches!(case.at("op").as_str(), Some("session" | "convert" | "drop_pictures")) {
                continue;
            }
            let Ok(Some(rows)) = ct_core::convert::lines(raw, true) else { continue };
            for _ in 0..ROUNDS {
                let mut rows = rows.clone();
                rows.iter_mut().for_each(|r| dice.change(r, ""));
                let raw: Vec<String> = rows.iter().map(|r| dumps(r, Style::PLAIN)).collect();
                let mut slim = Slim::new(1024);
                assert!(raw.iter().all(|l| slim.line(l)));
                let whole = detect_and_convert(&raw.join("\n"), true);
                let (slim, long) = match slim.finish(ID) {
                    Ok(Some(found)) => found,
                    Ok(None) => continue,
                    Err(why) => {
                        assert_eq!(whole.unwrap_err(), why, "{}", raw.join("\n"));
                        refused += 1;
                        continue;
                    }
                };
                let whole = whole.unwrap();
                let bare = pictures::without_pictures(&whole.msgs);
                let all = unicode::len(&trace::to_sts(&whole.harness, &whole.model, &bare, "", ID));
                assert_eq!(what(&slim, long), what(&whole, all), "{}", raw.join("\n"));
                *same.entry(whole.harness.as_str().unwrap_or_default().to_owned()).or_insert(0) += 1;
            }
        }
    }
    assert!(same.len() > 5 && same.values().sum::<usize>() > 100 * ROUNDS && refused > 0, "{same:?} {refused}");
}

/// A last line that was cut off is left out, and any other that isn't JSON makes it no session in rows.
#[test]
fn lines_that_are_not_json() {
    let row = r#"{"role": "user", "content": "hello there"}"#;
    let read = |all: &[&str]| {
        let mut s = Slim::new(256);
        all.iter().all(|l| s.line(l)).then(|| s.finish(ID).unwrap().map(|s| s.0.msgs.len())).flatten()
    };
    assert_eq!(read(&[row, "", row, " \n"]), Some(2));
    assert_eq!(read(&[row, "{\"role\": \"us", "\n"]), Some(1));
    assert_eq!(read(&[row, "{\"role\": \"us", row]), None);
    assert_eq!(read(&["[", row]), None);
    assert_eq!(read(&[]), None);
}
