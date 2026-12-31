//! What a session came to: what was asked, the files it changed with one diff for each, and what failed, with the same
//! of the agents it started. It is a page of steps like a session's own.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ct_trace::{FileChange, Homes, Part, SessionInfo, Status, Step, Trace, Turn, What};

use super::load::Ask;
use super::notes::Notes;
use super::render::{self, commas, many};
use crate::guard::safely;

/// What the reader knows of the session already.
pub struct Subject {
    pub info: Arc<SessionInfo>,
    pub turns: Vec<Turn>,
    /// The steps that changed a file, failed or are marked.
    pub steps: Vec<Step>,
    pub notes: Notes,
    /// The first step of each turn, and time, tokens and cost in words.
    pub starts: Vec<String>,
    pub facts: String,
    /// The sessions under it.
    pub agents: Vec<Arc<SessionInfo>>,
    /// Disconnected when the page is closed.
    pub page: Receiver<Ask>,
}

/// How a step says where it is from: Enter goes there.
const FROM: &str = "from:";

/// The session and the step that a line of the review is about.
#[must_use]
pub fn origin(id: &str) -> Option<(&str, &str)> {
    id.strip_prefix(FROM)?.split_once('\n')?.1.split_once('\n')
}

/// The part of the page is in it: a step can be marked and failed too.
fn link(part: &str, session: &str, step: &str) -> String {
    format!("{FROM}{part}\n{session}\n{step}")
}

fn plain(id: String, what: What) -> Step {
    let status = Status::Done;
    Step { id, what, status, started: None, took: None, model: String::new(), from: vec![], aside: false }
}

/// A step that matters to a review.
#[must_use]
pub fn matters(s: &Step) -> bool {
    // a search that finds nothing ends with 1 too
    let nothing = matches!(&s.what, What::Ran { exit: Some(1), output, errors, .. }
        if output.is_empty() && errors.is_empty());
    matches!(s.what, What::Edited { .. }) || (s.status == Status::Failed && !nothing)
}

/// A changed or failed step, and the session it is in.
type Found = (Arc<SessionInfo>, Step);

/// Read what the agents did. The ones there is no time for are counted.
fn of_agents(
    homes: &Homes,
    agents: &[Arc<SessionInfo>],
    most: Duration,
    is_open: &dyn Fn() -> bool,
) -> (Vec<Found>, usize) {
    let (next, end) = (AtomicUsize::new(0), Instant::now() + most);
    let stop = AtomicBool::new(false);
    let is_over = || stop.load(Ordering::Relaxed) || Instant::now() > end;
    let (found, read) = (Mutex::new(vec![]), AtomicUsize::new(0));
    std::thread::scope(|scope| {
        let mut threads = vec![];
        for _ in 0..4.min(agents.len()) {
            threads.push(scope.spawn(|| {
                while let Some(info) = agents.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if is_over() {
                        return;
                    }
                    let steps = safely(|| {
                        let mut trace = ct_trace::open(homes, info)?;
                        let mut all = vec![];
                        trace.read(&mut |part| {
                            if let Part::All { steps, .. } = part {
                                all = steps;
                            }
                            !is_over()
                        })?;
                        all.retain(|s| matters(s) && !s.aside);
                        whole(trace.as_mut(), &mut all, end);
                        Ok::<_, String>(all)
                    });
                    if let Ok(Ok(steps)) = steps {
                        read.fetch_add(1, Ordering::Relaxed);
                        let steps = steps.into_iter().map(|s| (Arc::clone(info), s));
                        found.lock().unwrap_or_else(PoisonError::into_inner).extend(steps);
                    }
                }
            }));
        }
        while !threads.iter().all(std::thread::ScopedJoinHandle::is_finished) {
            if !is_open() {
                stop.store(true, Ordering::Relaxed);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let found = found.into_inner().unwrap_or_else(PoisonError::into_inner);
    (found, agents.len() - read.into_inner())
}

/// Get all of the diffs that were cut.
fn whole(trace: &mut dyn Trace, steps: &mut [Step], end: Instant) {
    for s in steps.iter_mut().filter(|s| matches!(s.what, What::Edited { .. }) && s.is_cut()) {
        if Instant::now() > end {
            return;
        }
        if let Ok(all) = trace.full(s) {
            *s = all;
        }
    }
}

/// Make the page. It is given twice when there are agents: the session's own part doesn't wait for theirs.
///
/// # Errors
/// When the session can't be opened.
pub fn make(homes: &Homes, mut subject: Subject, give: &dyn Fn(Part) -> bool) -> Result<(), String> {
    let mut steps = std::mem::take(&mut subject.steps);
    if steps.iter().any(Step::is_cut) {
        let end = Instant::now() + Duration::from_secs(3);
        whole(ct_trace::open(homes, &subject.info)?.as_mut(), &mut steps, end);
    }
    let mut found: Vec<Found> = steps.into_iter().map(|s| (Arc::clone(&subject.info), s)).collect();
    if subject.agents.is_empty() {
        give(page(&subject, &found, ""));
        return Ok(());
    }
    let is_open = || !matches!(subject.page.try_recv(), Err(TryRecvError::Disconnected));
    let reading = format!("reading {}", many(subject.agents.len(), "agent"));
    if !give(page(&subject, &found, &reading)) {
        return Ok(());
    }
    let (theirs, left) = of_agents(homes, &subject.agents, Duration::from_secs(20), &is_open);
    if !is_open() {
        return Ok(());
    }
    found.extend(theirs);
    let mut more = format!("with {}", many(subject.agents.len() - left, "agent"));
    if left > 0 {
        let _ = write!(more, ", {left} not read");
    }
    give(page(&subject, &found, &more));
    Ok(())
}

/// A path that is the same for every session: some name files from their folder.
fn full_path(folder: &str, path: &str) -> String {
    if path.starts_with('/') || path.starts_with('~') || folder.is_empty() {
        return path.to_owned();
    }
    format!("{}/{}", folder.trim_end_matches('/'), path.trim_start_matches("./"))
}

/// Every file that was changed, the first one first, with what the changes to it come to.
fn files(found: &[Found]) -> Vec<(FileChange, usize)> {
    let mut edits: Vec<&Found> = found.iter().filter(|f| f.1.status != Status::Failed).collect();
    edits.sort_by(|a, b| a.1.started.unwrap_or(0.0).total_cmp(&b.1.started.unwrap_or(0.0)));
    let mut all: Vec<Vec<FileChange>> = vec![];
    let mut at: HashMap<String, usize> = HashMap::new();
    for (info, step) in edits {
        let What::Edited { files, .. } = &step.what else { continue };
        for f in files {
            let path = full_path(&info.folder, &f.path);
            let i = *at.entry(path.clone()).or_insert_with(|| {
                all.push(vec![]);
                all.len() - 1
            });
            let moved = f.moved.as_ref().map(|m| full_path(&info.folder, m));
            if let Some(to) = &moved {
                at.remove(&path);
                at.insert(to.clone(), i);
            }
            all[i].push(FileChange { path, moved, ..f.clone() });
        }
    }
    let one = |changes: Vec<FileChange>| {
        let n = changes.len();
        ct_trace::combine::combine(&changes.iter().collect::<Vec<_>>()).map(|f| (f, n))
    };
    all.into_iter().filter_map(one).collect()
}

fn page(subject: &Subject, found: &[Found], agents: &str) -> Part {
    let own = &subject.info.id;
    let mut steps: Vec<Step> = vec![];
    // the outline at the side
    let mut turns: Vec<Turn> = vec![];
    let mut head = |steps: &mut Vec<Step>, text: &str, more: String| {
        turns.push(Turn { asked: text.to_owned(), first: steps.len(), status: Status::Done, ..Turn::default() });
        steps.push(plain(format!("head:{text}"), What::Heading { text: text.to_owned(), more }));
    };
    head(&mut steps, "Review", subject.facts.clone());

    let asked = subject.turns.iter().zip(&subject.starts).filter(|(t, _)| !t.asked.is_empty());
    let asked: Vec<_> = asked.collect();
    if !asked.is_empty() {
        head(&mut steps, "Asked", many(asked.len(), "time"));
        for (t, start) in asked {
            let mut s =
                plain(link("asked", own, start), What::Note { kind: String::new(), text: render::asked(t).into() });
            (s.status, s.took, s.started) = (t.status, t.took, t.started);
            steps.push(s);
        }
    }

    if !subject.notes.is_empty() {
        head(&mut steps, "Marked", many(subject.notes.len(), "step"));
        for (id, note) in &subject.notes {
            let text = if note.is_empty() { "marked, nothing written on it" } else { note };
            steps.push(plain(link("marked", own, id), What::Note { kind: String::new(), text: text.into() }));
        }
    }

    let folder = format!("{}/", subject.info.folder.trim_end_matches('/'));
    let mut files = files(found);
    // a command such as git switch touches many files, and of those only the names are kept
    let touched = files.len();
    files.retain(|(f, _)| !(f.hunks.is_empty() && f.cut && f.added + f.removed == 0));
    let touched = touched - files.len();
    // the project's own first
    // the harness's and git's own files come after the work
    let hidden = |path: &str| path.strip_prefix(&folder).unwrap_or(path).trim_start_matches('/').starts_with('.');
    files.sort_by_cached_key(|(f, _)| (!f.path.starts_with(&folder), hidden(&f.path), f.path.clone()));
    let (added, removed) = files.iter().fold((0, 0), |n, (f, _)| (n.0 + f.added, n.1 + f.removed));
    let changes = format!("+{} -{}", commas(added as u64), commas(removed as u64));
    let more = if files.is_empty() { "nothing".into() } else { format!("{}  {changes}", many(files.len(), "file")) };
    let more = if touched > 0 { format!("{more}  {} touched by commands", many(touched, "more file")) } else { more };
    head(&mut steps, "Changed", [more.as_str(), agents].join("  ").trim_end().to_owned());
    let mut outline: Vec<Turn> = vec![];
    for (f, n) in files {
        // the end of a long path says more
        const MOST: usize = 22;
        let short = f.path.strip_prefix(&folder).unwrap_or(&f.path);
        let short = match short.char_indices().rev().nth(MOST - 1) {
            Some((at, _)) if at > 0 => format!("…{}", &short[at..]),
            _ => short.to_owned(),
        };
        let first = steps.len();
        outline.push(Turn { asked: format!("  {short}"), first, status: Status::Done, ..Turn::default() });
        let said = if n > 1 { format!("{n} changes together") } else { String::new() };
        let f_path = f.path.clone();
        let what = What::Edited { said: said.as_str().into(), files: vec![f] };
        steps.push(plain(format!("file:{}", f_path), what));
    }
    turns.extend(outline);

    let failed: Vec<&Found> = found.iter().filter(|f| f.1.status == Status::Failed).collect();
    if !failed.is_empty() {
        /// More than these nobody reads.
        const MOST: usize = 300;
        let mut by_session: BTreeMap<usize, (&Arc<SessionInfo>, Vec<&Step>)> = BTreeMap::new();
        let mut places: HashMap<&str, usize> = HashMap::new();
        for (info, s) in &failed {
            let next = places.len();
            let place = *places.entry(&info.id).or_insert(next);
            by_session.entry(place).or_insert_with(|| (info, vec![])).1.push(s);
        }
        let first = steps.len();
        turns.push(Turn { asked: "Failed".into(), first, status: Status::Done, ..Turn::default() });
        let more = many(failed.len(), "step");
        steps.push(plain("head:Failed".into(), What::Heading { text: "Failed".into(), more }));
        let mut n = 0;
        for (info, some) in by_session.into_values() {
            if info.id != *own {
                let text = format!("in {}", super::list::title(info));
                steps.push(plain(format!("in:{}", info.id), What::Heading { text, more: String::new() }));
            }
            for s in some.into_iter().take(MOST - n) {
                n += 1;
                steps.push(Step { id: link("failed", &info.id, &s.id), ..s.clone() });
            }
            if n == MOST {
                break;
            }
        }
    }
    Part::All { steps, turns, totals: ct_trace::Totals::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ct_trace::text::hunks;

    #[test]
    fn a_review_of_a_session_and_its_agent() {
        let info =
            |id: &str| Arc::new(SessionInfo { id: id.into(), folder: "/w/app".into(), ..SessionInfo::default() });
        let edit = |id: &str, path: &str, diff: &str, at: f64| {
            let files = vec![FileChange { path: path.into(), hunks: hunks(diff), ..FileChange::default() }];
            Step { started: Some(at), ..plain(id.into(), What::Edited { files, said: "".into() }) }
        };
        let mut failed = edit("e3", "src/b.rs", "@@ -1 +1 @@\n-x\n+y\n", 3.0);
        failed.status = Status::Failed;
        let found = vec![
            (info("s"), edit("e1", "/w/app/src/a.rs", "@@ -1 +1 @@\n-one\n+two\n", 1.0)),
            (info("s"), failed),
            // the agent's came between, and it names the file from its folder
            (info("s/ag"), edit("e2", "src/a.rs", "@@ -1 +1 @@\n-two\n+three\n", 2.0)),
        ];
        let subject = Subject {
            info: info("s"),
            turns: vec![Turn { asked: "change it".into(), ..Turn::default() }],
            steps: vec![],
            notes: Notes::from([("e1".into(), "look here".into())]),
            starts: vec!["p1".into()],
            facts: "2m".into(),
            agents: vec![],
            page: std::sync::mpsc::channel().1,
        };
        let Part::All { steps, turns, .. } = page(&subject, &found, "") else { panic!("not all") };
        let outline: Vec<_> = turns.iter().map(|t| t.asked.trim()).collect();
        assert_eq!(outline, ["Review", "Asked", "Marked", "Changed", "src/a.rs", "Failed"]);
        let files: Vec<_> = steps.iter().filter(|s| s.id.starts_with("file:")).collect();
        let What::Edited { files: f, .. } = &files[0].what else { panic!("not a file") };
        let lines: Vec<_> = f[0].hunks[0].lines.iter().map(|l| format!("{}{}", l.0, l.1)).collect();
        assert_eq!((files.len(), lines.join(" ")), (1, "-one +three".into()));
        let from: Vec<_> = steps.iter().filter_map(|s| origin(&s.id)).collect();
        assert_eq!(from, [("s", "p1"), ("s", "e1"), ("s", "e3")]);
    }
}
