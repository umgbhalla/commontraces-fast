//! Colours for code. The grammars are good but slow: the first lines of a language take 10 to 70 ms, and each line
//! up to 0.2 ms after that. So a few threads do it, and what they have done is kept. Until then code is drawn plain,
//! missed() says what it waits for, and news() what has come. What is on the screen goes first, then what is near it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

use crate::viewer::text::{Style, Text};

/// Lines after these stay plain, and so do lines that are longer than this.
const LINES: usize = 1500;
const LONG: usize = 600;
/// The longest that one text may take.
const TIME: Duration = Duration::from_secs(2);
/// A long text is done in parts, so that it holds nothing up and its beginning is there early.
const PART: Duration = Duration::from_millis(4);
const THREADS: usize = 2;
/// How many texts can wait, and how many lines are kept.
const WAITING: usize = 512;
const KEPT: usize = 40_000;

/// Where each run of one style ends in a line.
type Runs = Vec<(usize, Style)>;
type State = (ParseState, ScopeStack);

/// The colours of a text, or of the first lines of it.
#[derive(Clone, Default)]
pub struct Ink {
    lines: Arc<Vec<Runs>>,
    whole: bool,
}

impl Ink {
    pub fn get(&self, line: usize) -> Option<&Runs> {
        self.lines.get(line)
    }

    /// Whether this line will have colours later.
    pub fn waits(&self, line: usize) -> bool {
        !self.whole && line >= self.lines.len()
    }
}

/// How soon a text is wanted: which page it was wanted for, whether it was on the screen then, and its turn.
type Rank = (u64, bool, std::cmp::Reverse<u64>);

struct Job {
    key: u64,
    rank: Rank,
    /// A name of a language or of a file.
    what: String,
    /// The line, with the sign of a diff, or '@' where a new part starts.
    lines: Vec<(char, String)>,
    /// How far it is.
    done: Vec<Runs>,
    new: Option<State>,
    /// The text before the change, from where the two are the same.
    old: Option<State>,
    spent: Duration,
}

#[derive(Default)]
struct Desk {
    jobs: Vec<Job>,
    /// What waits, or is being done.
    asked: HashSet<u64>,
    done: HashMap<u64, Ink>,
    /// What was used before done was last emptied.
    before: HashMap<u64, Ink>,
    /// The beginnings of long texts.
    parts: HashMap<u64, Ink>,
    lines: usize,
    threads: usize,
    page: u64,
    asks: u64,
    /// The texts that got colours since news() was last called.
    news: Vec<u64>,
    tell: Option<Box<dyn Fn() + Send>>,
}

#[derive(Default)]
struct Worker {
    desk: Mutex<Desk>,
    news: Condvar,
}

thread_local! {
    /// Whether what this thread draws isn't on the screen yet.
    static AHEAD: Cell<bool> = const { Cell::new(false) };
    static MISSED: RefCell<Vec<u64>> = const { RefCell::new(vec![]) };
}

fn worker() -> &'static Worker {
    static ONE: OnceLock<Worker> = OnceLock::new();
    ONE.get_or_init(Worker::default)
}

fn desk() -> MutexGuard<'static, Desk> {
    worker().desk.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Draw something that isn't on the screen yet: its colours can wait for those that are.
pub fn ahead<T>(draw: impl FnOnce() -> T) -> T {
    struct Over;
    impl Drop for Over {
        fn drop(&mut self) {
            AHEAD.set(false);
        }
    }
    AHEAD.set(true);
    let _over = Over;
    draw()
}

/// The texts this thread has asked the colours of since it last called this, and that aren't all there.
pub fn missed() -> Vec<u64> {
    MISSED.take()
}

/// Call this when there is news: once, until news() is called. The threads and the grammars are made ready now.
pub fn tell(how: impl Fn() + Send + 'static) {
    let mut d = desk();
    d.tell = Some(Box::new(how));
    d.start();
}

/// The texts that got colours, or more of them, since this was last called.
pub fn news() -> Vec<u64> {
    std::mem::take(&mut desk().news)
}

/// Another page is on the screen, and these texts on it have no colours: they go before everything else.
pub fn want(keys: &[u64]) {
    let mut d = desk();
    d.page += 1;
    let page = d.page;
    for j in d.jobs.iter_mut().filter(|j| keys.contains(&j.key)) {
        (j.rank.0, j.rank.1) = (page, true);
    }
    drop(d);
    worker().news.notify_all();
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

/// The colours of some lines, as far as they are there yet. A diff's '-' lines are read as the text before it,
/// and the others as the text after.
pub fn colours<'a>(what: &str, lines: impl Iterator<Item = (char, &'a str)> + Clone) -> Ink {
    let lines = lines.take(LINES);
    let mut hash = DefaultHasher::new();
    what.hash(&mut hash);
    lines.clone().for_each(|l| l.hash(&mut hash));
    let key = hash.finish();
    let mut d = desk();
    if let Some(c) = d.done.get(&key) {
        return c.clone();
    }
    if let Some(c) = d.before.remove(&key) {
        d.keep(key, c.clone());
        return c;
    }
    MISSED.with_borrow_mut(|m| m.push(key));
    let ahead = AHEAD.get();
    d.asks += 1;
    let rank = (d.page, !ahead, std::cmp::Reverse(d.asks));
    if d.asked.insert(key) {
        let lines = lines.map(|(c, l)| (c, l.to_owned())).collect();
        let (done, spent) = (vec![], Duration::ZERO);
        d.jobs.push(Job { key, rank, what: what.into(), lines, done, new: None, old: None, spent });
        if d.jobs.len() > WAITING
            && let Some(least) = (0..d.jobs.len()).min_by_key(|i| d.jobs[*i].rank)
        {
            let old = d.jobs.swap_remove(least);
            d.asked.remove(&old.key);
            d.parts.remove(&old.key);
        }
        d.start();
        worker().news.notify_all();
    } else if let Some(j) = d.jobs.iter_mut().find(|j| j.key == key) {
        j.rank = j.rank.max(rank);
    }
    d.parts.get(&key).cloned().unwrap_or_default()
}

impl Desk {
    fn keep(&mut self, key: u64, c: Ink) {
        self.lines += c.lines.len() + 1;
        if self.lines > KEPT {
            self.before = std::mem::take(&mut self.done);
            self.lines = c.lines.len() + 1;
        }
        self.done.insert(key, c);
    }

    fn start(&mut self) {
        while self.threads < THREADS {
            // the first does only what is on the screen, so that this never waits for anything else
            let first = self.threads == 0;
            let made = std::thread::Builder::new().name("colours".into()).spawn(move || work(first));
            if made.is_err() && self.threads == 0 {
                return;
            }
            self.threads += 1;
        }
    }

    /// The most wanted text.
    fn next(&mut self, seen_only: bool) -> Option<Job> {
        let all = self.jobs.iter().enumerate().filter(|(_, j)| !seen_only || j.rank.1);
        let i = all.max_by_key(|(_, j)| j.rank)?.0;
        Some(self.jobs.swap_remove(i))
    }

    fn tell(&mut self, key: u64) {
        // nobody listens where a page is only written once
        if let Some(tell) = &self.tell {
            self.news.push(key);
            if self.news.len() == 1 {
                tell();
            }
        }
    }
}

fn languages() -> &'static Languages {
    static ALL: OnceLock<Languages> = OnceLock::new();
    ALL.get_or_init(Languages::load)
}

fn work(seen_only: bool) {
    ct_sys::matters(if seen_only { ct_sys::Matters::Now } else { ct_sys::Matters::Later });
    let _ = catch_unwind(languages);
    let mut d = desk();
    loop {
        let Some(mut job) = d.next(seen_only) else {
            d = worker().news.wait(d).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        drop(d);
        let had = job.done.len();
        let done = catch_unwind(AssertUnwindSafe(|| languages().colour(&mut job)));
        d = desk();
        // a grammar with a bug costs the colours of this text, and nothing else
        if done.unwrap_or(true) {
            d.asked.remove(&job.key);
            d.parts.remove(&job.key);
            d.keep(job.key, Ink { lines: Arc::new(std::mem::take(&mut job.done)), whole: true });
            d.tell(job.key);
            worker().news.notify_all();
        } else {
            // each time there is twice as much, so that a long text isn't copied and drawn again for every part
            if had == 0 || job.done.len() >= 2 * d.parts.get(&job.key).map_or(0, |p| p.lines.len()) {
                d.parts.insert(job.key, Ink { lines: Arc::new(job.done.clone()), whole: false });
                d.tell(job.key);
            }
            d.jobs.push(job);
        }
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

    /// Do a part of it. True when that was the last.
    fn colour(&self, job: &mut Job) -> bool {
        let Some(syntax) = self.find(&job.what) else { return true };
        let fresh = || (ParseState::new(syntax), ScopeStack::new());
        let began = Instant::now();
        let mut new = job.new.take().unwrap_or_else(fresh);
        let mut old = job.old.take();
        for (sign, line) in &job.lines[job.done.len()..] {
            if began.elapsed() > PART {
                job.spent += began.elapsed();
                (job.new, job.old) = (Some(new), old);
                return job.spent > TIME;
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
            job.done.push(self.line(state, line).unwrap_or_default());
        }
        true
    }

    fn line(&self, (state, stack): &mut State, line: &str) -> Option<Runs> {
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
        assert!(colours("src/a.rs", lines.into_iter()).waits(0) && missed().len() == 1);
        wait(Duration::from_secs(20));
        let c = colours("src/a.rs", lines.into_iter());
        assert!(!c.waits(0) && missed().is_empty());
        let c = c.lines;
        assert_eq!(c[0][0], (3, Style::KEYWORD));
        assert_eq!(c[1], [(7, Style::COMMENT)]);
        // the comment that was taken out doesn't go on
        assert_eq!((c[2][0], c[3][0]), ((3, Style::KEYWORD), (3, Style::KEYWORD)));
        assert!(c[2].contains(&(12, Style::STRING)), "{:?}", c[2]);
    }

    #[test]
    fn a_long_text_comes_in_parts_and_as_if_in_one() {
        let text: Vec<String> = (0..400).map(|i| format!("fn f{i}() {{ let s = \"{i}\"; }} /* {i}")).collect();
        let job = || Job {
            key: 0,
            rank: (0, true, std::cmp::Reverse(0)),
            what: "rs".into(),
            lines: text.iter().map(|l| (' ', l.clone())).collect(),
            done: vec![],
            new: None,
            old: None,
            spent: Duration::ZERO,
        };
        let l = Languages::load();
        let (mut a, mut parts) = (job(), 1);
        while !l.colour(&mut a) {
            parts += 1;
        }
        let mut b = job();
        while !l.colour(&mut b) {}
        assert!(parts > 1 && a.done.len() == 400 && a.done == b.done);
    }

    #[test]
    fn what_is_on_the_screen_goes_first() {
        let rank = |page, seen, turn| (page, seen, std::cmp::Reverse(turn));
        let mut all = [rank(2, false, 5), rank(1, true, 1), rank(2, true, 7), rank(2, false, 4), rank(2, true, 6)];
        all.sort_by(|a, b| b.cmp(a));
        assert_eq!(all.map(|r| r.2.0), [6, 7, 4, 5, 1]);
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
