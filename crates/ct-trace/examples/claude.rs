//! Lists and opens every session of Claude Code here, and prints counts, times and types: never a text, title or path.
//!
//! claude CACHE-FOLDER [all]     all: subagents too

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use ct_trace::{Homes, Part, SessionInfo, Step, What, claude};

fn main() {
    let mut args = std::env::args().skip(1);
    let cache = PathBuf::from(args.next().expect("a folder for the cache"));
    let agents = args.next().is_some_and(|a| a == "all");
    let home = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map_or_else(|| PathBuf::from(std::env::var_os("HOME").expect("HOME")).join(".claude"), PathBuf::from);
    let homes = Homes { claude: home, codex: PathBuf::new(), cache };

    let (quick, took) = timed(|| claude::list_quick(&homes));
    println!("quick list: {} in {took:.1} ms", quick.sessions.len());
    for _ in 0..3 {
        let (l, took) = timed(|| claude::list(&homes));
        println!("list: {} in {took:.1} ms, {} in trouble", l.sessions.len(), l.trouble.len());
    }
    let sessions = claude::list(&homes).sessions;
    about(&sessions);

    let mut all: Vec<&SessionInfo> = sessions.iter().filter(|s| agents || s.agent.is_none()).collect();
    all.sort_by_key(|s| std::cmp::Reverse(s.bytes));
    let (mut kinds, mut unknown, mut failed) = (BTreeMap::new(), BTreeMap::new(), 0);
    let mut ran = BTreeMap::new();
    let (mut full, mut wrong) = ([0usize; 2], BTreeMap::new());
    let (mut bytes, mut total) = (0, 0.0);
    for (i, s) in all.iter().enumerate() {
        let start = Instant::now();
        let Ok(mut t) = claude::open(&homes, s) else {
            failed += 1;
            continue;
        };
        let (mut end, mut steps, mut turns) = (None, vec![], 0);
        let done = t.read(&mut |p| {
            match p {
                Part::End { .. } => end = Some(ms(start)),
                Part::All { steps: s, turns: t, .. } | Part::More { steps: s, turns: t, .. } => {
                    (steps, turns) = (s, t.len())
                }
            }
            true
        });
        failed += usize::from(done.is_err());
        let took = ms(start);
        (bytes, total) = (bytes + s.bytes, total + took);
        for step in &steps {
            *kinds.entry(kind(step)).or_insert(0usize) += 1;
        }
        for step in &steps {
            if let What::Ran { output, errors, .. } = &step.what {
                let silent = output.is_empty() && errors.is_empty();
                *ran.entry(format!("silent {silent}, records {}, {:?}", step.from.len(), step.status))
                    .or_insert(0usize) += 1;
            }
        }
        for (k, n) in t.unknown() {
            *unknown.entry(k).or_insert(0) += n;
        }
        if i < 12 {
            let aside = steps.iter().filter(|s| s.aside).count();
            let end = end.map_or(String::new(), |e| format!(", end after {e:.1} ms"));
            println!("{:4} MB: {took:.0} ms{end}, {} steps, {turns} turns, {aside} aside", s.bytes >> 20, steps.len());
        }
        let (_, idle) = timed(|| t.follow().is_ok());
        if i == 0 {
            println!("follow with nothing new: {idle:.3} ms");
        }
        for step in steps.iter().filter(|s| !matches!(s.what, What::Bookkeeping { .. })).step_by(steps.len() / 20 + 1) {
            // a step without anything left out is the same when it is read again
            let whole = !format!("{:?}", step.what).split("cut: ").any(|t| !t.starts_with(['0', 'f']));
            let right = t.full(step).is_ok_and(|f| f.id == step.id && (!whole || f.what == step.what));
            full[usize::from(right)] += 1;
            if !right {
                *wrong.entry(kind(step)).or_insert(0usize) += 1;
            }
        }
    }
    println!("{} opened, {failed} failed, {} MB in {:.1} s", all.len(), bytes >> 20, total / 1000.0);
    println!("full: {} right, {} wrong {wrong:?}", full[1], full[0]);
    let mut kinds: Vec<_> = kinds.into_iter().collect();
    kinds.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    kinds.iter().for_each(|(k, n)| println!("{n:8} {k}"));
    println!("ran: {ran:#?}");
    println!("unknown: {unknown:?}");
}

fn about(all: &[SessionInfo]) {
    let count = |f: &dyn Fn(&SessionInfo) -> bool| all.iter().filter(|s| f(s)).count();
    let of = |s: &SessionInfo, f: fn(&ct_trace::AgentInfo) -> bool| s.agent.as_ref().is_some_and(f);
    println!(
        "{} sessions, {} agents, {} in runs, {} with phase, {} with call, {} with kind",
        count(&|s| s.agent.is_none()),
        count(&|s| s.agent.is_some()),
        count(&|s| of(s, |a| a.run.is_some())),
        count(&|s| of(s, |a| !a.phase.is_empty())),
        count(&|s| of(s, |a| a.call.is_some())),
        count(&|s| of(s, |a| !a.kind.is_empty())),
    );
    println!(
        "main: {} named, {} without title, {} without model, {} without folder, {} with cost",
        count(&|s| s.agent.is_none() && s.named),
        count(&|s| s.agent.is_none() && s.title.is_empty()),
        count(&|s| s.agent.is_none() && s.model.is_empty()),
        count(&|s| s.agent.is_none() && s.folder.is_empty()),
        count(&|s| s.agent.is_none() && s.cost.is_some()),
    );
    let mut by = BTreeMap::new();
    for s in all {
        *by.entry(format!("{} {:?}", if s.agent.is_some() { "agent" } else { "session" }, s.status)).or_insert(0) += 1;
    }
    let deep = count(&|s| s.parent.as_ref().is_some_and(|p| p.contains('/')));
    let lost = count(&|s| s.parent.as_ref().is_some_and(|p| !all.iter().any(|o| o.id == *p)));
    println!("{by:?}, {deep} below another agent, {lost} with a parent that isn't here");
}

fn kind(s: &Step) -> String {
    let what = match &s.what {
        What::Said { who, .. } => format!("said by {who:?}"),
        What::Tool { server, name, .. } if server.is_empty() => format!("tool {name}"),
        What::Tool { .. } => "tool of a server".into(),
        What::Context { kind, .. } => format!("context {kind}"),
        What::Note { kind, .. } => format!("note {kind}"),
        What::Bookkeeping { .. } => return "bookkeeping".into(),
        What::Unknown { kind, .. } => format!("UNKNOWN {kind}"),
        What::Thought { text } => format!("thought{}", if text.is_empty() { " kept back" } else { "" }),
        other => {
            let all = format!("{other:?}");
            all.split(' ').next().unwrap_or("").to_string()
        }
    };
    format!("{what} {:?}{}", s.status, if s.aside { " aside" } else { "" })
}

fn timed<T>(f: impl FnOnce() -> T) -> (T, f64) {
    let start = Instant::now();
    let out = f();
    (out, ms(start))
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}
