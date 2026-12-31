//! What a terminal makes of the bytes ct sends, held against what each row should be. The rows say it themselves:
//! their text is laid out here a second time, cluster by cluster.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use alacritty_terminal::event::VoidListener;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor};
use crossterm::event::{Event, KeyCode};
use ct_cli::env::Env;
use ct_cli::viewer::catalog::Stamp;
use ct_cli::viewer::session::{Label, Title, label};
use ct_cli::viewer::stage::Stage;
use ct_cli::viewer::term::Frame;
use ct_cli::viewer::tree::Change;
use ct_cli::viewer::work::Msg;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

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

/// What is in one place on the screen. None where terminals disagree.
type Cell = Option<(char, Flags, Color)>;

const LOOKS: Flags = Flags::BOLD.union(Flags::DIM).union(Flags::INVERSE);
const PLAIN: Color = Color::Named(NamedColor::Foreground);

/// The screen that a frame means.
fn meant(f: &Frame) -> Vec<Vec<Cell>> {
    let mut out = vec![vec![Some((' ', Flags::empty(), PLAIN)); f.size.0]; f.size.1];
    for s in &f.slots {
        let (mut col, mut flags, mut colour) = (s.column, Flags::empty(), PLAIN);
        let mut rest = &*s.bytes;
        while !rest.is_empty() {
            if let Some(control) = rest.strip_prefix("\x1b[") {
                let end = control.find(|c: char| c.is_ascii_alphabetic()).unwrap();
                match &control[end..=end] {
                    "G" => assert_eq!(control[..end].parse::<usize>().unwrap(), col + 1, "a column that isn't next"),
                    "X" => {}
                    "m" => {
                        for n in control[..end].split(';') {
                            match n {
                                "0" => (flags, colour) = (Flags::empty(), PLAIN),
                                "1" => flags |= Flags::BOLD,
                                "2" => flags |= Flags::DIM,
                                "7" => flags |= Flags::INVERSE,
                                "31" => colour = Color::Named(NamedColor::Red),
                                "32" => colour = Color::Named(NamedColor::Green),
                                "33" => colour = Color::Named(NamedColor::Yellow),
                                "36" => colour = Color::Named(NamedColor::Cyan),
                                other => panic!("a style ct doesn't have: {other}"),
                            }
                        }
                    }
                    other => panic!("a control in a row: {other}"),
                }
                rest = &control[end + 1..];
                continue;
            }
            let end = rest.find('\x1b').unwrap_or(rest.len());
            for g in rest[..end].graphemes(true) {
                assert!(!g.contains(char::is_control), "{g:?}");
                let width = g.width();
                let sure =
                    g.is_ascii() || g.chars().count() == 1 && width > 0 && width == g.width_cjk() && g < "\u{1F000}";
                assert!(col + width <= s.column + s.width, "a row past its end: {:?}", s.bytes);
                for i in 0..width {
                    let c = if i == 0 { g.chars().next().unwrap() } else { ' ' };
                    out[s.row][col + i] = sure.then_some((c, flags, colour));
                }
                col += width;
            }
            rest = &rest[end..];
        }
    }
    out
}

fn check(term: &Term<VoidListener>, f: &Frame, what: &str) {
    for (r, row) in meant(f).into_iter().enumerate() {
        let line = &term.grid()[Line(r as i32)];
        for (c, cell) in row.into_iter().enumerate() {
            let there = &line[Column(c)];
            let Some(meant) = cell else { continue };
            let is = (if there.c == '\0' { ' ' } else { there.c }, there.flags & LOOKS, there.fg);
            // nobody sees the colour of nothing
            let blank = meant.0 == ' ' && is.0 == ' ' && (meant.1 | is.1) & Flags::INVERSE == Flags::empty();
            assert!(blank || is == meant, "{what}: row {r}, column {c}: {is:?}, not {meant:?}");
        }
    }
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// Its place among the sources.
fn claude() -> u8 {
    let all = ct_cli::sources::sources(&Env::of("/", &[]));
    all.iter().position(|s| s.harness == "claude-code").unwrap() as u8
}

fn quoted(s: &str) -> String {
    ct_core::json::dumps_plain(&s.into())
}

/// A session whose texts are hard to show.
fn session(r: &mut Rng) -> String {
    let mut out = String::new();
    for i in 0..120 {
        let n = r.below(150) + 1;
        let text = match r.below(9) {
            0 => "\u{4e2d}\u{6587}".repeat(n),
            1 => format!("{}\u{4e2d}x", "a".repeat(n)),
            2 => "e\u{301}\u{1F469}\u{200D}\u{1F469}\u{200D}\u{1F467} and \u{1F1EB}\u{1F1F7}\u{2764}\u{FE0F} so "
                .repeat(n / 20 + 1),
            3 => format!("\x1b[2J\x1b]0;owned\x07\x1b[?1049l\u{9b}31m{}\r\n\x08\x08\t\ttabs", "z".repeat(n)),
            4 => "x".repeat(n),
            5 => "\u{202e}\u{2067}rtl \u{5e9}\u{5dc}\u{5d5}\u{5dd}\u{2028}\u{200b} zero ".repeat(n / 30 + 1),
            6 => "one\n\ntwo\n".repeat(n / 20 + 1),
            _ => "some words to wrap at a place ".repeat(n / 10 + 1),
        };
        let kind = if i % 4 == 0 { "user" } else { "assistant" };
        let content = if i % 7 == 3 {
            format!(
                "[{{\"type\":\"tool_use\",\"id\":\"t{i}\",\"name\":\"Bash\",\"input\":{{\"command\":{}}}}}]",
                quoted(&text)
            )
        } else {
            quoted(&text)
        };
        out += &format!(
            "{{\"type\":\"{kind}\",\"uuid\":\"u\",\"sessionId\":\"s\",\"message\":{{\"role\":\"{kind}\",\"content\":{content}}}}}\n"
        );
    }
    out
}

/// The sessions in a folder, as the viewer hears of them.
fn sessions(dir: &std::path::Path, now: f64) -> Vec<Change> {
    let mut r = Rng(77);
    (0..60)
        .map(|i| {
            let path = dir.join(format!("s{i:02}.jsonl"));
            std::fs::write(&path, session(&mut r)).unwrap();
            let name: Arc<str> = path.to_string_lossy().into();
            let mut stamp = Stamp::of(&std::fs::metadata(&path).unwrap());
            stamp.mtime = ((now - 60.0 * f64::from(i)) * 1e9) as i64;
            let label = if i % 9 == 8 { Label { folder: None, title: Title::NotYet } } else { label(&name, None) };
            Change::Now(ct_cli::viewer::catalog::Row { name, source: claude(), stamp, in_database: false, label })
        })
        .collect()
}

#[test]
fn the_terminal_shows_what_is_meant() {
    let dir = tempfile::tempdir().unwrap();
    let now = 1_798_700_000.0;
    let all = sessions(dir.path(), now);
    for (columns, rows, vars) in [
        (80, 24, &[][..]),
        (80, 24, &[("CT_SCROLL_REGIONS", "off")][..]),
        (61, 17, &[("NO_COLOR", "1")][..]),
        (120, 40, &[][..]),
        (200, 60, &[][..]),
    ] {
        let env = Env::of(&dir.path().to_string_lossy(), vars);
        let mut stage = Stage::new(&env, (columns, rows), all.clone(), now);
        let mut size = (columns, rows);
        let mut term = Term::new(Config::default(), &Size(columns, rows), VoidListener);
        let mut to: Processor = Processor::new();
        to.advance(&mut term, b"\x1b[?1049h\x1b[?25l\x1b[?7l");
        let mode = *term.mode();
        let mut r = Rng((columns * rows) as u64 + vars.len() as u64);
        let (mut moved, mut bytes) = ([0, 0], 0);
        for step in 0..220 {
            let key = |c| Msg::Input(Event::Key(KeyCode::Char(c).into()));
            let msg = match r.below(24) {
                0..=6 => key('j'),
                7..=9 => key('k'),
                10 => key(' '),
                11 => key('b'),
                12 => key('g'),
                13 => key('G'),
                14 => key('?'),
                15 | 16 => Msg::Input(Event::Key(KeyCode::Enter.into())),
                17 => Msg::Input(Event::Key(KeyCode::Tab.into())),
                18 => key(['[', ']'][r.below(2)]),
                19 if step % 3 == 0 => {
                    size = (columns - r.below(20), rows - r.below(5));
                    term.resize(Size(size.0, size.1));
                    Msg::Input(Event::Resize(size.0 as u16, size.1 as u16))
                }
                n => {
                    let kind = if n % 2 == 0 {
                        crossterm::event::MouseEventKind::ScrollDown
                    } else {
                        crossterm::event::MouseEventKind::ScrollUp
                    };
                    let column = r.below(size.0) as u16;
                    let modifiers = crossterm::event::KeyModifiers::NONE;
                    Msg::Input(Event::Mouse(crossterm::event::MouseEvent { kind, column, row: 5, modifiers }))
                }
            };
            for d in stage.act(msg, Duration::from_millis(2), |a| a.pane.note() != Some("reading")) {
                to.advance(&mut term, d.bytes.as_bytes());
                bytes += d.bytes.len();
                if let Some((_, rest)) = d.bytes.split_once("r\x1b[") {
                    let way = rest.trim_start_matches(|c: char| c.is_ascii_digit());
                    moved[0] += usize::from(way.starts_with('S'));
                    moved[1] += usize::from(way.starts_with('T'));
                }
            }
            check(&term, stage.shown.as_ref().unwrap(), &format!("{columns}x{rows} {vars:?} step {step}"));
        }
        assert_eq!(*term.mode(), mode);
        assert!(!mode.contains(TermMode::LINE_WRAP));
        let scrolls = columns < 100 && !vars.iter().any(|v| v.0 == "CT_SCROLL_REGIONS");
        assert_eq!(moved.map(|n| n > 5), [scrolls; 2], "{columns}x{rows} {vars:?}: {moved:?}, {bytes} bytes");
        eprintln!("{columns}x{rows} {vars:?}: moved {moved:?}, {bytes} bytes");
    }
}

/// The whole screen as text, at three sizes. CT_SNAPSHOTS=write writes them anew.
#[test]
fn what_it_looks_like() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_string_lossy().into_owned();
    let now = 1_798_700_000.0;
    let row = |kind: &str, at: &str, content: &str| {
        format!(
            "{{\"type\":\"{kind}\",\"uuid\":\"u\",\"sessionId\":\"s\",\"cwd\":\"{home}/hub/atlas\",\"timestamp\":\"2026-12-01T{at}Z\",\"message\":{{\"role\":\"{kind}\",\"content\":{content}}}}}\n"
        )
    };
    let result = "[{\"type\":\"tool_result\",\"tool_use_id\":\"t\",\"content\":\"test result: ok. 12 passed\"}]";
    let text = row(
        "user",
        "12:04:00",
        &quoted("Fix the parser so empty input is an error, not an empty list. The tests should say so too."),
    ) + &row(
        "assistant",
        "12:04:05",
        &quoted(
            "The guard runs before the check for empty input.\n\n    if s.is_empty() { return Err(Empty) }\n\nI'll move it \u{4e0a} and run the tests.",
        ),
    ) + &row(
        "assistant",
        "12:04:07",
        "[{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"Bash\",\"input\":{\"command\":\"cargo test -p parser\"}}]",
    ) + &row("user", "12:04:09", result)
        + &row("assistant", "12:05:00", &quoted("Done: 12 tests pass."));
    let titles = [
        "",
        "why does search miss the last row",
        "decode the flash dump",
        "a title in \u{4e2d}\u{6587} that is long enough to be cut somewhere on the way to the end of the row, whatever its width",
    ];
    let all: Vec<Change> = titles
        .iter()
        .enumerate()
        .map(|(i, title)| {
            let path = dir.path().join(format!("s{i}.jsonl"));
            let said = if i == 0 { text.clone() } else { row("user", "10:00:00", &quoted(title)) };
            std::fs::write(&path, said).unwrap();
            let name: Arc<str> = path.to_string_lossy().into();
            let mut stamp = Stamp::of(&std::fs::metadata(&path).unwrap());
            stamp.mtime = ((now - 4000.0 * i as f64 * i as f64) * 1e9) as i64;
            let label = label(&name, None);
            Change::Now(ct_cli::viewer::catalog::Row { name, source: claude(), stamp, in_database: false, label })
        })
        .collect();
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots");
    let time = regex::Regex::new(r"\d+ (Nov|Dec) (\d\d:\d\d|\d{4})").unwrap();
    for (columns, rows) in [(80, 24), (120, 40), (200, 60)] {
        let env = Env::of(&home, &[]);
        let mut stage = Stage::new(&env, (columns, rows), all.clone(), now);
        let mut term = Term::new(Config::default(), &Size(columns, rows), VoidListener);
        let mut to: Processor = Processor::new();
        to.advance(&mut term, b"\x1b[?7l");
        let mut out = String::new();
        for (what, code) in [("list", KeyCode::Home), ("reader", KeyCode::Enter), ("keys", KeyCode::Char('?'))] {
            // the index comes a tenth of a second after the session
            for d in stage.key(code, Duration::from_millis(300)) {
                to.advance(&mut term, d.bytes.as_bytes());
            }
            out += &format!("== {what}\n");
            for r in 0..rows {
                let line = &term.grid()[Line(r as i32)];
                let cells = (0..columns).map(|c| &line[Column(c)]);
                let text: String = cells.filter(|c| !c.flags.contains(Flags::WIDE_CHAR_SPACER)).map(|c| c.c).collect();
                out += text.trim_end();
                out.push('\n');
            }
        }
        let out = out.replace("this Mac", "this machine").replace("raw, on this machine", "raw, on this Mac");
        // times are shown as they are where the test runs, and as the year when that is over
        let out = time.replace_all(&out, "1 Dec 12:04");
        let path = folder.join(format!("{columns}x{rows}.txt"));
        if std::env::var_os("CT_SNAPSHOTS").is_some_and(|v| v == "write") {
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(&path, &*out).unwrap();
        }
        if cfg!(target_os = "macos") {
            assert_eq!(out, std::fs::read_to_string(&path).unwrap(), "{}", path.display());
        }
    }
}
