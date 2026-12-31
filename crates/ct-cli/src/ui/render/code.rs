//! Colours for code. The grammars are good but slow: the first lines of a language take 10 to 70 ms, and each line
//! up to 0.2 ms after that. So a thread does it, and what it has done is kept. Until then code is drawn plain, and
//! turn() says when it is worth drawing again.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

use crate::viewer::text::{Style, Text};

/// Lines after these stay plain, and so do lines that are longer than this.
const LINES: usize = 1500;
const LONG: usize = 600;
/// The longest that one text may take.
const TIME: Duration = Duration::from_secs(2);
/// How many texts can wait, and how many lines are kept.
const WAITING: usize = 64;
const KEPT: usize = 40_000;

/// Where each run of one style ends in a line.
type Runs = Vec<(usize, Style)>;
pub type Coloured = Arc<Vec<Runs>>;

struct Job {
    key: u64,
    /// A name of a language or of a file.
    what: String,
    /// The line, with the sign of a diff, or '@' where a new part starts.
    lines: Vec<(char, String)>,
}

#[derive(Default)]
struct Desk {
    jobs: Vec<Job>,
    asked: HashSet<u64>,
    done: HashMap<u64, Coloured>,
    /// What was used before done was last emptied.
    before: HashMap<u64, Coloured>,
    lines: usize,
    started: bool,
}

#[derive(Default)]
struct Worker {
    desk: Mutex<Desk>,
    news: Condvar,
    turn: AtomicU64,
}

fn worker() -> &'static Worker {
    static ONE: OnceLock<Worker> = OnceLock::new();
    ONE.get_or_init(Worker::default)
}

fn desk() -> MutexGuard<'static, Desk> {
    worker().desk.lock().unwrap_or_else(PoisonError::into_inner)
}

/// It is another number when more code has its colours than before. Steps with lines that wait are worth drawing again.
#[must_use]
pub fn turn() -> u64 {
    worker().turn.load(Ordering::Acquire)
}

/// Wait until all code that was asked for has its colours, but not longer than this. For a page that is written once.
pub fn wait(most: Duration) {
    let end = Instant::now() + most;
    let mut d = desk();
    while !d.asked.is_empty() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        d = worker().news.wait_timeout(d, left).unwrap_or_else(PoisonError::into_inner).0;
    }
}

/// The colours of some lines, or None when they aren't there yet. A diff's '-' lines are read as the text before it,
/// and the others as the text after.
pub fn colours<'a>(what: &str, lines: impl Iterator<Item = (char, &'a str)> + Clone) -> Option<Coloured> {
    let lines = lines.take(LINES);
    let mut hash = DefaultHasher::new();
    what.hash(&mut hash);
    lines.clone().for_each(|l| l.hash(&mut hash));
    let key = hash.finish();
    let mut d = desk();
    if let Some(c) = d.done.get(&key) {
        return Some(Arc::clone(c));
    }
    if let Some(c) = d.before.remove(&key) {
        d.keep(key, Arc::clone(&c));
        return Some(c);
    }
    if d.asked.insert(key) {
        d.jobs.push(Job { key, what: what.into(), lines: lines.map(|(c, l)| (c, l.to_owned())).collect() });
        if d.jobs.len() > WAITING {
            let old = d.jobs.remove(0);
            d.asked.remove(&old.key);
        }
        if !d.started {
            d.started = std::thread::Builder::new().name("colours".into()).spawn(work).is_ok();
        }
        worker().news.notify_all();
    }
    None
}

impl Desk {
    fn keep(&mut self, key: u64, c: Coloured) {
        self.lines += c.len() + 1;
        if self.lines > KEPT {
            self.before = std::mem::take(&mut self.done);
            self.lines = c.len() + 1;
        }
        self.done.insert(key, c);
    }
}

fn work() {
    let mut languages: Option<Languages> = None;
    loop {
        let mut d = desk();
        // the last one first: it is what is on the screen now
        let job = loop {
            match d.jobs.pop() {
                Some(j) => break j,
                None => d = worker().news.wait(d).unwrap_or_else(PoisonError::into_inner),
            }
        };
        drop(d);
        let done = catch_unwind(AssertUnwindSafe(|| languages.get_or_insert_with(Languages::load).colour(&job)));
        let mut d = desk();
        d.asked.remove(&job.key);
        // a grammar with a bug costs the colours of this text, and nothing else
        d.keep(job.key, Arc::new(done.unwrap_or_default()));
        worker().turn.fetch_add(1, Ordering::Release);
        worker().news.notify_all();
    }
}

/// What a scope means, by how it starts. The innermost scope that is here decides, and of these the first that fits.
const MEANS: [(&str, Style); 30] = [
    ("comment", Style::COMMENT),
    ("punctuation.definition.comment", Style::COMMENT),
    ("string", Style::STRING),
    ("punctuation.definition.string", Style::STRING),
    ("constant.character.escape", Style::NUMBER),
    ("constant", Style::NUMBER),
    ("entity.name.function", Style::FUNCTION),
    ("support.function", Style::FUNCTION),
    ("support.macro", Style::FUNCTION),
    ("variable.function", Style::FUNCTION),
    ("variable.annotation", Style::NUMBER),
    ("entity.name.tag", Style::KEYWORD),
    ("entity.name.section", Style::BOLD),
    ("entity.other.attribute-name", Style::TYPE),
    ("entity.name", Style::TYPE),
    ("entity.other.inherited-class", Style::TYPE),
    ("support.type.property-name", Style::TYPE),
    ("support.class", Style::TYPE),
    ("support.type", Style::TYPE),
    ("meta.mapping.key", Style::TYPE),
    ("keyword.operator", Style::PLAIN),
    ("keyword", Style::KEYWORD),
    ("storage", Style::KEYWORD),
    ("variable.language", Style::KEYWORD),
    ("markup.inserted", Style::GOOD),
    ("markup.deleted", Style::BAD),
    ("meta.diff", Style::DIM),
    ("markup.bold", Style::BOLD),
    ("markup.raw", Style::STRING),
    ("markup.heading", Style::BOLD),
];

struct Languages {
    set: SyntaxSet,
    means: Vec<(Scope, Style)>,
}

impl Languages {
    fn load() -> Languages {
        let means = MEANS.iter().filter_map(|(s, style)| Some((Scope::new(s).ok()?, *style))).collect();
        Languages { set: two_face::syntax::extra_newlines(), means }
    }

    fn find(&self, what: &str) -> Option<&SyntaxReference> {
        let name = what.rsplit(['/', '\\']).next().unwrap_or(what);
        let end = name.rsplit('.').next().unwrap_or(name);
        let known = match end {
            "console" | "shell" | "shell-session" | "zsh" | "fish" => "sh",
            "jsonl" | "json5" | "jsonc" => "json",
            "mjs" | "cjs" | "jsx" => "js",
            "mts" | "cts" => "ts",
            "lock" => "toml",
            _ => end,
        };
        self.set.find_syntax_by_token(name).or_else(|| self.set.find_syntax_by_token(known))
    }

    fn colour(&self, job: &Job) -> Vec<Runs> {
        let Some(syntax) = self.find(&job.what) else { return vec![] };
        let fresh = || (ParseState::new(syntax), ScopeStack::new());
        let end = Instant::now() + TIME;
        let (mut new, mut out) = (fresh(), Vec::with_capacity(job.lines.len()));
        // the text before the change, from where the two are the same
        let mut old = None;
        for (sign, line) in &job.lines {
            if Instant::now() > end {
                break;
            }
            let state = match sign {
                '@' => {
                    (new, old) = (fresh(), None);
                    &mut new
                }
                '-' => old.get_or_insert_with(|| new.clone()),
                '+' => {
                    old.get_or_insert_with(|| new.clone());
                    &mut new
                }
                _ => {
                    old = None;
                    &mut new
                }
            };
            out.push(self.line(state, line).unwrap_or_default());
        }
        out
    }

    fn line(&self, (state, stack): &mut (ParseState, ScopeStack), line: &str) -> Option<Runs> {
        if line.len() > LONG {
            return None;
        }
        let ops = state.parse_line(&format!("{line}\n"), &self.set).ok()?;
        let mut runs: Runs = vec![];
        let mut add = |to: usize, style: Style| match runs.last_mut() {
            Some(last) if last.1 == style => last.0 = to,
            _ if to > 0 => runs.push((to, style)),
            _ => {}
        };
        let mut from = 0;
        for (at, op) in &ops {
            let at = (*at).min(line.len());
            if at > from {
                add(at, self.style(stack));
                from = at;
            }
            stack.apply(op).ok()?;
        }
        if from < line.len() {
            add(line.len(), self.style(stack));
        }
        Some(runs)
    }

    fn style(&self, stack: &ScopeStack) -> Style {
        let of = |s: &Scope| self.means.iter().find(|(start, _)| start.is_prefix_of(*s)).map(|m| m.1);
        stack.scopes.iter().rev().find_map(of).unwrap_or(Style::PLAIN)
    }
}

/// A line of code in its colours, over a style, and with another over some places in it.
pub fn paint(line: &str, runs: Option<&Runs>, base: Style, marks: &[Range<usize>], mark: Style) -> Text {
    let mut t = Text::new();
    let (mut at, mut marks) = (0, marks.iter().peekable());
    let plain = [(line.len(), Style::PLAIN)];
    for &(end, style) in runs.map_or(&plain[..], Vec::as_slice).iter().chain(&plain) {
        while at < end {
            while marks.next_if(|m| m.end <= at).is_some() {}
            let (to, over) = match marks.peek() {
                Some(m) if m.start <= at => (m.end.min(end), base.and(mark)),
                Some(m) => (m.start.min(end), base),
                None => (end, base),
            };
            // places are from this very line, but one that isn't between characters costs only the colours
            let Some(s) = line.get(at..to) else { return Text::of(base, line) };
            t.add(style.and(over), s);
            at = to;
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_gets_its_colours_later_and_from_the_right_side() {
        let lines = [(' ', "let a = 1;"), ('-', "/* open"), ('+', "let b = \"é\";"), (' ', "let c = 2;")];
        assert!(colours("src/a.rs", lines.into_iter()).is_none());
        wait(Duration::from_secs(20));
        let c = colours("src/a.rs", lines.into_iter()).unwrap();
        assert_eq!(c[0][0], (3, Style::KEYWORD));
        assert_eq!(c[1], [(7, Style::COMMENT)]);
        // the comment that was taken out doesn't go on
        assert_eq!((c[2][0], c[3][0]), ((3, Style::KEYWORD), (3, Style::KEYWORD)));
        assert!(c[2].contains(&(12, Style::STRING)), "{:?}", c[2]);
        assert!(turn() > 0);
    }

    #[test]
    fn languages_that_matter_are_known() {
        let l = Languages::load();
        for (what, name) in [
            ("a/b.ts", "TypeScript"),
            ("tsx", "TypeScriptReact"),
            ("Cargo.toml", "TOML"),
            ("Cargo.lock", "TOML"),
            ("swift", "Swift"),
            ("shell", "Bourne Again Shell (bash)"),
            ("Dockerfile", "Dockerfile"),
            ("python", "Python"),
            ("x.go", "Go"),
            ("x.yml", "YAML"),
            ("diff", "Diff"),
        ] {
            assert_eq!(l.find(what).map(|s| s.name.as_str()), Some(name), "{what}");
        }
    }
}
