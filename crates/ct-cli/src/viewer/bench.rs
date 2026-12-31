//! ct bench: how long each part of finding and reading the sessions takes on this machine. It reads and prints
//! numbers, not names, and doesn't use or change the catalog.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use super::session::label;
use super::tree::{Found, Tree, Want, each};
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

/// Print how long each source takes, as a first run would find them.
pub fn run(env: &Env) {
    let mut tree = Tree::new(sources(env));
    let mut unread: Vec<Want> = Vec::new();
    let began = Instant::now();
    let mut first = None;
    tree.check_dirs(|f| {
        first.get_or_insert_with(|| began.elapsed());
        unread.extend(f.unread);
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
}
