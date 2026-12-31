//! The reader: the part of a session that is loaded, laid out in lines, and where in it the screen is.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::{Bound, Range};
use std::sync::Arc;

use ct_core::scan::Raw;
use ct_core::trace::how_big;
use ct_core::view::{Event, Kind, main_argument};

use super::search::Query;
use super::session::{Row, Trouble, by_harness};
use super::text::{Style, Text, lines};
use super::work::{Answer, Ask, Far, Summary, Thing};

/// What is known of a call's result when it isn't among the rows that are loaded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Outcome {
    #[default]
    Nothing,
    /// Not all of the session has been looked through.
    Pairing,
    NotYet,
    Elsewhere,
}

/// How an event is shown now. When this is the same, so are its lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Look {
    /// Say who is speaking.
    named: bool,
    /// It is shown with the call it belongs to.
    hidden: bool,
    open: bool,
    /// The result that is shown with this call.
    result: Option<Thing>,
    far: Outcome,
}

struct Line {
    event: usize,
    bytes: Arc<str>,
    /// What is looked for is in it.
    found: bool,
}

struct Entry {
    row: Row,
    looks: Vec<Look>,
    lines: Vec<Line>,
    /// How much of each text has been read.
    most: usize,
}

/// Something that is looked for in the open session.
struct Search {
    words: String,
    query: Arc<Query>,
    hits: BTreeSet<Thing>,
    /// How much hasn't been looked through.
    left: u64,
    /// Where to go when it is known: on, or back. The first way is back from where the screen was.
    want: Option<bool>,
    /// The hit gone to last, and what shows it.
    at: Option<(Thing, Thing)>,
}

/// Whether a session is shown as it was written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Version {
    #[default]
    Raw,
    /// It is being cleaned, and this is what is done.
    Cleaning(String),
    Cleaned(Summary),
}

/// A place for rows of text on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Area {
    pub column: usize,
    pub width: usize,
    pub height: usize,
}

#[derive(Default)]
pub struct Pane {
    turn: u64,
    /// The session that is open, and its agent.
    pub name: Option<Arc<str>>,
    agent: String,
    pub trouble: Option<String>,
    version: Version,
    loading: bool,
    entries: VecDeque<Entry>,
    /// The part of the session that entries cover, and all of it.
    start: u64,
    end: u64,
    size: u64,
    waiting_before: bool,
    waiting_after: bool,
    /// Things opened, and calls and long texts that were asked for in full.
    open: HashSet<Thing>,
    area: Area,
    colour: bool,
    /// Where each entry's lines start, counted from the first line that is loaded.
    offsets: Vec<usize>,
    /// Everything shown, and its lines.
    things: Vec<(Thing, Range<usize>)>,
    top: usize,
    /// Stay at the end.
    stick: bool,
    picked: Option<Thing>,
    /// Results that aren't loaded, by their calls, and the calls that were asked about.
    found: HashMap<Thing, Far>,
    asked: HashSet<Thing>,
    /// Where every row starts, once that is known.
    starts: Vec<u64>,
    /// How many things were added below since the end was last on the screen.
    new: usize,
    pub gone: bool,
    /// The file is another now, and what is shown is being read again.
    renewing: bool,
    /// Looking for what the person said, and the keys for more of that pressed since.
    seeking: bool,
    seek_next: VecDeque<bool>,
    search: Option<Search>,
    /// What to look for as soon as the session is there.
    then: Option<String>,
    /// The number of the search, so that what an earlier one finds isn't taken for its own.
    searches: u64,
    /// The hit to go to, once its row is loaded, and whether that was asked for.
    goal: Option<(Thing, bool)>,
    /// Said at the bottom until the next key.
    pub said: Option<String>,
    pub asks: Vec<Ask>,
}

const GUTTER: usize = 2;
const MORE: usize = 1024 * 1024;

impl Pane {
    #[must_use]
    pub fn new(colour: bool) -> Self {
        Pane { colour, ..Pane::default() }
    }

    /// Show a session from its end.
    pub fn open(&mut self, name: &Arc<str>, agent: &str) {
        let (area, colour, turn, searches) = (self.area, self.colour, self.turn + 1, self.searches);
        *self =
            Pane { searches, area, colour, turn, name: Some(Arc::clone(name)), agent: agent.into(), ..Pane::default() };
        (self.loading, self.stick) = (true, true);
        self.asks.push(Ask::Open { turn, name: Arc::clone(name) });
    }

    /// Show the session as it would be shared, or as it was written again. Until it is cleaned, nothing of it is shown.
    pub fn clean(&mut self) {
        let Some(name) = self.name.clone() else { return };
        let (raw, agent) = (self.version == Version::Raw, std::mem::take(&mut self.agent));
        self.open(&name, &agent);
        if raw {
            self.asks.pop();
            self.asks.push(Ask::Clean { turn: self.turn, name });
            self.version = Version::Cleaning("cleaning this session".into());
        }
    }

    /// What cleaning did to what is shown. None when it is shown as it was written.
    #[must_use]
    pub fn cleaned(&self) -> Option<&Summary> {
        match &self.version {
            Version::Cleaned(s) => Some(s),
            _ => None,
        }
    }

    /// A bug showed while this session was on the screen: it isn't shown any more. False when there was none.
    pub fn broke(&mut self, why: String) -> bool {
        let Some(name) = self.name.clone() else { return false };
        self.close();
        (self.name, self.trouble) = (Some(name), Some(why));
        true
    }

    pub fn close(&mut self) {
        let (area, colour, turn, searches) = (self.area, self.colour, self.turn + 1, self.searches);
        *self = Pane { searches, area, colour, turn, ..Pane::default() };
    }

    /// Lay it out for a place on the screen.
    pub fn place(&mut self, area: Area) {
        if area != self.area {
            let anchor = self.anchor();
            let again = (area.width, area.column) != (self.area.width, self.area.column);
            self.area = area;
            if again {
                for e in &mut self.entries {
                    e.looks.clear();
                }
            }
            self.lay_out(anchor);
        }
        self.ask();
    }

    fn total(&self) -> usize {
        self.offsets.last().copied().unwrap_or(0)
    }

    fn lowest_top(&self) -> usize {
        self.total().saturating_sub(self.area.height)
    }

    /// The line at the top: its entry's start, and which line of the entry it is.
    fn anchor(&self) -> Option<(u64, usize)> {
        let i = self.offsets.partition_point(|o| *o <= self.top).checked_sub(1)?;
        Some((self.entries.get(i)?.row.start, self.top - self.offsets[i]))
    }

    /// Lay out what has changed, and keep the line at the top where it is.
    fn lay_out(&mut self, anchor: Option<(u64, usize)>) {
        let looks = self.looks();
        self.offsets.clear();
        self.things.clear();
        let mut at = 0;
        for (i, looks) in looks.into_iter().enumerate() {
            if self.entries[i].looks != looks || looks.is_empty() {
                let lines = self.draw(i, &looks);
                (self.entries[i].looks, self.entries[i].lines) = (looks, lines);
            }
            self.offsets.push(at);
            let e = &self.entries[i];
            for (n, l) in e.lines.iter().enumerate() {
                let thing = (e.row.start, l.event);
                match self.things.last_mut() {
                    Some((last, lines)) if *last == thing => lines.end = at + n + 1,
                    _ => self.things.push((thing, at + n..at + n + 1)),
                }
            }
            at += e.lines.len();
        }
        self.offsets.push(at);
        if let Some((start, line)) = anchor
            && let Ok(i) = self.entries.binary_search_by_key(&start, |e| e.row.start)
        {
            self.top = self.offsets[i] + line.min(self.entries[i].lines.len().saturating_sub(1));
        }
        self.top = if self.stick { self.lowest_top() } else { self.top.min(self.lowest_top()) };
        if !self.picked_in_sight() {
            self.pick_on_screen(self.stick);
        }
    }

    /// How everything is shown, which depends on what stands before it and after it.
    fn looks(&self) -> Vec<Vec<Look>> {
        let mut out: Vec<Vec<Look>> = Vec::with_capacity(self.entries.len());
        // calls that have no result yet: the last one with an id is the one a result is for
        let mut calls: HashMap<&str, (usize, usize)> = HashMap::new();
        let mut speaker = None;
        for (i, e) in self.entries.iter().enumerate() {
            let mut looks = Vec::with_capacity(e.row.events.len().max(1));
            for (n, ev) in e.row.events.iter().enumerate() {
                let mut look = Look { open: self.open.contains(&(e.row.start, n)), ..Look::default() };
                match ev.kind {
                    Kind::Call if !ev.call.is_empty() => {
                        look.far = match self.found.get(&(e.row.start, n)) {
                            None => Outcome::Pairing,
                            Some(Far::NotYet) => Outcome::NotYet,
                            Some(Far::Here(_)) => Outcome::Elsewhere,
                            Some(Far::Unknown) => Outcome::Nothing,
                        };
                        calls.insert(&ev.call, (i, n));
                    }
                    Kind::Result => {
                        if let Some((ci, cn)) = calls.remove(ev.call.as_str()) {
                            look.hidden = true;
                            let call = if ci == i { &mut looks } else { &mut out[ci] };
                            let call: &mut Look = &mut call[cn];
                            (call.result, call.far) = (Some((e.row.start, n)), Outcome::Nothing);
                            call.open |= self.open.contains(&(e.row.start, n));
                        }
                    }
                    Kind::User | Kind::Assistant if !by_harness(ev) => {
                        look.named = speaker != Some(ev.kind) || ev.kind == Kind::User;
                        speaker = Some(ev.kind);
                    }
                    _ => {}
                }
                looks.push(look);
            }
            if looks.is_empty() {
                looks.push(Look::default()); // so that it isn't laid out again each time
            }
            out.push(looks);
        }
        out
    }

    fn event(&self, thing: Thing) -> Option<&Event> {
        let i = self.entries.binary_search_by_key(&thing.0, |e| e.row.start).ok()?;
        self.entries[i].row.events.get(thing.1)
    }

    fn draw(&self, i: usize, looks: &[Look]) -> Vec<Line> {
        let row = &self.entries[i].row;
        let mut d = Draw {
            column: self.area.column + GUTTER,
            width: self.area.width.saturating_sub(GUTTER).max(2),
            colour: self.colour,
            event: 0,
            query: self.search.as_ref().map(|s| &*s.query),
            out: vec![],
        };
        for (n, (e, look)) in row.events.iter().zip(looks).enumerate() {
            d.event = n;
            let known = if e.text.len() < row_len(row) && e.cut { row_len(row) } else { 0 };
            match e.kind {
                _ if look.hidden => {}
                Kind::User | Kind::Assistant if !by_harness(e) => d.message(e, look, &self.agent, known),
                Kind::Call => {
                    let far = match self.found.get(&(row.start, n)) {
                        Some(Far::Here(e)) if look.far == Outcome::Elsewhere => Some(&**e),
                        _ => None,
                    };
                    d.call(e, look, look.result.and_then(|r| self.event(r)).or(far));
                }
                Kind::Result => d.folded("result", e, look, if e.failed { Style::BAD } else { Style::DIM }),
                Kind::Thinking => d.folded("thinking", e, look, Style::DIM),
                Kind::Summary => d.folded("summary of what came before", e, look, Style::DIM),
                _ => d.folded("from the harness", e, look, Style::DIM),
            }
        }
        match row.trouble {
            Some(Trouble::NotJson) => {
                d.line(Style::BAD, &format!("a row that isn't JSON, {}", how_big(row_len(row) as u64)));
            }
            Some(Trouble::Unterminated) => d.line(Style::DIM, "unterminated: the last row has no line end"),
            None => {}
        }
        d.out
    }

    /// An answer from the reader's thread.
    pub fn answer(&mut self, turn: u64, answer: Answer) {
        if turn != self.turn {
            return;
        }
        let entry = |row| Entry { row, looks: vec![], lines: vec![], most: super::session::FIRST };
        let mut anchor = self.anchor();
        let was_mine = matches!(answer, Answer::Mine(Some(_)));
        let is_whole = matches!(answer, Answer::Fresh { .. } | Answer::Again { .. } | Answer::Mine(Some(_)));
        if is_whole {
            (self.renewing, self.waiting_before, self.waiting_after, self.trouble) = (false, false, false, None);
        }
        let of_rows = matches!(answer, Answer::Before(_) | Answer::After(_) | Answer::Row(_) | Answer::Loose(_));
        if of_rows && (self.renewing || self.loading) {
            return; // of the file as it was
        }
        match answer {
            Answer::Failed(why) => {
                (self.trouble, self.loading) = (Some(why), false);
                return;
            }
            Answer::Busy(what) => {
                self.version = Version::Cleaning(what);
                return;
            }
            Answer::Cleaned(summary) => {
                self.version = Version::Cleaned(summary);
                return;
            }
            Answer::Fresh { window, size, at_end } => {
                self.entries = window.rows.into_iter().map(entry).collect();
                (self.start, self.end, self.size) = (window.start, window.end, size.max(window.end));
                (self.loading, self.waiting_before, self.waiting_after) = (false, false, false);
                (self.stick, self.top, self.picked, anchor) = (at_end, 0, None, None);
            }
            Answer::Again { window, size } => {
                self.entries = window.rows.into_iter().map(entry).collect();
                (self.start, self.end, self.size, self.stick) = (window.start, window.end, size, false);
                if self.goal.is_some() {
                    (self.top, self.picked, anchor) = (0, None, None);
                }
            }
            Answer::Mine(None) => {
                self.seeking = false;
                self.seek_next.clear();
                self.said = Some("You said nothing further that way.".into());
                return;
            }
            Answer::Mine(Some(w)) => {
                self.entries = w.rows.into_iter().map(entry).collect();
                (self.start, self.end, self.size) = (w.start, w.end, self.size.max(w.end));
                (self.stick, self.top, anchor) = (false, 0, None);
                let row = self.entries.front().map(|e| &e.row);
                self.picked = row.and_then(|r| Some((r.start, r.events.iter().position(is_mine)?)));
            }
            Answer::Grown { size, starts, things } => {
                self.size = size;
                if !self.starts.is_empty() {
                    self.starts.extend(starts);
                }
                self.new += things;
                // a result may have come
                let found = &self.found;
                self.asked.retain(|t| !matches!(found.get(t), Some(Far::NotYet)));
                return self.ask();
            }
            Answer::Changed { size, things } => {
                self.found.clear();
                self.asked.clear();
                self.new += things;
                (self.size, self.renewing) = (size, true);
                (self.waiting_before, self.waiting_after, self.seeking) = (false, false, false);
                self.seek_next.clear();
                let turn = self.turn;
                self.asks.push(match anchor.filter(|_| !self.stick) {
                    Some((at, _)) => Ask::Again { turn, at },
                    None => Ask::Tail { turn },
                });
                self.search_again();
                return;
            }
            Answer::Hits { search, hits, left } => {
                if search == self.searches {
                    self.take_hits(hits, left);
                }
                return;
            }
            Answer::Loose(row) => {
                if row.start != self.end || self.end < self.size {
                    return;
                }
                self.drop_loose();
                self.entries.push_back(entry(row));
            }
            Answer::Indexed(starts) => {
                self.starts = starts;
                return;
            }
            Answer::Results(all) => self.found.extend(all),
            Answer::Gone(gone) => {
                self.gone = gone;
                return;
            }
            Answer::Other { size } => {
                self.found.clear();
                self.asked.clear();
                self.starts.clear();
                (self.size, self.new, self.gone, self.renewing) = (size, 0, false, true);
                (self.waiting_before, self.waiting_after, self.seeking) = (false, false, false);
                self.seek_next.clear();
                let turn = self.turn;
                self.asks.push(match anchor.filter(|_| !self.stick) {
                    Some((at, _)) => Ask::Again { turn, at },
                    None => Ask::Tail { turn },
                });
                self.search_again();
                return;
            }
            Answer::Before(w) => {
                self.waiting_before = false;
                if w.end != self.start {
                    return;
                }
                self.start = w.start;
                for r in w.rows.into_iter().rev() {
                    self.entries.push_front(entry(r));
                }
            }
            Answer::After(w) => {
                self.waiting_after = false;
                if w.start != self.end {
                    return;
                }
                self.drop_loose();
                self.end = w.end;
                self.entries.extend(w.rows.into_iter().map(entry));
            }
            Answer::Row(row) => {
                if let Ok(i) = self.entries.binary_search_by_key(&row.start, |e| e.row.start) {
                    self.entries[i].row = row;
                    self.entries[i].looks.clear();
                    // a call shows its result's text
                    for e in &mut self.entries {
                        if e.looks.iter().any(|l| l.open && l.result.is_some()) {
                            e.looks.clear();
                        }
                    }
                }
            }
        }
        self.trim();
        self.lay_out(anchor);
        self.ask();
        self.reach_goal();
        if is_whole && let Some(words) = self.then.take() {
            self.search_for(&words);
        }
        if was_mine {
            self.seeking = false;
            while !self.seeking
                && let Some(down) = self.seek_next.pop_front()
            {
                self.mine(down);
            }
        }
    }

    /// A last row without a line end is only shown until there is more.
    fn drop_loose(&mut self) {
        if self.entries.back().is_some_and(|e| e.row.trouble == Some(Trouble::Unterminated)) {
            self.entries.pop_back();
        }
    }

    /// Ask for the results of the calls on the screen and near it that aren't known.
    fn ask_results(&mut self) {
        let (from, to) = (self.top.saturating_sub(self.area.height), self.top + 2 * self.area.height);
        let first = self.things.partition_point(|t| t.1.end <= from);
        let mut calls = vec![];
        for (thing, _) in self.things[first..].iter().take_while(|t| t.1.start < to) {
            let Ok(i) = self.entries.binary_search_by_key(&thing.0, |e| e.row.start) else { continue };
            let e = &self.entries[i];
            let open = e.looks.get(thing.1).is_some_and(|l| matches!(l.far, Outcome::Pairing | Outcome::NotYet));
            if open && !self.asked.contains(thing) {
                calls.extend(e.row.events.get(thing.1).map(|e| (*thing, e.call.clone())));
            }
        }
        if !calls.is_empty() {
            self.asked.extend(calls.iter().map(|c| c.0));
            self.asks.push(Ask::Results { turn: self.turn, calls });
        }
    }

    /// Ask for what is next to the screen, and is neither loaded nor asked for.
    fn ask(&mut self) {
        if self.stick {
            self.new = 0;
        }
        if self.loading || self.renewing || self.name.is_none() || self.trouble.is_some() {
            return;
        }
        let (turn, near) = (self.turn, 2 * self.area.height);
        if self.top < near && self.start > 0 && !self.waiting_before {
            self.waiting_before = true;
            self.asks.push(Ask::Before { turn, at: self.start });
        }
        if self.total() < self.top + self.area.height + near && self.end < self.size && !self.waiting_after {
            self.waiting_after = true;
            self.asks.push(Ask::After { turn, at: self.end });
        }
        self.ask_results();
    }

    /// Let go of what is far from the screen.
    fn trim(&mut self) {
        const FEW: usize = 200;
        let far = 12 * self.area.height.max(10);
        if self.offsets.len() < 2 || self.entries.len() <= FEW {
            return;
        }
        // offsets are from before the last change, which only makes this keep a little more
        let known = self.offsets.len() - 1;
        if !self.waiting_before && self.top > far {
            let n =
                self.offsets.partition_point(|o| *o + far < self.top).saturating_sub(1).min(self.entries.len() - FEW);
            if n > 0 && self.entries[0].row.start == self.start && known <= self.entries.len() {
                self.entries.drain(..n);
                self.start = self.entries[0].row.start;
                let gone = self.offsets[n];
                self.offsets.drain(..n);
                for o in &mut self.offsets {
                    *o -= gone;
                }
                self.top -= gone;
            }
        }
        let bottom = self.top + self.area.height + far;
        let keep = self.offsets.partition_point(|o| *o < bottom).max(FEW);
        if !self.waiting_after && !self.stick && keep < self.entries.len() && known == self.entries.len() {
            self.entries.truncate(keep);
            self.end = self.entries.back().map_or(self.start, |e| e.row.end);
        }
    }

    // Moving

    fn picked_at(&self) -> Option<usize> {
        let picked = self.picked?;
        self.things.binary_search_by_key(&picked, |t| t.0).ok()
    }

    fn picked_in_sight(&self) -> bool {
        let bottom = self.top + self.area.height;
        self.picked_at().is_some_and(|i| self.things[i].1.start < bottom && self.things[i].1.end > self.top)
    }

    /// Pick the first thing that starts on the screen, or the last.
    fn pick_on_screen(&mut self, last: bool) {
        let bottom = self.top + self.area.height;
        let mut on = self.things.iter().filter(|(_, l)| l.start < bottom && l.end > self.top);
        let found = if last { on.next_back() } else { on.clone().find(|(_, l)| l.start >= self.top).or(on.next()) };
        self.picked = found.map(|t| t.0);
    }

    /// Scroll by lines, and keep something picked that is on the screen.
    pub fn scroll(&mut self, by: isize) {
        let to = self.top.saturating_add_signed(by).min(self.lowest_top());
        self.stick = to == self.lowest_top() && (self.end >= self.size || (self.stick && by >= 0));
        self.top = to;
        if !self.picked_in_sight() {
            self.pick_on_screen(by < 0);
        }
        self.ask();
    }

    pub fn page(&mut self, by: isize) {
        let rows = isize::try_from(self.area.height.saturating_sub(2).max(1)).unwrap_or(1);
        self.scroll(by * rows);
    }

    /// To the next thing, or on through one that is longer than the screen.
    pub fn step(&mut self, down: bool) {
        let Some(i) = self.picked_at() else {
            return self.scroll(if down { 1 } else { -1 });
        };
        let (bottom, here) = (self.top + self.area.height, self.things[i].1.clone());
        if down {
            if here.end > bottom {
                return self.scroll(1);
            }
            let Some((next, lines)) = self.things.get(i + 1).cloned() else { return self.scroll(1) };
            self.picked = Some(next);
            // all of it if it fits, else from its start
            let by = lines.end.saturating_sub(bottom).min(lines.start.saturating_sub(self.top));
            self.scroll(by.try_into().unwrap_or(0));
        } else {
            if here.start < self.top {
                return self.scroll(-1);
            }
            let Some(before) = i.checked_sub(1) else { return self.scroll(-1) };
            let (next, lines) = self.things[before].clone();
            self.picked = Some(next);
            let by = self.top.saturating_sub(lines.start);
            let by = by.min(self.top.saturating_sub(lines.end.saturating_sub(self.area.height)));
            self.scroll(-by.try_into().unwrap_or(0));
        }
    }

    /// To the first row of the session, or the last.
    pub fn end(&mut self, last: bool) {
        if self.name.is_none() || self.loading {
            return;
        }
        let turn = self.turn;
        if last && self.end >= self.size {
            self.top = self.lowest_top();
            self.stick = true;
            self.pick_on_screen(true);
        } else if !last && self.start == 0 {
            (self.top, self.stick) = (0, self.lowest_top() == 0);
            self.pick_on_screen(false);
        } else {
            self.asks.push(if last { Ask::Tail { turn } } else { Ask::Head { turn } });
        }
        self.ask();
    }

    /// Go to the end and stay there, or hold still if that is so.
    pub fn follow(&mut self) {
        if self.stick {
            self.stick = false;
        } else {
            self.end(true);
        }
    }

    /// To the next thing the person said, or the one before.
    pub fn mine(&mut self, down: bool) {
        if self.name.is_none() || self.loading || self.renewing {
            return;
        }
        if self.seeking {
            self.seek_next.push_back(down);
            return;
        }
        let at = self.picked_at().unwrap_or(0);
        let said = |t: &&(Thing, Range<usize>)| self.event(t.0).is_some_and(is_mine);
        let next = if down {
            self.things.iter().skip(at + 1).find(said)
        } else {
            self.things[..at.min(self.things.len())].iter().rfind(said)
        };
        let turn = self.turn;
        if let Some((thing, lines)) = next.cloned() {
            (self.picked, self.stick) = (Some(thing), false);
            self.top = lines.start.min(self.lowest_top());
            self.scroll(0);
        } else if down && self.end < self.size {
            self.seeking = true;
            self.asks.push(Ask::Mine { turn, at: self.end, down });
        } else if !down && self.start > 0 {
            self.seeking = true;
            self.asks.push(Ask::Mine { turn, at: self.start, down });
        } else {
            self.said = Some("You said nothing further that way.".into());
        }
    }

    /// Look for words in the session that is being opened, once it is there.
    pub fn look_for(&mut self, words: &str) {
        self.then = Some(words.into());
    }

    /// Look for words in the whole session, and go to where they are: from here back, or else on.
    pub fn search_for(&mut self, words: &str) {
        let Some(query) = Query::new(words).map(Arc::new) else { return self.stop_search() };
        if self.name.is_none() || self.loading {
            return;
        }
        self.search =
            Some(Search { words: words.into(), query, hits: BTreeSet::new(), left: 1, want: Some(false), at: None });
        self.search_again();
        self.draw_again();
    }

    pub fn stop_search(&mut self) {
        if self.search.take().is_some() {
            self.searches += 1;
            self.goal = None;
            self.asks.push(Ask::Search { turn: self.turn, search: self.searches, query: None });
            self.draw_again();
        }
    }

    #[must_use]
    pub fn searches(&self) -> bool {
        self.search.is_some()
    }

    fn search_again(&mut self) {
        let Some(s) = &mut self.search else { return };
        self.searches += 1;
        s.hits.clear();
        s.left = self.size.max(1);
        let query = Some(Arc::clone(&s.query));
        self.asks.push(Ask::Search { turn: self.turn, search: self.searches, query });
    }

    fn draw_again(&mut self) {
        for e in &mut self.entries {
            e.looks.clear();
        }
        let anchor = self.anchor();
        self.lay_out(anchor);
    }

    fn take_hits(&mut self, hits: Vec<Thing>, left: Option<u64>) {
        let Some(s) = &mut self.search else { return };
        s.hits.extend(hits);
        s.left = left.unwrap_or(s.left);
        if let Some(on) = s.want {
            self.go_to_hit(on);
        }
    }

    /// To the next place that has what is looked for, or the one before.
    pub fn next_hit(&mut self, on: bool) {
        if self.search.is_some() {
            self.go_to_hit(on);
        } else {
            self.said = Some("Nothing is looked for. / looks for something.".into());
        }
    }

    fn go_to_hit(&mut self, on: bool) {
        let picked = self.picked.unwrap_or((self.start, 0));
        let Some(s) = &mut self.search else { return };
        let first = s.at.is_none();
        // from the hit that was gone to last, if that is where the person still is
        let here = s.at.filter(|(_, shown)| *shown == picked).map(|(hit, _)| hit);
        let next = match (on, here) {
            (true, h) => s.hits.range((Bound::Excluded(h.unwrap_or(picked)), Bound::Unbounded)).next(),
            (false, Some(h)) => s.hits.range(..h).next_back(),
            // the first one may be right here
            (false, None) => s.hits.range(..=picked).next_back(),
        };
        // the first search goes back, and then on
        let next = next.or(s.hits.first().filter(|_| first && s.left == 0)).copied();
        s.want = None;
        if let Some(hit) = next {
            self.goal = Some((hit, false));
            self.reach_goal();
        } else if s.left > 0 {
            s.want = Some(on);
        } else {
            let what = if s.hits.is_empty() { "It isn't in this session." } else { "That is the last place it is in." };
            self.said = Some(what.into());
        }
    }

    /// Show the hit that is to be gone to, or ask for what that needs.
    fn reach_goal(&mut self) {
        let Some((hit, asked)) = self.goal.filter(|_| !self.renewing && !self.loading) else { return };
        let Ok(i) = self.entries.binary_search_by_key(&hit.0, |e| e.row.start) else {
            if !asked {
                self.goal = Some((hit, true));
                self.stick = false;
                self.asks.push(Ask::Again { turn: self.turn, at: hit.0 });
            }
            return;
        };
        if i == 0 && self.start > 0 && self.event(hit).is_some_and(|e| e.kind == Kind::Result) {
            return self.ask(); // what is before it may have its call, and is on its way
        }
        // a result is shown with its call
        let is_hidden = self.entries[i].looks.get(hit.1).is_some_and(|l| l.hidden);
        let call = |e: &Entry| Some((e.row.start, e.looks.iter().position(|l| l.result == Some(hit))?));
        let shown = if is_hidden { self.entries.iter().find_map(call).unwrap_or(hit) } else { hit };
        self.stick = false;
        if self.open.insert(shown) {
            let anchor = self.anchor();
            self.lay_out(anchor);
        }
        let Ok(at) = self.things.binary_search_by_key(&shown, |t| t.0) else {
            self.goal = None;
            return;
        };
        let lines = self.things[at].1.clone();
        let found = |line: &usize| {
            let e = self.offsets.partition_point(|o| o <= line) - 1;
            self.entries[e].lines[line - self.offsets[e]].found
        };
        let line = lines.clone().find(found);
        if line.is_none() && self.event(hit).is_some_and(|e| e.cut) {
            // it is further on in the text
            let e = &mut self.entries[i];
            e.most = if e.most < MORE { MORE } else { e.most * 4 };
            self.asks.push(Ask::More { turn: self.turn, start: hit.0, end: e.row.end, most: e.most });
            return;
        }
        self.goal = None;
        if let Some(s) = &mut self.search {
            s.at = Some((hit, shown));
        }
        self.picked = Some(shown);
        self.top = line.unwrap_or(lines.start).saturating_sub(self.area.height / 3).min(self.lowest_top());
        self.scroll(0);
    }

    /// What is looked for, which of the places it is in is shown, how many there are, and whether there may be more.
    #[must_use]
    pub fn found(&self) -> Option<(&str, usize, usize, bool)> {
        let s = self.search.as_ref()?;
        let at = s.at.map_or(0, |(hit, _)| s.hits.range(..=hit).count());
        Some((&s.words, at, s.hits.len(), s.left > 0))
    }

    /// How many rows there are, once that is known.
    #[must_use]
    pub fn count(&self) -> usize {
        self.starts.len()
    }

    #[must_use]
    pub fn new_below(&self) -> usize {
        self.new
    }

    #[must_use]
    pub fn follows(&self) -> bool {
        self.stick
    }

    /// Pick what is on a row of the screen.
    pub fn pick_row(&mut self, row: usize) {
        let line = self.top + row;
        if let Some((t, _)) = self.things.iter().find(|(_, l)| l.contains(&line)) {
            self.picked = Some(*t);
        }
    }

    /// Show all of what is picked, or fold it again. A text that isn't all here is read on first.
    pub fn toggle(&mut self) {
        let Some(thing) = self.picked else { return };
        let Some(e) = self.event(thing) else { return };
        let message = matches!(e.kind, Kind::User | Kind::Assistant) && !by_harness(e);
        let result = self.entries.iter().find(|e| e.row.start == thing.0).and_then(|e| e.looks.get(thing.1)?.result);
        let more: Vec<u64> = [Some(thing), result]
            .into_iter()
            .flatten()
            .filter(|t| self.event(*t).is_some_and(|e| e.cut))
            .map(|t| t.0)
            .collect();
        let open = self.open.contains(&thing) || result.is_some_and(|r| self.open.contains(&r));
        if open && more.is_empty() {
            self.close_thing(thing);
        } else if !message || !more.is_empty() {
            self.open.insert(thing);
        }
        for start in more {
            if let Ok(i) = self.entries.binary_search_by_key(&start, |e| e.row.start) {
                let e = &mut self.entries[i];
                e.most = if e.most < MORE { MORE } else { e.most + MORE };
                self.asks.push(Ask::More { turn: self.turn, start, end: e.row.end, most: e.most });
            }
        }
        let anchor = self.anchor();
        self.stick = false;
        self.lay_out(anchor);
        self.scroll(0);
    }

    /// Fold a thing, and with a call its result. False when it was folded.
    fn close_thing(&mut self, thing: Thing) -> bool {
        let entry = self.entries.binary_search_by_key(&thing.0, |e| e.row.start).ok();
        let result = entry.and_then(|i| self.entries[i].looks.get(thing.1)?.result);
        let was_open = result.is_some_and(|r| self.open.remove(&r));
        self.open.remove(&thing) || was_open
    }

    /// Fold what is picked, however much of it was read.
    pub fn fold(&mut self) {
        if let Some(thing) = self.picked
            && self.close_thing(thing)
        {
            let anchor = self.anchor();
            self.lay_out(anchor);
            if let Some(i) = self.picked_at() {
                self.top = self.top.min(self.things[i].1.start);
            }
            self.scroll(0);
        }
    }

    /// What the screen shows: for each row a mark for what is picked, and its bytes.
    pub fn rows(&self) -> impl Iterator<Item = (bool, Option<Arc<str>>)> + '_ {
        if !self.entries.is_empty() {
            crate::guard::trip("draw", self.name.as_deref().unwrap_or_default());
        }
        let mut i = self.offsets.partition_point(|o| *o <= self.top).saturating_sub(1);
        (self.top..self.top + self.area.height).map(move |line| {
            while self.offsets.get(i + 1).is_some_and(|next| *next <= line) {
                i += 1;
            }
            let Some(e) = self.entries.get(i) else { return (false, None) };
            let Some(l) = e.lines.get(line - self.offsets[i]) else { return (false, None) };
            (self.picked == Some((e.row.start, l.event)) && !l.bytes.is_empty(), Some(Arc::clone(&l.bytes)))
        })
    }

    /// What to say in place of rows, when there are none.
    #[must_use]
    pub fn note(&self) -> Option<&str> {
        match &self.trouble {
            Some(why) => Some(why),
            None if self.name.is_none() => Some("No session is open."),
            None if let Version::Cleaning(what) = &self.version => Some(what),
            None if self.loading || (self.renewing && self.entries.is_empty()) => Some("reading"),
            None if self.total() > 0 => None,
            None if self.start > 0 || self.end < self.size => Some("reading"),
            None => Some("Nothing has been said in this session yet."),
        }
    }

    /// How far down the screen is, of 100: the bytes above its last line's row, of all of them.
    #[must_use]
    pub fn percent(&self) -> Option<u64> {
        if self.size == 0 || self.total() == 0 {
            return None;
        }
        if self.top == 0 && self.start == 0 && self.total() > self.area.height {
            return Some(0);
        }
        let bottom = self.top + self.area.height;
        if bottom >= self.total() && self.end >= self.size {
            return Some(100);
        }
        let i = self.offsets.partition_point(|o| *o < bottom).saturating_sub(1);
        let at = self.entries.get(i).map_or(self.end, |e| e.row.start);
        if !self.starts.is_empty() {
            let row = self.starts.partition_point(|s| *s < at) as u64;
            return Some((row * 100 / self.starts.len() as u64).min(99));
        }
        Some((at.saturating_mul(100) / self.size).min(99))
    }
}

fn is_mine(e: &Event) -> bool {
    e.kind == Kind::User && !by_harness(e)
}

fn row_len(row: &Row) -> usize {
    usize::try_from(row.end - row.start).unwrap_or(usize::MAX)
}

/// The lines of one entry, being made.
struct Draw<'a> {
    column: usize,
    width: usize,
    colour: bool,
    event: usize,
    query: Option<&'a Query>,
    out: Vec<Line>,
}

/// 12:04, or 31 Dec 12:04 when it isn't today.
fn clock(time: f64) -> String {
    let Ok(at) = jiff::Timestamp::from_millisecond((time * 1000.0) as i64) else { return String::new() };
    let zone = jiff::tz::TimeZone::system();
    let (at, now) = (at.to_zoned(zone.clone()), jiff::Timestamp::now().to_zoned(zone));
    let how = if at.date() == now.date() {
        "%H:%M"
    } else if at.year() == now.year() {
        "%-d %b %H:%M"
    } else {
        "%-d %b %Y"
    };
    at.strftime(how).to_string()
}

fn took(seconds: f64) -> String {
    match seconds {
        s if s < 0.0 => String::new(),
        s if s < 9.95 => format!("{s:.1}s"),
        s if s < 60.0 => format!("{s:.0}s"),
        s if s < 3600.0 => format!("{}m {}s", s as u64 / 60, s as u64 % 60),
        s => format!("{}h {}m", s as u64 / 3600, s as u64 % 3600 / 60),
    }
}

impl Draw<'_> {
    fn push(&mut self, bytes: Arc<str>, found: bool) {
        self.out.push(Line { event: self.event, bytes, found });
    }

    fn mark(&self, t: &mut Text) {
        if let Some(q) = self.query {
            let places = q.places(t.as_str());
            t.mark(&places);
        }
    }

    /// One row, cut where it is too long.
    fn line(&mut self, style: Style, s: &str) {
        self.text(Text::of(style, s));
    }

    fn text(&mut self, t: Text) {
        let mut t = t.cut(self.width);
        self.mark(&mut t);
        self.push(t.line(self.column, self.colour), t.is_marked());
    }

    fn blank(&mut self) {
        self.push("".into(), false);
    }

    /// Text in as many rows as it takes, each a few columns in.
    fn wrapped(&mut self, mut t: Text, inset: usize) {
        self.mark(&mut t);
        let pad = " ".repeat(inset);
        for (b, found) in t.wrapped(self.width.saturating_sub(inset), self.column + inset, self.colour) {
            self.push(if inset == 0 { b } else { format!("{pad}{b}").into() }, found);
        }
    }

    fn body(&mut self, style: Style, s: &str, inset: usize) {
        for (line, goes_on) in lines(s) {
            let mut t = Text::of(style, line);
            if goes_on {
                t.add(Style::DIM, " (the line goes on)");
            }
            self.wrapped(t, inset);
        }
    }

    fn pictures(&mut self, e: &Event) {
        for p in &e.pictures {
            let kind = if p.kind.is_empty() { "picture" } else { &p.kind };
            let size = p.bytes.map(|n| format!(", {}", how_big(n as u64))).unwrap_or_default();
            self.line(Style::DIM, &format!("[{kind}{size}]"));
        }
    }

    fn rest(&mut self, e: &Event, known: usize) {
        if e.cut {
            let of = if known > 0 { format!(" of a row of {}", how_big(known as u64)) } else { String::new() };
            self.line(Style::DIM, &format!("… cut here{of}. enter reads on"));
        }
    }

    fn message(&mut self, e: &Event, look: &Look, agent: &str, known: usize) {
        self.blank();
        if look.named {
            let you = e.kind == Kind::User;
            let mut t = Text::new();
            let agent = if agent.is_empty() { "agent" } else { agent };
            t.add(if you { Style::ACCENT.and(Style::BOLD) } else { Style::BOLD }, if you { "you" } else { agent });
            if let Some(at) = e.time {
                t.add(Style::DIM, "  ").add(Style::DIM, &clock(at));
            }
            self.text(t);
        }
        self.markdown(e.text.trim_matches('\n'));
        self.pictures(e);
        self.rest(e, known);
    }

    /// Text with a light hand: headings, code, quotes and diffs. Every character of it stays.
    fn markdown(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        // the fence that is open, and whether it is a diff
        let mut fence: Option<(&str, bool)> = None;
        for (line, goes_on) in lines(s) {
            let bare = line.trim_start();
            let mut t = Text::new();
            let mark = ["```", "~~~"].into_iter().find(|m| bare.starts_with(m));
            match (fence, mark) {
                (Some((open, _)), Some(m)) if m == open && bare.trim_end() == m => {
                    fence = None;
                    t.add(Style::DIM, line);
                }
                (Some((_, diff)), _) => {
                    let style = match line.as_bytes().first() {
                        Some(b'+') if diff => Style::GOOD,
                        Some(b'-') if diff => Style::BAD,
                        _ => Style::CODE,
                    };
                    t.add(style, line);
                }
                (None, Some(m)) => {
                    fence = Some((m, bare[m.len()..].trim_start().starts_with("diff")));
                    t.add(Style::DIM, line);
                }
                (None, None) => {
                    let heading = bare.trim_start_matches('#').starts_with(' ') && bare.starts_with('#');
                    let style = match () {
                        () if heading => Style::BOLD,
                        () if bare.starts_with('>') => Style::DIM,
                        () => Style::PLAIN,
                    };
                    inline(&mut t, style, line);
                }
            }
            if goes_on {
                t.add(Style::DIM, " (the line goes on)");
            }
            self.wrapped(t, 0);
        }
    }

    /// Something that takes one line until it is opened.
    fn folded(&mut self, what: &str, e: &Event, look: &Look, style: Style) {
        let mut t = Text::new();
        t.add(Style::DIM, if look.open { "v " } else { "> " }).add(style, what);
        if !look.open {
            let first = e.text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
            t.add(Style::DIM, "  ").add(Style::DIM, ct_core::unicode::head(first.trim(), 400));
        }
        self.text(t);
        if look.open {
            self.body(Style::DIM, e.text.trim_matches('\n'), 2);
            self.rest(e, 0);
        }
        self.pictures(e);
    }

    /// A tool call in one line: its name, what it was mostly given, and how it went.
    fn call(&mut self, e: &Event, look: &Look, result: Option<&Event>) {
        let mut how = Text::new();
        if let Some(r) = result {
            let (style, word) = if r.failed { (Style::BAD, "failed") } else { (Style::GOOD, "ok") };
            how.add(style, word);
            if let (Some(a), Some(b)) = (e.time, r.time) {
                how.add(Style::DIM, " ").add(Style::DIM, &took(b - a));
            }
        }
        match look.far {
            Outcome::Pairing => drop(how.add(Style::DIM, "pairing")),
            Outcome::NotYet => drop(how.add(Style::DIM, "no result yet")),
            _ => {}
        }
        let input = Raw::of(e.text.as_bytes()).filter(|v| v.is_dict());
        let edit = input.and_then(|v| {
            let [old, new] = v.pick(["old_string", "new_string"]);
            (!e.cut).then_some((old?.string(), new?.string()))
        });
        let changed = edit.as_ref().map(|(old, new)| diff(old, new));
        let mut t = Text::new();
        t.add(Style::DIM, if look.open { "v " } else { "> " });
        t.add(Style::BOLD, if e.tool.is_empty() { "tool" } else { &e.tool }).add(Style::PLAIN, "  ");
        t.add(Style::PLAIN, &main_argument(&e.text));
        if let Some((_, old, new)) = &changed {
            t.add(Style::DIM, "  ").add(Style::GOOD, &format!("+{}", new.len()));
            t.add(Style::DIM, " ").add(Style::BAD, &format!("-{}", old.len()));
        }
        let (room, used) = (self.width, how.width());
        if used > 0 && room > used + 12 {
            // the outcome is at the right edge
            let left = room - used - 2;
            let mut t = t.cut(left);
            self.mark(&mut t);
            let found = t.is_marked();
            let gap = " ".repeat(left.saturating_sub(t.width()) + 2);
            t.add(Style::PLAIN, &gap);
            let bytes =
                format!("{}{}", t.line(self.column, self.colour), how.line(self.column + left + 2, self.colour));
            self.push(bytes.into(), found);
        } else {
            self.text(t);
        }
        if !look.open {
            return;
        }
        if let Some((_, old, new)) = changed {
            for l in old {
                self.wrapped(Text::of(Style::BAD, &format!("- {l}")), 2);
            }
            for l in new {
                self.wrapped(Text::of(Style::GOOD, &format!("+ {l}")), 2);
            }
        } else if let Some(v) = input {
            for (key, v) in v.entries() {
                let said = if v.is_str() { v.string() } else { String::from_utf8_lossy(v.source()).into_owned() };
                let mut t = Text::of(Style::DIM, &format!("{key}: "));
                if said.contains('\n') {
                    self.wrapped(t, 2);
                    self.body(Style::PLAIN, said.trim_end_matches('\n'), 4);
                } else {
                    t.add(Style::PLAIN, &said);
                    self.wrapped(t, 2);
                }
            }
        } else {
            self.body(Style::PLAIN, &e.text, 2);
        }
        self.rest(e, 0);
        if let Some(r) = result {
            self.line(Style::DIM, if r.failed { "  it failed:" } else { "  it gave:" });
            self.body(Style::DIM, r.text.trim_matches('\n'), 4);
            self.pictures(r);
            self.rest(r, 0);
        }
    }
}

/// What differs between two texts, without the lines they start and end with alike: how many those are at the
/// start, the old lines, the new ones.
fn diff(old: &str, new: &str) -> (usize, Vec<String>, Vec<String>) {
    let own = |s: &str| s.lines().map(str::to_owned).collect::<Vec<_>>();
    let (mut a, mut b) = (own(old), own(new));
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    a.truncate(a.len() - end);
    b.truncate(b.len() - end);
    (start, a.split_off(start), b.split_off(start))
}

/// `code` and **bold** within a line.
fn inline(t: &mut Text, base: Style, line: &str) {
    let mut rest = line;
    while let Some(i) = rest.find(['`', '*']) {
        let mark = if rest[i..].starts_with("**") { "**" } else { "`" };
        let from = i + mark.len();
        let end = rest[i..].starts_with(mark).then(|| rest[from..].find(mark)).flatten().filter(|n| *n > 0);
        let Some(end) = end.map(|n| from + n + mark.len()) else {
            let next = i + rest[i..].chars().next().map_or(1, char::len_utf8);
            // a run of them is no mark
            let next = next + rest[next..].len() - rest[next..].trim_start_matches(['`', '*']).len();
            t.add(base, &rest[..next]);
            rest = &rest[next..];
            continue;
        };
        t.add(base, &rest[..i]).add(base.and(if mark == "**" { Style::BOLD } else { Style::CODE }), &rest[i..end]);
        rest = &rest[end..];
    }
    t.add(base, rest);
}

#[cfg(test)]
mod tests {
    use super::super::work::Reader;
    use super::*;
    use std::io::Write;

    /// Whatever is pressed, the screen shows a stretch of the session with nothing missing and nothing twice, while
    /// rows are loaded and let go around it, and answers come late.
    #[test]
    fn the_screen_is_always_a_stretch_of_the_session() {
        let mut n = 11_u64;
        let mut next = |most: usize| {
            n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (n >> 33) as usize % most
        };
        let (mut f, mut want) = (tempfile::NamedTempFile::new().unwrap(), vec![]);
        let mut later = VecDeque::new();
        for m in 0..3400 {
            let lines: Vec<String> = (0..1 + next(7)).map(|l| format!("m{m}.{l}")).collect();
            let text = lines.join("\\n");
            let row = format!(
                "{{\"type\":\"user\",\"uuid\":\"u\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}\n"
            );
            // the last ones are added while it is read
            if m < 3000 {
                f.write_all(row.as_bytes()).unwrap();
            } else {
                later.push_back(row);
            }
            want.extend(lines);
        }
        let place: HashMap<&str, usize> = want.iter().enumerate().map(|(i, l)| (l.as_str(), i)).collect();
        let (mut pane, mut reader) = (Pane::new(false), Reader::default());
        pane.place(Area { column: 0, width: 40, height: 20 });
        pane.open(&f.path().to_str().unwrap().into(), "claude");
        let (mut most, mut seen) = (0, HashSet::new());
        for step in 0..9000 {
            if step % 20 == 7
                && let Some(row) = later.pop_front()
            {
                // in two writes, looked at in between
                let (a, b) = row.as_bytes().split_at(next(row.len()));
                for part in [a, b] {
                    f.write_all(part).unwrap();
                    if let Some((turn, answer)) = reader.look() {
                        pane.answer(turn, answer);
                    }
                }
            }
            while !pane.asks.is_empty() && (step < 5 || next(3) > 0) {
                for a in std::mem::take(&mut pane.asks) {
                    if let Some((turn, answer)) = reader.answer(a) {
                        pane.answer(turn, answer);
                    }
                }
            }
            most = most.max(pane.entries.len());
            let shown: Vec<usize> = pane
                .rows()
                .filter_map(|(_, b)| place.get(&*b?).copied())
                .inspect(|i| {
                    seen.insert(*i);
                })
                .collect();
            assert!(shown.windows(2).all(|w| w[1] == w[0] + 1), "step {step}: {shown:?}");
            assert!(step < 5 || !shown.is_empty(), "step {step}");
            assert!(
                step < 5
                    || pane
                        .picked_at()
                        .is_some_and(|i| pane.things[i].1.start < pane.top + 20 && pane.things[i].1.end > pane.top)
            );
            match next(1000) {
                0 => pane.end(true),
                1 => pane.end(false),
                2..10 => pane.place(Area { column: 0, width: 30 + next(20), height: 20 }),
                10..150 => pane.page(-1),
                150..600 => pane.page(1),
                600..700 => pane.scroll(3),
                700..800 => pane.scroll(-3),
                800..850 => pane.toggle(),
                850..920 => pane.step(false),
                _ => pane.step(true),
            }
        }
        // at the end, what is added is shown
        pane.end(true);
        f.write_all(later.drain(..).collect::<String>().as_bytes()).unwrap();
        for _ in 0..200 {
            if let Some((turn, answer)) = reader.look() {
                pane.answer(turn, answer);
            }
            for a in std::mem::take(&mut pane.asks) {
                if let Some((turn, answer)) = reader.answer(a) {
                    pane.answer(turn, answer);
                }
            }
        }
        let last = pane.rows().filter_map(|(_, b)| b).filter(|b| !b.is_empty()).last().unwrap();
        assert_eq!(*last, **want.last().unwrap());
        assert!(most < 1200, "{most} rows are held");
        assert!(seen.len() > want.len() / 4, "{} of {}", seen.len(), want.len());
    }

    #[test]
    fn what_changed() {
        let (at, old, new) = diff("a\nb\nc\nd", "a\nx\ny\nd");
        assert_eq!((at, old, new), (1, vec!["b".into(), "c".into()], vec!["x".to_owned(), "y".into()]));
        assert_eq!(diff("a\na", "a"), (1, vec!["a".into()], vec![]));
    }

    #[test]
    fn marks_in_a_line() {
        let shown = |s: &str| {
            let mut t = Text::new();
            inline(&mut t, Style::PLAIN, s);
            assert_eq!(t.as_str(), s);
            t.line(0, false).to_string()
        };
        assert_eq!(shown("a **b** c"), "a \x1b[0;1m**b**\x1b[0m c");
        for odd in ["**", "`", "a ** b", "****", "é*```é", "**é", "* a", "`a"] {
            shown(odd);
        }
    }
}
