//! Reads the Codex sessions of this machine and prints counts, times and types, and never a text.
//!
//! codex list | codex open 200 [seed] | codex largest 5 | codex follow ID

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ct_trace::{Harness, Homes, Listed, Part, SessionInfo, Source, Status, Step, What, codex};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let word = |n: usize| args.get(n).map(String::as_str).unwrap_or_default();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let codex_home = std::env::var_os("CODEX_HOME").map_or(home.join(".codex"), PathBuf::from);
    let homes = Homes { codex: codex_home, ..Homes::default() };
    let start = Instant::now();
    let listed = codex::list(&homes);
    println!("list {:.1} ms, {} sessions, trouble {:?}", ms(start), listed.sessions.len(), listed.trouble);
    match word(0) {
        "open" => {
            let mut pick = listed.sessions;
            shuffle(&mut pick, word(2).parse().unwrap_or(1));
            pick.truncate(word(1).parse().unwrap_or(100));
            open_all(&homes, &pick, false);
        }
        "largest" => {
            let mut pick = listed.sessions;
            pick.sort_by_key(|s| std::cmp::Reverse(s.bytes));
            pick.truncate(word(1).parse().unwrap_or(5));
            open_all(&homes, &pick, true);
        }
        "follow" => match listed.sessions.iter().find(|s| s.id == word(1)) {
            Some(s) => follow(&homes, s),
            None => println!("no such session"),
        },
        _ => about(&listed),
    }
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

/// The same order for the same seed.
fn shuffle(all: &mut [SessionInfo], seed: u64) {
    all.sort_by(|a, b| a.id.cmp(&b.id));
    let mut n = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    for i in (1..all.len()).rev() {
        n ^= n << 13;
        n ^= n >> 7;
        n ^= n << 17;
        all.swap(i, (n % (i as u64 + 1)) as usize);
    }
}

fn about(listed: &Listed) {
    let count = |name: &str, is: &dyn Fn(&SessionInfo) -> bool| {
        println!("  {name}: {}", listed.sessions.iter().filter(|s| is(s)).count());
    };
    count("a person's", &|s| s.agent.is_none() && s.parent.is_none());
    count("agents", &|s| s.agent.is_some());
    count("with a parent", &|s| s.parent.is_some());
    count("with children", &|s| s.children > 0);
    count("named", &|s| s.named);
    count("without a title", &|s| s.title.is_empty());
    count("archived", &|s| s.archived);
    count("running", &|s| s.status == Status::Running);
    count("without a model", &|s| s.model.is_empty());
    count("without a log", &|s| s.bytes == 0);
    count("not in the database", &|s| s.place.database.is_none());
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for a in listed.sessions.iter().filter(|s| s.parent.is_none()).filter_map(|s| s.agent.as_ref()) {
        *kinds.entry(&a.kind).or_default() += 1;
    }
    println!("  agents without a parent, by kind: {kinds:?}");
}

fn name(what: &What) -> &'static str {
    match what {
        What::Said { .. } => "said",
        What::Thought { .. } => "thought",
        What::Ran { .. } => "ran",
        What::Edited { .. } => "edited",
        What::Read { .. } => "read",
        What::Searched { .. } => "searched",
        What::Web { .. } => "web",
        What::Asked { .. } => "asked",
        What::Agent { .. } => "agent",
        What::Workflow { .. } => "workflow",
        What::Heading { .. } => "heading",
        What::Plan { .. } => "plan",
        What::Tool { .. } => "tool",
        What::Context { .. } => "context",
        What::Compacted { .. } => "compacted",
        What::Note { .. } => "note",
        What::Bookkeeping { .. } => "bookkeeping",
        What::Unknown { .. } => "unknown",
    }
}

fn open_all(homes: &Homes, pick: &[SessionInfo], each: bool) {
    let history = std::fs::read_dir(&homes.codex).into_iter().flatten().flatten().map(|e| e.path());
    let history = history
        .filter(|p| p.extension().is_some_and(|e| e == "sqlite"))
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("thread_history")))
        .max();
    let db = history.and_then(|p| {
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI;
        rusqlite::Connection::open_with_flags(format!("file:{}?mode=ro", p.display()), flags).ok()
    });
    let (mut all, mut ends) = (vec![], vec![]);
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    let mut unknown: BTreeMap<String, usize> = BTreeMap::new();
    let mut missing: BTreeMap<String, usize> = BTreeMap::new();
    let mut tools: BTreeMap<String, usize> = BTreeMap::new();
    let mut twice_told: BTreeMap<&str, usize> = BTreeMap::new();
    let mut pictures: BTreeMap<&str, usize> = BTreeMap::new();
    let mut inherited = 0;
    let (mut failed, mut stored, mut twice, mut raw, mut full) = (0, 0, 0, 0, 0);
    for s in pick {
        let start = Instant::now();
        let mut trace = match codex::open(homes, s) {
            Ok(t) => t,
            Err(e) => {
                println!("  can't open one: {e}");
                failed += 1;
                continue;
            }
        };
        let (mut end, mut got) = (None, None);
        let read = trace.read(&mut |p| {
            match p {
                Part::End { steps, .. } => end = Some((ms(start), steps)),
                p => got = Some(p),
            }
            true
        });
        let took = ms(start);
        let Some(Part::All { steps, turns, totals }) = got else {
            println!("  can't read one: {:?}", read.err());
            failed += 1;
            continue;
        };
        all.push(took);
        ends.extend(end.as_ref().map(|e| e.0));
        for st in &steps {
            *kinds.entry(name(&st.what)).or_default() += 1;
        }
        for (k, n) in trace.unknown() {
            *unknown.entry(k).or_default() += n;
        }
        for w in steps.windows(4) {
            if w[1..].iter().any(|s| says_the_same(&w[0], s)) {
                *twice_told.entry(name(&w[0].what)).or_default() += 1;
            }
        }
        inherited += steps.iter().filter(|s| s.aside).count();
        for st in &steps {
            if let What::Tool { name, server, .. } = &st.what {
                *tools.entry(if server.is_empty() { name.clone() } else { "(of a server)".into() }).or_default() += 1;
            }
        }
        let ids: HashSet<&str> = steps.iter().map(|s| s.id.as_str()).collect();
        twice += steps.len() - ids.len();
        assert!(turns.iter().all(|t| t.first <= steps.len()) && turns.is_sorted_by_key(|t| t.first));
        for (kind, id) in db.as_ref().map(|d| items(d, &s.id)).unwrap_or_default() {
            stored += 1;
            if !ids.contains(id.as_str()) {
                *missing.entry(kind).or_default() += 1;
            }
        }
        if let Some((_, steps)) = &end {
            let new = steps.iter().filter(|s| !ids.contains(s.id.as_str())).count();
            if new > 0 {
                println!("  {new} of the {} steps of the end have a new id later", steps.len());
            }
        }
        let picture = steps.iter().find(|s| match &s.what {
            What::Said { pictures, .. } | What::Read { pictures, .. } | What::Tool { pictures, .. } => {
                !pictures.is_empty()
            }
            _ => false,
        });
        match picture.map(|s| trace.picture(s, 0)) {
            Some(Ok(bytes)) => *pictures.entry(if bytes.is_empty() { "empty" } else { "read" }).or_default() += 1,
            Some(Err(_)) => *pictures.entry("gone").or_default() += 1,
            None => {}
        }
        // One step in the middle, read again in whole.
        if let Some(step) = steps.get(steps.len() / 2) {
            raw += step.from.iter().filter(|f| trace.raw(f).is_err_and(|e| !e.is_empty())).count();
            full += usize::from(trace.full(step).is_ok_and(|f| name(&f.what) != name(&step.what)));
        }
        if each {
            let end = end.map_or(String::new(), |(t, s)| format!("end {t:.0} ms ({} steps), ", s.len()));
            let (mb, kept) = (s.bytes as f64 / 1e6, steps.iter().map(kept).sum::<usize>() as f64 / 1e6);
            let (n, turns, start) = (steps.len(), turns.len(), Instant::now());
            let idle = trace.follow().is_ok_and(|p| p.is_none());
            println!(
                "  {mb:.1} MB: {end}all {took:.0} ms, {n} steps, {turns} turns, {kept:.0} MB of text, \
                 {} tokens in, follow {:.3} ms (nothing: {idle})",
                totals.input,
                ms(start)
            );
        }
    }
    let at = |all: &mut Vec<f64>, part: f64| {
        all.sort_by(f64::total_cmp);
        all.get(((all.len() as f64 - 1.0) * part).max(0.0) as usize).copied().unwrap_or(0.0)
    };
    println!(
        "opened {}, failed {failed}, ids twice {twice}, raw failed {raw}, whole step of a wrong kind {full}",
        all.len()
    );
    println!("  all: median {:.1} ms, 95% {:.1}, most {:.1}", at(&mut all, 0.5), at(&mut all, 0.95), at(&mut all, 1.0));
    println!("  end: {} given, median {:.1} ms, most {:.1}", ends.len(), at(&mut ends, 0.5), at(&mut ends, 1.0));
    println!("  steps {kinds:?}");
    println!("  unknown {unknown:?}, told twice {twice_told:?}, inherited {inherited}");
    println!("  tools {tools:?}, pictures {pictures:?}");
    println!("  items in the database {stored}, without a step of their id {missing:?}");
}

/// The same words from the same one, or the same command, so near that it may be one thing told twice.
fn says_the_same(a: &Step, b: &Step) -> bool {
    match (&a.what, &b.what) {
        (What::Said { who: w, text: a, .. }, What::Said { who: v, text: b, .. }) => w == v && a == b,
        (What::Ran { command: a, .. }, What::Ran { command: b, .. }) => a == b,
        (What::Thought { text: a }, What::Thought { text: b }) => a == b && !a.is_empty(),
        _ => false,
    }
}

/// How much text a step holds.
fn kept(s: &Step) -> usize {
    match &s.what {
        What::Said { text, .. } | What::Thought { text } | What::Context { text, .. } => {
            text.head.len() + text.tail.len()
        }
        What::Ran { output, command, .. } => output.head.len() + output.tail.len() + command.len(),
        What::Read { text, .. } | What::Searched { text, .. } => text.head.len() + text.tail.len(),
        What::Tool { input, output, .. } => [input, output].iter().map(|b| b.head.len() + b.tail.len()).sum(),
        What::Edited { files, .. } => {
            files.iter().flat_map(|f| &f.hunks).flat_map(|h| &h.lines).map(|l| l.1.len()).sum()
        }
        _ => 0,
    }
}

/// The type of each item the database has of a thread, and the id its step should have.
fn items(db: &rusqlite::Connection, thread: &str) -> Vec<(String, String)> {
    let ask = "select item_type, turn_id, item_id from thread_items where thread_id = ?";
    let Ok(mut ask) = db.prepare(ask) else { return vec![] };
    let rows = ask.query_map([thread], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
    let rows: Vec<(String, String, String)> = rows.into_iter().flatten().flatten().collect();
    let id = |kind: &str, turn: &str, id: &str| match kind {
        "plan" => format!("{turn}/plan"),
        _ if id.starts_with("item") => format!("{turn}/{id}"),
        _ => id.to_string(),
    };
    rows.into_iter().map(|(kind, turn, item)| (kind.clone(), id(&kind, &turn, &item))).collect()
}

fn follow(homes: &Homes, s: &SessionInfo) {
    assert_eq!(s.harness, Some(Harness::Codex));
    let Ok(mut trace) = codex::open(homes, s) else { return println!("can't open it") };
    let mut n = 0;
    let _ = trace.read(&mut |p| {
        if let Part::All { steps, .. } = p {
            n = steps.len();
        }
        true
    });
    println!("{n} steps, {:?}", trace.info().status);
    let (begun, mut idle, mut looks) = (Instant::now(), 0.0f64, 0);
    while begun.elapsed() < Duration::from_secs(60) {
        let start = Instant::now();
        match trace.follow() {
            Ok(None) => (idle, looks) = (idle.max(ms(start)), looks + 1),
            Ok(Some(Part::More { from, steps, turns, .. })) => {
                let lines = steps.iter().flat_map(|s| &s.from).filter(|f| matches!(f, Source::Line { .. })).count();
                println!(
                    "{:.1} ms: from {from} of {n}, now {} steps, {lines} records, {} turns, {:?}",
                    ms(start),
                    from + steps.len(),
                    turns.len(),
                    trace.info().status
                );
                n = from + steps.len();
            }
            other => println!("{:?}", other.err()),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("{looks} looks at nothing new, the slowest {idle:.3} ms");
}
