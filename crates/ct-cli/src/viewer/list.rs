//! The sessions: all of them, in order, and the ones a filter leaves. What the catalog has is used where it lies.
//! What has changed since is kept beside it, and the two are merged for the screen.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use memchr::memmem::Finder;

use super::catalog::{Catalog, Row, key, short};
use super::session::{Label, Title};
use super::text::{Style, Text};
use super::tree::{Change, each, is_session};
use crate::env::Env;
use crate::guard::safely;
use crate::sources::{self, SMALLEST};

/// A session that isn't in the catalog as it is now.
struct Item {
    row: Row,
    key: String,
    gone: bool,
}

/// Every session there is. There is no limit on how many.
///
/// A session's number is its row in the catalog, or the catalog's length and its place in newer.
#[derive(Default)]
pub struct List {
    catalog: Arc<Catalog>,
    /// Rows of the catalog that aren't so any more.
    dead: Vec<bool>,
    newer: Vec<Item>,
    at: HashMap<Arc<str>, usize>,
    /// Which sessions the filter leaves, in order.
    shown: Vec<u32>,
    total: usize,
    left: usize,
    /// Something has changed since shown was worked out.
    stale: bool,
    pub filter: String,
    /// The sessions a search in all of them has found, while there is one. The rest aren't shown.
    found: Option<HashSet<Arc<str>>>,
    /// The picked session stays picked wherever it moves to.
    picked: Option<Arc<str>>,
    position: usize,
    /// Whether the one at the top is held on to as well, and not whichever is the newest.
    holds: bool,
    top: usize,
    height: usize,
    home: String,
    harnesses: Vec<&'static str>,
}

/// What an agent is called on the screen.
#[must_use]
pub fn agent(harness: &str) -> &str {
    match harness {
        "claude-code" => "claude",
        "gemini-cli" | "gemini-cli-log" => "gemini",
        "qwen-code" => "qwen",
        "factory-droid" => "droid",
        "copilot-cli" => "copilot",
        "cursor-cli" => "cursor",
        "antigravity" => "antigrav",
        other => other,
    }
}

/// More rows than this are looked through on several threads.
const MANY: usize = 100_000;

/// The rows of a catalog with every word in their key. One sweep finds the first word, and the rest are looked for
/// where it is.
fn sweep(c: &Catalog, rows: Range<usize>, words: &[Finder]) -> Vec<u32> {
    let Some((first, rest)) = words.split_first() else { return rows.filter_map(|r| r.try_into().ok()).collect() };
    let (keys, mut at, mut out) = (&c.keys()[..c.key_from(rows.end)], c.key_from(rows.start), Vec::new());
    while let Some(i) = first.find(&keys[at..]) {
        let row = c.row_at_key(at + i);
        if rest.iter().all(|w| w.find(c.key(row)).is_some()) {
            out.extend(u32::try_from(row).ok());
        }
        at = c.key_from(row + 1);
    }
    out
}

impl List {
    #[must_use]
    pub fn new(env: &Env) -> Self {
        let harnesses = sources::sources(env).into_iter().map(|s| s.harness).collect();
        List { home: env.home.clone(), harnesses, stale: true, ..List::default() }
    }

    /// How many sessions there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.total
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    #[must_use]
    pub fn count_shown(&self) -> usize {
        self.shown.len()
    }

    /// How many have no title yet, because nobody has looked.
    #[must_use]
    pub fn left(&self) -> usize {
        self.left
    }

    /// Start from a catalog.
    pub fn start(&mut self, c: Arc<Catalog>) {
        self.dead = (0..c.len()).map(|i| !c.in_database(i) && c.stamp(i).size <= SMALLEST).collect();
        self.catalog = c;
        self.stale = true;
    }

    fn put(&mut self, row: Row) {
        let harness = self.harnesses.get(usize::from(row.source)).copied().unwrap_or_default();
        let gone = !is_session(&row);
        let item = Item { key: key(harness, &self.home, &row.label), row, gone };
        if let Some(&i) = self.at.get(&item.row.name) {
            self.newer[i] = item;
        } else {
            if let Some(old) = self.catalog.find(&item.row.name) {
                self.dead[old] = true;
            }
            self.at.insert(Arc::clone(&item.row.name), self.newer.len());
            self.newer.push(item);
        }
        self.stale = true;
    }

    pub fn change(&mut self, changes: Vec<Change>) {
        for c in changes {
            match c {
                Change::Now(row) => self.put(row),
                Change::Gone(name) => {
                    if let Some(&i) = self.at.get(&name) {
                        self.newer[i].gone = true;
                    } else if let Some(old) = self.catalog.find(&name) {
                        self.dead[old] = true;
                    }
                    self.stale = true;
                }
            }
        }
    }

    /// Take in what was read. False when it is what was known.
    pub fn label(&mut self, labels: Vec<(Arc<str>, Label)>) -> bool {
        let mut new = false;
        for (name, label) in labels {
            let row = match self.at.get(&name) {
                Some(&i) => self.newer[i].row.clone(),
                None => match self.catalog.find(&name) {
                    Some(old) => self.catalog.row(old),
                    None => continue,
                },
            };
            if row.label != label {
                self.put(Row { label, ..row });
                new = true;
            }
        }
        new
    }

    /// Work out which sessions the filter leaves, the ones with every word of it, and their order.
    pub fn refresh(&mut self) {
        if !std::mem::take(&mut self.stale) {
            return;
        }
        let filter = self.filter.to_lowercase();
        let mut words: Vec<Finder> = filter.split_whitespace().map(Finder::new).collect();
        words.sort_by_key(|w| std::cmp::Reverse(w.needle().len()));
        let c = &*self.catalog;
        let mut old: Vec<u32> = if c.len() > MANY {
            let parts: Vec<Range<usize>> = (0..256).map(|i| c.len() * i / 256..c.len() * (i + 1) / 256).collect();
            each(&parts, |p| sweep(c, p.clone(), &words)).concat()
        } else {
            sweep(c, 0..c.len(), &words)
        };
        old.retain(|i| !self.dead[*i as usize]);
        if let Some(found) = &self.found {
            let found: HashSet<usize> = found.iter().filter_map(|n| c.find(n)).collect();
            old.retain(|i| found.contains(&(*i as usize)));
        }
        let was_found = |i: &Item| self.found.as_ref().is_none_or(|f| f.contains(&i.row.name));
        let fits = |i: &Item| !i.gone && was_found(i) && words.iter().all(|w| w.find(i.key.as_bytes()).is_some());
        let mut new: Vec<usize> = (0..self.newer.len()).filter(|i| fits(&self.newer[*i])).collect();
        let order = |i: usize| (std::cmp::Reverse(self.newer[i].row.stamp.mtime), &self.newer[i].row.name);
        new.sort_unstable_by(|a, b| order(*a).cmp(&order(*b)));
        self.shown.clear();
        let mut old = old.into_iter().peekable();
        for n in new {
            let (mtime, name) = order(n);
            while let Some(i) =
                old.next_if(|i| (std::cmp::Reverse(c.mtime(*i as usize)), c.name(*i as usize)) < (mtime, &**name))
            {
                self.shown.push(i);
            }
            self.shown.extend(u32::try_from(c.len() + n).ok());
        }
        self.shown.extend(old);
        let alive = self.dead.iter().enumerate().filter(|(_, d)| !**d).map(|(i, _)| i);
        let (mut total, mut left) = (0, 0);
        for i in alive {
            total += 1;
            left += usize::from(c.is_unread(i));
        }
        for i in self.newer.iter().filter(|i| !i.gone) {
            total += 1;
            left += usize::from(i.row.label.title == Title::Unread);
        }
        (self.total, self.left) = (total, left);
        self.find_picked();
        self.keep_in_sight();
    }

    /// Show only what a search finds, which is nothing so far. Or all of them again.
    pub fn only_found(&mut self, only: bool) {
        self.found = only.then(HashSet::new);
        self.stale = true;
        if only {
            (self.top, self.position, self.picked) = (0, 0, None);
        }
    }

    /// How many sessions the search has found.
    #[must_use]
    pub fn count_found(&self) -> usize {
        self.found.as_ref().map_or(0, HashSet::len)
    }

    pub fn found(&mut self, new: Vec<Arc<str>>, lost: &[Arc<str>]) {
        if let Some(f) = self.found.as_mut().filter(|_| !new.is_empty() || !lost.is_empty()) {
            f.extend(new);
            f.retain(|n| !lost.contains(n));
            self.stale = true;
        }
    }

    /// Every session and the size of its file: the ones that are shown, and then the rest.
    #[must_use]
    pub fn everything(&self) -> Vec<(Arc<str>, u64)> {
        let shown: HashSet<u32> = self.shown.iter().copied().collect();
        let alive = |i: &u32| match (*i as usize).checked_sub(self.catalog.len()) {
            Some(n) => !self.newer[n].gone,
            None => !self.dead[*i as usize],
        };
        let mut rest: Vec<u32> = (0..u32::try_from(self.catalog.len() + self.newer.len()).unwrap_or(u32::MAX))
            .filter(|i| alive(i) && !shown.contains(i))
            .collect();
        let stamp = |i: u32| match (i as usize).checked_sub(self.catalog.len()) {
            Some(n) => self.newer[n].row.stamp,
            None => self.catalog.stamp(i as usize),
        };
        rest.sort_by_key(|i| std::cmp::Reverse(stamp(*i).mtime));
        self.shown.iter().copied().chain(rest).map(|i| (self.name(i).into(), stamp(i).size)).collect()
    }

    pub fn set_filter(&mut self, filter: String) {
        if filter != self.filter {
            (self.filter, self.top, self.stale) = (filter, 0, true);
            if self.position == 0 {
                self.picked = None; // the first that fits
            }
            self.refresh();
        }
    }

    fn name(&self, number: u32) -> Cow<'_, str> {
        let i = number as usize;
        match i.checked_sub(self.catalog.len()) {
            Some(n) => Cow::Borrowed(&self.newer[n].row.name),
            None => self.catalog.name(i).into(),
        }
    }

    /// From now on the picked session stays picked wherever it is. Before, at the top, it is the newest there is.
    pub fn hold(&mut self) {
        if !self.holds {
            self.refresh();
            self.holds = true;
            self.pick(self.position);
        }
    }

    /// The sessions on the screen.
    #[must_use]
    pub fn in_sight(&self) -> Vec<Arc<str>> {
        self.shown.iter().skip(self.top).take(self.height).map(|i| self.name(*i).into()).collect()
    }

    /// The sessions beside the picked one: the next one, and the one before.
    #[must_use]
    pub fn near(&self) -> Vec<Arc<str>> {
        let beside = [Some(self.position + 1), self.position.checked_sub(1)];
        beside.into_iter().flatten().filter_map(|i| Some(self.name(*self.shown.get(i)?).into())).collect()
    }

    /// Every session that is shown, in order.
    #[must_use]
    pub fn names(&self) -> Vec<Arc<str>> {
        self.shown.iter().map(|i| self.name(*i).into()).collect()
    }

    /// Where the picked session is now. One that is gone, or that the filter leaves out, gives way to the one in
    /// its place.
    fn find_picked(&mut self) {
        let Some(picked) = &self.picked else {
            self.pick(0);
            return;
        };
        let number = match self.at.get(picked) {
            Some(n) => Some(self.catalog.len() + n),
            None => self.catalog.find(picked),
        };
        let at = number.and_then(|n| self.shown.iter().position(|i| *i as usize == n));
        if let Some(at) = at {
            self.position = at;
        } else {
            let near = if self.top == 0 && !self.filter.is_empty() { 0 } else { self.position };
            self.pick(near);
        }
    }

    /// The picked session, and its harness: the first one until another is picked.
    #[must_use]
    pub fn picked(&self) -> Option<(Arc<str>, &'static str)> {
        let i = *self.shown.get(self.position)?;
        let n = (i as usize).checked_sub(self.catalog.len());
        let source = n.map_or_else(|| self.catalog.source(i as usize), |n| self.newer[n].row.source);
        Some((self.name(i).into(), self.harnesses.get(usize::from(source)).copied().unwrap_or_default()))
    }

    fn keep_in_sight(&mut self) {
        let at = self.position;
        self.top = self.top.min(at).max((at + 1).saturating_sub(self.height));
        self.top = self.top.min(self.shown.len().saturating_sub(self.height));
    }

    pub fn place(&mut self, height: usize) {
        if height != self.height {
            self.height = height;
            self.keep_in_sight();
        }
    }

    fn pick(&mut self, at: usize) {
        self.position = at.min(self.shown.len().saturating_sub(1));
        let held = self.shown.get(self.position).filter(|_| self.position > 0 || self.holds);
        self.picked = held.map(|i| self.name(*i).into());
        self.keep_in_sight();
    }

    pub fn step(&mut self, by: isize) {
        self.pick(self.position.saturating_add_signed(by));
    }

    pub fn page(&mut self, by: isize) {
        self.step(by * isize::try_from(self.height.saturating_sub(1).max(1)).unwrap_or(1));
    }

    pub fn end(&mut self, last: bool) {
        self.pick(if last { usize::MAX } else { 0 });
    }

    /// Pick what is on a row of the screen. False when nothing is.
    pub fn pick_row(&mut self, row: usize) -> bool {
        let there = row < self.height && self.top + row < self.shown.len();
        if there {
            self.pick(self.top + row);
        }
        there
    }

    fn on_screen(&self) -> impl Iterator<Item = (usize, Row)> + '_ {
        let rows = self.shown.iter().enumerate().skip(self.top).take(self.height);
        rows.map(|(n, i)| {
            let i = *i as usize;
            (n, i.checked_sub(self.catalog.len()).map_or_else(|| self.catalog.row(i), |n| self.newer[n].row.clone()))
        })
    }

    /// The sessions to read next: on the screen, then a screen further on and one back. The first one is last.
    #[must_use]
    pub fn unread(&self) -> Vec<Arc<str>> {
        if self.left == 0 {
            return vec![];
        }
        let (top, h, n) = (self.top, self.height, self.shown.len());
        let near = [top..top + h, top + h..top + 3 * h, top.saturating_sub(h)..top];
        let near = near.into_iter().flat_map(|r| r.start.min(n)..r.end.min(n)).map(|i| self.shown[i]);
        let unread = near.filter(|i| match (*i as usize).checked_sub(self.catalog.len()) {
            Some(n) => self.newer[n].row.label.title == Title::Unread,
            None => self.catalog.is_unread(*i as usize),
        });
        let mut out: Vec<Arc<str>> = unread.map(|i| self.name(i).into()).collect();
        out.reverse();
        out
    }

    /// One row for each session on the screen.
    #[must_use]
    pub fn rows(&self, now: f64, width: usize, column: usize, has_focus: bool, colour: bool) -> Vec<Arc<str>> {
        let picked = self.position;
        let folder_width = (width * 3 / 10).clamp(8, 28);
        let row = |(n, i): (usize, Row)| {
            let base = match () {
                () if n != picked => Style::PLAIN,
                () if has_focus => Style::REVERSE,
                () => Style::BOLD,
            };
            let mut t = Text::new();
            t.add(base, " ");
            t.add_cell(base.and(Style::DIM), &sources::age(now, i.stamp.mtime as f64 / 1e9), 5);
            t.add_cell(
                base.and(Style::CODE),
                agent(self.harnesses.get(usize::from(i.source)).copied().unwrap_or_default()),
                9,
            );
            let folder = short(&self.home, i.label.folder.as_deref().unwrap_or_default());
            // the end of a folder's name says more than its start
            let long = folder.chars().count().saturating_sub(folder_width - 1);
            let folder = if long > 0 {
                format!("…{}", folder.chars().skip(long + 1).collect::<String>()).into()
            } else {
                folder
            };
            t.add_cell(base, &folder, folder_width);
            t.add(base, " ");
            let room = width.saturating_sub(1 + 5 + 9 + folder_width + 1);
            match &i.label.title {
                Title::Text(s) => t.add_cell(base, s, room),
                Title::Unread => t.add_cell(base.and(Style::DIM), "·", room),
                Title::Nothing => t.add_cell(base.and(Style::DIM), "nothing said yet", room),
                Title::NotYet => t.add_cell(base.and(Style::DIM), "no title yet", room),
            };
            t.cut(width).line(column, colour)
        };
        let or_bug = |r| {
            safely(|| row(r))
                .unwrap_or_else(|bug| Text::of(Style::BAD, &format!(" {bug}")).cut(width).line(column, colour))
        };
        self.on_screen().map(or_bug).collect()
    }
}
