//! One thread that is open.
//!
//! Everything is read from its rollout: the database lacks what was only a call and an output, as every command before
//! April 2026. The database gives the end of a large packed one at once, and all of a thread whose rollout is gone.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;

use super::db;
use super::items::Keep;
use super::rollout::{self, Lines};
use super::steps::Builder;
use crate::{Part, Result, SessionInfo, Source, Status, Step, Totals, Trace, Turn, What, Who};

/// A log of this size takes some 100 ms to read, and then its end is given first.
const LARGE: u64 = 12 << 20;
const LARGE_PACKED: u64 = 2 << 20;
/// How much of the end of a log, and how many items of the database, are given first.
const END: u64 = 2 << 20;
const LAST: usize = 200;

pub struct Thread {
    home: PathBuf,
    info: SessionInfo,
    path: Option<PathBuf>,
    who: Who,
    built: Builder,
    /// How far the log was read, and its size and time then.
    at: u64,
    seen: (u64, Option<SystemTime>),
    live: bool,
    /// When it was last asked whether the program is still there, or where the log has gone.
    looked: Instant,
    asked_for: HashSet<String>,
    state: Option<PathBuf>,
    history: Option<PathBuf>,
}

fn stamp(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()))
}

impl Thread {
    pub fn open(home: &Path, info: &SessionInfo) -> Result<Thread> {
        let path = rollout::find(home, &info.id, info.place.file.as_deref());
        let history = db::newest(home, "thread_history");
        if path.is_none() && history.is_none() {
            return Err("its log isn't there any more".into());
        }
        let mut info = info.clone();
        info.place.file.clone_from(&path);
        let who = if info.agent.is_some() || info.parent.is_some() { Who::Other } else { Who::Person };
        Ok(Thread {
            home: home.into(),
            info,
            path,
            who,
            built: Builder::new(who, Keep::Some),
            at: 0,
            seen: (0, None),
            live: false,
            looked: Instant::now(),
            asked_for: HashSet::new(),
            state: db::newest(home, "state"),
            history,
        })
    }

    fn know(&self, built: &mut Builder) {
        let Some(db) = self.state.as_deref().and_then(|p| db::open(p).ok()) else { return };
        built.know(db::around(&db, &self.info.id).unwrap_or_default());
    }

    /// The end, before all of it is read.
    fn end(&self) -> Option<Part> {
        let path = self.path.as_deref()?;
        let mut built = Builder::new(self.who, Keep::Some);
        self.know(&mut built);
        if rollout::packed(path) {
            if self.seen.0 < LARGE_PACKED {
                return None;
            }
            let db = db::open(self.history.as_deref()?).ok()?;
            let items = db::items(&db, &self.info.id, Some(LAST)).ok()?;
            items.iter().for_each(|i| built.stored(i));
            built.turns = stored_turns(&db, &self.info.id, &items, &built.steps);
        } else {
            if self.seen.0 < LARGE {
                return None;
            }
            let mut lines = Lines::open(path, self.seen.0 - END).ok()?;
            // The first one is only a piece.
            lines.skip();
            while let Some((at, line)) = lines.next() {
                built.line(at, line);
            }
        }
        let steps = std::mem::take(&mut built.steps);
        let turns = std::mem::take(&mut built.turns);
        (!steps.is_empty()).then(|| Part::End { turns: self.settle_turns(turns), steps: self.settle(steps) })
    }

    /// A thread whose log is gone, from the database alone.
    fn read_stored(&mut self) -> Result<Part> {
        let db = db::open(self.history.as_deref().ok_or("its log isn't there any more")?)?;
        let items = db::items(&db, &self.info.id, None)?;
        if items.is_empty() {
            return Err("its log isn't there any more, and the database has nothing of it".into());
        }
        items.iter().for_each(|i| self.built.stored(i));
        let steps = std::mem::take(&mut self.built.steps);
        let turns = stored_turns(&db, &self.info.id, &items, &steps);
        Ok(Part::All { turns: self.settle_turns(turns), steps: self.settle(steps), totals: Totals::default() })
    }

    /// Read what the log has more than was read of it.
    fn read_on(&mut self, path: &Path) -> Result<()> {
        let mut lines = Lines::open(path, self.at).map_err(|e| format!("{}: {e}", path.display()))?;
        while let Some((at, line)) = lines.next() {
            self.built.line(at, line);
        }
        self.at = lines.at;
        if lines.broken {
            self.built.cut_off("the rest of the log can't be unpacked");
        }
        Ok(())
    }

    /// Ask again who the agents are, when one was started that nobody knew.
    fn meet(&mut self) {
        let from = self.built.changed.min(self.built.steps.len());
        let new: Vec<String> = self.built.steps[from..]
            .iter()
            .filter_map(|s| match &s.what {
                What::Agent { verb, sessions, .. } if verb == "started" => sessions.first(),
                _ => None,
            })
            .filter(|id| !self.built.knows(id) && !self.asked_for.contains(*id))
            .cloned()
            .collect();
        if new.is_empty() {
            return;
        }
        self.asked_for.extend(new);
        let mut built = std::mem::take(&mut self.built);
        self.know(&mut built);
        built.name_agents(from);
        self.built = built;
    }

    /// Nothing is at work in a thread that isn't.
    fn settle(&self, mut steps: Vec<Step>) -> Vec<Step> {
        if !self.live {
            for s in steps.iter_mut().filter(|s| s.status == Status::Running) {
                s.status = Status::Interrupted;
            }
        }
        steps
    }

    fn settle_turns(&self, mut turns: Vec<Turn>) -> Vec<Turn> {
        if !self.live {
            for t in turns.iter_mut().filter(|t| t.status == Status::Running) {
                t.status = Status::Interrupted;
            }
        }
        turns
    }

    fn update_info(&mut self) {
        let (b, i) = (&self.built, &mut self.info);
        let fill = |to: &mut String, from: &String| {
            if !from.is_empty() {
                to.clone_from(from);
            }
        };
        fill(&mut i.model, &b.model);
        fill(&mut i.effort, &b.effort);
        if i.folder.is_empty() {
            fill(&mut i.folder, &b.folder);
        }
        if i.branch.is_empty() {
            fill(&mut i.branch, &b.branch);
        }
        i.tokens = b.tokens.or(i.tokens);
        i.bytes = self.seen.0;
        let time = self.seen.1.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs_f64());
        if self.live {
            i.updated = time.unwrap_or(i.updated);
            i.status = Status::Running;
        } else {
            i.status = b.turns.last().map_or(i.status, |t| match t.status {
                Status::Running => Status::Interrupted,
                s => s,
            });
        }
    }

    /// Read a step's records again with all of their texts.
    fn whole(&self, step: &Step) -> Result<(Option<Step>, Vec<String>)> {
        let mut built = Builder::new(self.who, Keep::All);
        self.know(&mut built);
        let lines = step.from.iter().filter_map(|s| match s {
            Source::Line { at, len } => Some((*at, *len)),
            Source::Item { .. } => None,
        });
        let lines: Vec<(u64, u64)> = lines.collect();
        if let (Some(path), false) = (&self.path, lines.is_empty()) {
            for (at, line) in rollout::some(path, lines).map_err(|e| e.to_string())? {
                built.line(at, line.trim_ascii_end());
            }
        }
        for s in &step.from {
            if let Source::Item { ordinal } = s {
                built.stored(&self.item(*ordinal)?);
            }
        }
        let same = |s: &&Step| std::mem::discriminant(&s.what) == std::mem::discriminant(&step.what);
        let found = built.steps.iter().find(|s| s.id == step.id).filter(same);
        let found = found.or_else(|| built.steps.iter().find(same)).cloned();
        let data = found.as_ref().and_then(|s| built.data.remove(&s.id)).unwrap_or_default();
        Ok((found, data))
    }

    fn item(&self, ordinal: i64) -> Result<db::Item> {
        let db = db::open(self.history.as_deref().ok_or("the database isn't there any more")?)?;
        db::item(&db, &self.info.id, ordinal)
    }

    fn more(&mut self, from: usize) -> Part {
        let from = from.min(self.built.steps.len());
        let steps = self.settle(self.built.steps[from..].to_vec());
        self.built.changed = self.built.steps.len();
        Part::More { from, steps, turns: self.settle_turns(self.built.turns.clone()), totals: self.built.totals() }
    }
}

/// The turns of these items, as the database has them.
fn stored_turns(db: &rusqlite::Connection, thread: &str, items: &[db::Item], steps: &[Step]) -> Vec<Turn> {
    let mut out: Vec<Turn> = vec![];
    for t in db::turns(db, thread).unwrap_or_default() {
        let Some(at) = items.iter().find(|i| i.turn == t.id).map(|i| i.ordinal) else { continue };
        let is_first = |s: &Step| s.from.iter().any(|f| matches!(f, Source::Item { ordinal } if *ordinal >= at));
        // A turn that was taken up again has its items in more than one place. The turns keep their order.
        let first = steps.iter().position(is_first).unwrap_or(steps.len());
        let first = first.max(out.last().map_or(0, |t| t.first));
        let error = t.error.and_then(|e| serde_json::from_str::<serde_json::Value>(&e).ok());
        out.push(Turn {
            status: match t.status.as_str() {
                "completed" => Status::Done,
                "failed" => Status::Failed,
                "interrupted" => Status::Interrupted,
                "inProgress" => Status::Running,
                _ => Status::Unknown,
            },
            started: t.started,
            took: t.took,
            first: if out.is_empty() { 0 } else { first },
            error: error.map(|e| super::calls::text(&e, "message").to_string()).unwrap_or_default(),
            id: t.id,
            asked: String::new(),
        });
    }
    for n in 0..out.len() {
        let end = out.get(n + 1).map_or(steps.len(), |t| t.first);
        out[n].asked = steps[out[n].first..end]
            .iter()
            .find_map(|s| match &s.what {
                What::Said { who: Who::Person, text, .. } => Some(crate::text::one_line(&text.head, 300)),
                _ => None,
            })
            .unwrap_or_default();
    }
    out
}

impl Trace for Thread {
    fn info(&self) -> &SessionInfo {
        &self.info
    }

    fn read(&mut self, give: &mut dyn FnMut(Part) -> bool) -> Result<()> {
        self.built = Builder::new(self.who, Keep::Some);
        self.at = 0;
        let Some(path) = self.path.clone() else {
            let all = self.read_stored()?;
            give(all);
            return Ok(());
        };
        self.seen = stamp(&path).unwrap_or_default();
        self.live = rollout::running(&self.home, &self.info.id, &path);
        if let Some(end) = self.end()
            && !give(end)
        {
            return Ok(());
        }
        let mut built = std::mem::take(&mut self.built);
        self.know(&mut built);
        self.built = built;
        self.read_on(&path)?;
        self.meet();
        self.update_info();
        self.built.changed = self.built.steps.len();
        // A packed log doesn't grow. Another one may, and then what it has so far is needed.
        let steps = &mut self.built.steps;
        let steps = if rollout::packed(&path) { std::mem::take(steps) } else { steps.clone() };
        let turns = self.settle_turns(self.built.turns.clone());
        give(Part::All { steps: self.settle(steps), turns, totals: self.built.totals() });
        Ok(())
    }

    fn follow(&mut self) -> Result<Option<Part>> {
        let Some(path) = self.path.clone() else { return Ok(None) };
        let now = stamp(&path);
        if now == Some(self.seen) {
            // Whether the program is still there is asked less often.
            if !self.live || self.looked.elapsed() < Duration::from_secs(1) {
                return Ok(None);
            }
            self.looked = Instant::now();
            if rollout::running(&self.home, &self.info.id, &path) {
                return Ok(None);
            }
            let from = self.built.steps.iter().position(|s| s.status == Status::Running);
            self.live = false;
            self.update_info();
            return Ok(Some(self.more(from.unwrap_or(usize::MAX))));
        }
        let Some(now) = now else {
            // It was packed, unpacked or archived.
            if self.looked.elapsed() < Duration::from_secs(1) {
                return Ok(None);
            }
            self.looked = Instant::now();
            let Some(new) = rollout::find(&self.home, &self.info.id, Some(&path)) else { return Ok(None) };
            self.info.place.file = Some(new.clone());
            let grown = rollout::packed(&path) && !rollout::packed(&new);
            self.path = Some(new.clone());
            self.seen = stamp(&new).unwrap_or_default();
            // Packing changes nothing in it.
            return if grown { self.again() } else { Ok(None) };
        };
        let rewritten = now.0 < self.at || rollout::packed(&path);
        self.seen = now;
        if rewritten {
            return self.again();
        }
        self.built.changed = self.built.steps.len();
        let (before, turns, was) = (self.at, self.built.turns.len(), self.live);
        self.read_on(&path)?;
        if self.at == before {
            return Ok(None);
        }
        self.live = rollout::held(&self.home, &self.info.id).unwrap_or(true)
            && self.built.turns.last().is_some_and(|t| t.status == Status::Running);
        self.looked = Instant::now();
        self.meet();
        self.update_info();
        let mut from = self.built.changed;
        if was && !self.live && turns > 0 {
            from = self.built.steps.iter().position(|s| s.status == Status::Running).unwrap_or(from).min(from);
        }
        Ok(Some(self.more(from)))
    }

    fn full(&mut self, step: &Step) -> Result<Step> {
        let (found, _) = self.whole(step)?;
        let Some(found) = found else { return Ok(step.clone()) };
        let what = match (found.what, &step.what) {
            // Who it is about can have been learnt from other records.
            (
                What::Agent { verb, task, result, .. },
                What::Agent { name, kind, model, sessions, task: t, result: r, .. },
            ) => What::Agent {
                verb,
                name: name.clone(),
                kind: kind.clone(),
                model: model.clone(),
                sessions: sessions.clone(),
                task: if task.is_empty() { t.clone() } else { task },
                result: if result.is_empty() { r.clone() } else { result },
            },
            (what, _) => what,
        };
        Ok(Step { what, ..step.clone() })
    }

    fn raw(&mut self, from: &Source) -> Result<String> {
        match from {
            Source::Item { ordinal } => Ok(self.item(*ordinal)?.json),
            Source::Line { at, len } => {
                let path = self.path.as_deref().ok_or("its log isn't there any more")?;
                let lines = rollout::some(path, vec![(*at, *len)]).map_err(|e| e.to_string())?;
                let line = lines.into_iter().next().ok_or("the record isn't there any more")?;
                Ok(String::from_utf8_lossy(&line.1).into_owned())
            }
        }
    }

    fn picture(&mut self, step: &Step, n: usize) -> Result<Vec<u8>> {
        let (What::Said { pictures, .. } | What::Read { pictures, .. } | What::Tool { pictures, .. }) = &step.what
        else {
            return Err("this step has no pictures".into());
        };
        let picture = pictures.get(n).ok_or("this step has no such picture")?;
        if let Some(bytes) = picture.path.as_deref().and_then(|p| std::fs::read(p).ok()) {
            return Ok(bytes);
        }
        let (_, data) = self.whole(step)?;
        match data.get(n).filter(|d| !d.is_empty()) {
            Some(d) => base64::engine::general_purpose::STANDARD.decode(d.trim()).map_err(|e| e.to_string()),
            None => Err("the picture's file isn't there any more".into()),
        }
    }

    fn unknown(&self) -> BTreeMap<String, usize> {
        self.built.unknown.clone()
    }
}

impl Thread {
    /// The log isn't the one that was read: read all of it.
    fn again(&mut self) -> Result<Option<Part>> {
        let mut all = None;
        let mut take = |p: Part| {
            if let Part::All { steps, turns, totals } = p {
                all = Some(Part::More { from: 0, steps, turns, totals });
            }
            true
        };
        self.read(&mut take)?;
        Ok(all)
    }
}
