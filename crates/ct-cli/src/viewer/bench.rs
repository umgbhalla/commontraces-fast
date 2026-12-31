//! ct bench: how long each part of finding, reading and searching the sessions takes on this machine, what a frame
//! is in bytes, and how much memory it takes. It prints numbers, not names, and doesn't use or change the catalog.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::KeyCode;

use super::session::label;
use super::stage::Stage;
use super::tree::{Change, Found, Tree, Want, each};
use crate::env::Env;
use crate::sources::sources;

#[derive(Default)]
struct Took {
    sessions: usize,
    walk: Duration,
    list: Duration,
    titles: Duration,
    slowest: Duration,
}

fn ms(d: Duration) -> String {
    format!("{:.1}", d.as_secs_f64() * 1000.0)
}

fn mb(n: u64) -> String {
    format!("{:.1}", n as f64 / 1e6)
}

/// The middle one of some, and the largest.
fn middle<T: Ord + Copy + Default>(mut all: Vec<T>) -> (T, T) {
    all.sort_unstable();
    (all.get(all.len() / 2).copied().unwrap_or_default(), all.last().copied().unwrap_or_default())
}

/// Time a key pressed some times over: until its last frame, and how big its frames are.
fn show(what: &str, stage: &mut Stage, keys: &[KeyCode], times: usize) {
    let (mut took, mut bytes) = (vec![], vec![]);
    for i in 0..times {
        let frames = stage.key(keys[i % keys.len()], Duration::from_millis(3));
        took.extend(frames.last().map(|f| f.after));
        bytes.extend(frames.iter().map(|f| f.bytes.len()).filter(|n| *n > 0));
    }
    let ((t, worst), (b, most)) = (middle(took), middle(bytes));
    println!("{what:<44}{:>9}{:>9}{b:>10}{most:>10}", ms(t), ms(worst));
}

/// The screen: moving in the list and in the largest session.
fn screen(env: &Env, sessions: &[Change], now: f64) {
    println!(
        "\n{:<44}{:>9}{:>9}{:>10}{:>10}",
        "Keys, in milliseconds and bytes a frame", "median", "worst", "median", "most"
    );
    let largest = sessions.iter().filter_map(|c| match c {
        Change::Now(r) if !r.in_database => Some((r.stamp.size, r.name.clone())),
        _ => None,
    });
    let largest = largest.max();
    for size in [(150, 45), (90, 45)] {
        let at = format!("{}x{}", size.0, size.1);
        let mut s = Stage::new(env, size, sessions.to_vec(), now);
        s.key(KeyCode::Home, Duration::from_millis(50));
        show(&format!("{at}: one down in the list"), &mut s, &[KeyCode::Down], 100);
        show(&format!("{at}: a page down in the list"), &mut s, &[KeyCode::PageDown], 20);
        let Some((bytes, name)) = &largest else { continue };
        // only that one is there, so it is the one that opens
        let only: Vec<Change> =
            sessions.iter().filter(|c| matches!(c, Change::Now(r) if r.name == *name)).cloned().collect();
        let mut s = Stage::new(env, size, only, now);
        s.key(KeyCode::Enter, Duration::from_millis(300));
        let what = format!("{at}: in the largest, {} MB,", mb(*bytes));
        show(&format!("{what} a page up"), &mut s, &[KeyCode::PageUp], 60);
        show(&format!("{what} a line up"), &mut s, &[KeyCode::Up], 60);
        show(&format!("{what} g, G"), &mut s, &[KeyCode::Char('g'), KeyCode::Char('G')], 20);
    }
    println!("memory at most so far: {} MB", mb(ct_sys::peak_memory()));
}

/// Search in all sessions for what none has, so that all of them are looked through.
fn search(env: &Env, sessions: &[Change], now: f64) {
    let words = format!("zq{:x}xv", now.to_bits());
    for turn in ["first", "again"] {
        let mut s = Stage::new(env, (150, 45), sessions.to_vec(), now);
        s.key(KeyCode::Home, Duration::from_millis(50));
        let frames = s.search('s', &words, |app| app.searched().is_some_and(|f| f.ended));
        let took = frames.last().map(|f| f.after).unwrap_or_default();
        let (bytes, failed) = s.app.searched().map_or((0, 0), |f| (f.all, f.failed));
        let speed = bytes as f64 / 1e9 / took.as_secs_f64().max(1e-9);
        println!(
            "search in all of it, {turn}: {} MB in {} ms, {speed:.1} GB/s, {failed} sessions not read",
            mb(bytes),
            ms(took)
        );
    }
    println!("memory at most: {} MB", mb(ct_sys::peak_memory()));
}

/// Print how long each source takes, as a first run would find them, and then the screen and the search.
pub fn run(env: &Env) {
    let mut tree = Tree::new(sources(env));
    let (mut unread, mut sessions): (Vec<Want>, Vec<Change>) = Default::default();
    let began = Instant::now();
    let mut first = None;
    tree.check_dirs(|f| {
        first.get_or_insert_with(|| began.elapsed());
        unread.extend(f.unread);
        sessions.extend(f.changes);
    });
    let walked = began.elapsed();
    let mut all: BTreeMap<&'static str, Took> = BTreeMap::new();
    for (s, took) in tree.sources.iter().zip(&tree.took) {
        all.entry(s.harness).or_default().walk += *took;
    }
    let mut found = Found::default();
    for d in tree.stale_databases(&mut found) {
        let harness = tree.harness(d.source);
        let Some(how) = tree.sources[usize::from(d.source)].database else { continue };
        let began = Instant::now();
        let listing = how.quick_sessions(Path::new(&*d.path)).map_err(|e| e.to_string());
        let took = began.elapsed();
        if listing.is_err() {
            println!("one {harness} database couldn't be read");
        }
        let t = all.entry(harness).or_default();
        (t.list, t.slowest) = (t.list + took, t.slowest.max(took));
        tree.listed(d, listing, took, &mut found);
    }
    unread.extend(found.unread);
    sessions.extend(found.changes);
    for (harness, _) in tree.names() {
        all.entry(harness).or_default().sessions += 1;
    }
    let began = Instant::now();
    let read = each(&unread, |w| {
        let began = Instant::now();
        let _ = label(&w.name, w.known.as_deref());
        began.elapsed()
    });
    let titles = began.elapsed();
    for (w, took) in unread.iter().zip(read) {
        let t = all.entry(tree.harness_of(&w.name)).or_default();
        t.titles += took;
        t.slowest = t.slowest.max(took);
    }
    println!("Milliseconds. Folders and titles are read on 4 threads, and a source's time is that of all of them.\n");
    println!("{:<16}{:>9}{:>10}{:>11}{:>10}{:>14}", "", "sessions", "folders", "databases", "titles", "slowest one");
    for (harness, t) in all.iter().filter(|(_, t)| t.sessions > 0 || t.walk + t.list > Duration::from_millis(1)) {
        let (a, b, c, d) = (ms(t.walk), ms(t.list), ms(t.titles), ms(t.slowest));
        println!("{harness:<16}{:>9}{a:>10}{b:>11}{c:>10}{d:>14}", t.sessions);
    }
    println!(
        "\nfirst sessions after {}, all folders after {}, then all titles in {}",
        ms(first.unwrap_or(walked)),
        ms(walked),
        ms(titles)
    );
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    screen(env, &sessions, now);
    search(env, &sessions, now);
}
