//! The sessions: all of them, in order, and the ones a filter leaves.

use std::collections::HashMap;
use std::sync::Arc;

use memchr::memmem::Finder;

use super::session::{Label, Title};
use super::text::{Style, Text};
use super::work::Unread;
use crate::env::Env;
use crate::sources::{self, Session};

struct Item {
    session: Session,
    name: Arc<str>,
    label: Label,
    /// Agent, folder and title in lower case, for the filter.
    key: String,
}

/// Every session there is. There is no limit on how many.
#[derive(Default)]
pub struct List {
    items: Vec<Item>,
    at: HashMap<Arc<str>, usize>,
    /// Which items the filter leaves, in order.
    shown: Vec<u32>,
    pub filter: String,
    /// The picked session stays picked wherever it moves to.
    picked: Option<Arc<str>>,
    top: usize,
    height: usize,
    home: String,
    /// How many folders and titles have been read.
    pub read: usize,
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

impl List {
    #[must_use]
    pub fn new(env: &Env) -> Self {
        List { home: env.home.clone(), ..List::default() }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[must_use]
    pub fn count_shown(&self) -> usize {
        self.shown.len()
    }

    fn key(&self, harness: &str, l: &Label) -> String {
        let title = if let Title::Text(t) = &l.title { t } else { "" };
        format!("{harness} {} {title}", self.short(l.folder.as_deref().unwrap_or_default())).to_lowercase()
    }

    fn short(&self, folder: &str) -> String {
        match folder.strip_prefix(&self.home) {
            Some(rest) if !self.home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("~{rest}"),
            _ => folder.to_owned(),
        }
    }

    /// Add sessions. Returns them, newest first, for their folders and titles to be read.
    pub fn add(&mut self, found: Vec<Session>) -> Vec<Unread> {
        let mut unread: Vec<(f64, Unread)> = Vec::with_capacity(found.len());
        for session in found {
            let name: Arc<str> = session.path.as_str().into();
            if self.at.contains_key(&name) {
                continue;
            }
            unread.push((session.modified, (Arc::clone(&name), session.title.clone())));
            let key = self.key(session.harness, &Label::default());
            self.at.insert(Arc::clone(&name), usize::MAX);
            self.items.push(Item { session, name, label: Label::default(), key });
        }
        self.items.sort_by(|a, b| b.session.modified.total_cmp(&a.session.modified).then_with(|| a.name.cmp(&b.name)));
        for (i, item) in self.items.iter().enumerate() {
            if let Some(at) = self.at.get_mut(&item.name) {
                *at = i;
            }
        }
        self.sift();
        unread.sort_by(|a, b| b.0.total_cmp(&a.0));
        unread.into_iter().map(|u| u.1).collect()
    }

    pub fn label(&mut self, labels: Vec<(Arc<str>, Label)>) {
        for (name, label) in labels {
            let Some(&i) = self.at.get(&name) else { continue };
            let key = self.key(self.items[i].session.harness, &label);
            self.read += usize::from(self.items[i].label.title == Title::Unread);
            (self.items[i].label, self.items[i].key) = (label, key);
        }
        if !self.filter.is_empty() {
            self.sift();
        }
    }

    /// Work out which items the filter leaves: the ones with every word of it, in any place.
    fn sift(&mut self) {
        let filter = self.filter.to_lowercase();
        let mut words: Vec<Finder> = filter.split_whitespace().map(Finder::new).collect();
        words.sort_by_key(|w| std::cmp::Reverse(w.needle().len()));
        let fits = |i: &Item| words.iter().all(|w| w.find(i.key.as_bytes()).is_some());
        self.shown.clear();
        let shown = self.items.iter().enumerate().filter(|(_, i)| words.is_empty() || fits(i));
        self.shown.extend(shown.filter_map(|(n, _)| u32::try_from(n).ok()));
        let there = self.position().is_some();
        if !there && !self.filter.is_empty() || self.picked.is_none() {
            self.picked = None;
        }
        self.keep_in_sight();
    }

    pub fn set_filter(&mut self, filter: String) {
        if filter != self.filter {
            self.filter = filter;
            self.top = 0;
            self.sift();
        }
    }

    /// Where the picked session is among the shown ones.
    fn position(&self) -> Option<usize> {
        let i = u32::try_from(*self.at.get(self.picked.as_ref()?)?).ok()?;
        self.shown.binary_search(&i).ok()
    }

    /// The picked session: the first one until another is picked.
    #[must_use]
    pub fn picked(&self) -> Option<(&Arc<str>, &'static str)> {
        let i = *self.shown.get(self.position().unwrap_or(0))?;
        let item = &self.items[i as usize];
        Some((&item.name, item.session.harness))
    }

    fn keep_in_sight(&mut self) {
        let at = self.position().unwrap_or(0);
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
        if let Some(i) = self.shown.get(at.min(self.shown.len().saturating_sub(1))) {
            // At the top nothing is held on to: the newest session is picked, whichever that is.
            self.picked = (at > 0).then(|| Arc::clone(&self.items[*i as usize].name));
        }
        self.keep_in_sight();
    }

    pub fn step(&mut self, by: isize) {
        self.pick(self.position().unwrap_or(0).saturating_add_signed(by));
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

    fn on_screen(&self) -> impl Iterator<Item = (usize, &Item)> {
        let rows = self.shown.iter().enumerate().skip(self.top).take(self.height);
        rows.map(|(n, i)| (n, &self.items[*i as usize]))
    }

    /// The sessions on the screen that nobody has read, the first one last.
    #[must_use]
    pub fn unread(&self) -> Vec<Unread> {
        let unread = self.on_screen().filter(|(_, i)| i.label.title == Title::Unread);
        let mut out: Vec<_> = unread.map(|(_, i)| (Arc::clone(&i.name), i.session.title.clone())).collect();
        out.reverse();
        out
    }

    /// One row for each session on the screen.
    #[must_use]
    pub fn rows(&self, now: f64, width: usize, column: usize, has_focus: bool, colour: bool) -> Vec<Arc<str>> {
        let picked = self.position().unwrap_or(0);
        let folder_width = (width * 3 / 10).clamp(8, 28);
        let row = |(n, i): (usize, &Item)| {
            let base = match () {
                () if n != picked => Style::PLAIN,
                () if has_focus => Style::REVERSE,
                () => Style::BOLD,
            };
            let mut t = Text::new();
            t.add(base, " ");
            t.add_cell(base.and(Style::DIM), &sources::age(now, i.session.modified), 5);
            t.add_cell(base.and(Style::CODE), agent(i.session.harness), 9);
            let folder = self.short(i.label.folder.as_deref().unwrap_or_default());
            // the end of a folder's name says more than its start
            let long = folder.chars().count().saturating_sub(folder_width - 1);
            let folder =
                if long > 0 { format!("…{}", folder.chars().skip(long + 1).collect::<String>()) } else { folder };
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
        self.on_screen().map(row).collect()
    }
}
