//! ct doctor: how many sessions there are, how many of them open, and which records ct doesn't know. Counts only.
//! And ct show: one session as text.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use ct_core::dict;
use ct_core::json::Value;
use ct_trace::{Harness, Homes, Part, SessionInfo, Turn};

use super::render::{self, Look};
use crate::env::Env;
use crate::guard::safely;
use crate::out::{Done, Progress, json_lines};
use crate::say;

#[derive(Default)]
struct Count {
    opened: usize,
    failed: BTreeMap<String, usize>,
    steps: usize,
    empty: usize,
    unknown: BTreeMap<String, usize>,
    slowest: f64,
}

fn list(homes: &Homes, harness: Harness) -> ct_trace::Listed {
    let listed = safely(|| match harness {
        Harness::Claude => ct_trace::claude::list(homes),
        Harness::Codex => ct_trace::codex::list(homes),
    });
    listed.unwrap_or_else(|bug| ct_trace::Listed { sessions: vec![], trouble: vec![bug] })
}

/// Why something failed, without the names of files in it.
fn sort_of(why: &str) -> String {
    let words = why.split_whitespace().filter(|w| !w.contains('/') && !w.bytes().any(|b| b.is_ascii_digit()));
    words.collect::<Vec<_>>().join(" ")
}

fn try_one(homes: &Homes, s: &SessionInfo) -> Result<(usize, BTreeMap<String, usize>), String> {
    safely(|| {
        let mut trace = ct_trace::open(homes, s)?;
        let mut n = 0;
        trace.read(&mut |part| {
            if let Part::All { steps, .. } = part {
                n = steps.len();
            }
            true
        })?;
        Ok((n, trace.unknown()))
    })?
}

/// ct doctor
pub fn doctor(env: &Env, all: bool, as_json: bool) -> Done<u8> {
    const SOME: usize = 400;
    const LARGE: u64 = 16 << 20;
    let homes = super::homes(env);
    let mut out = ct_core::json::Map::new();
    let mut progress = Progress::new(!as_json);
    for harness in [Harness::Claude, Harness::Codex] {
        let began = Instant::now();
        let listed = list(&homes, harness);
        let listing = began.elapsed().as_secs_f64();
        let mut sessions: Vec<&SessionInfo> = listed.sessions.iter().collect();
        sessions.sort_by(|a, b| b.updated.total_cmp(&a.updated));
        let agents = sessions.iter().filter(|s| s.agent.is_some() || s.parent.is_some()).count();
        let found = sessions.len();
        if !all && found > SOME {
            // some of every age
            let every = found as f64 / SOME as f64;
            sessions = (0..SOME).map(|i| sessions[(i as f64 * every) as usize]).collect();
        }
        let (next, sum) = (AtomicUsize::new(0), Mutex::new(Count::default()));
        // a large one is read on several threads as it is, and several of them would fill the memory
        let large = Mutex::new(());
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 6));
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    while let Some(s) = sessions.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let alone = (s.bytes > LARGE).then(|| large.lock().unwrap_or_else(PoisonError::into_inner));
                        let began = Instant::now();
                        let one = try_one(&homes, s);
                        drop(alone);
                        let mut c = sum.lock().unwrap_or_else(PoisonError::into_inner);
                        c.slowest = c.slowest.max(began.elapsed().as_secs_f64());
                        match one {
                            Ok((n, unknown)) => {
                                c.opened += 1;
                                c.steps += n;
                                c.empty += usize::from(n == 0);
                                for (k, n) in unknown {
                                    *c.unknown.entry(k).or_default() += n;
                                }
                            }
                            Err(why) => *c.failed.entry(sort_of(&why)).or_default() += 1,
                        }
                    }
                });
            }
            loop {
                let done = next.load(Ordering::Relaxed);
                if done >= sessions.len() {
                    break;
                }
                progress.show(&format!("{}: opening {done} of {}", harness.name(), sessions.len()));
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        });
        progress.clear();
        let c = sum.into_inner().unwrap_or_else(PoisonError::into_inner);
        let failed: usize = c.failed.values().sum();
        let counts = |m: &BTreeMap<String, usize>| -> Value {
            Value::Dict(m.iter().map(|(k, n)| (k.clone(), Value::from(*n))).collect())
        };
        out.insert(
            harness.name().into(),
            dict! {
                "sessions" => found - agents, "agents" => agents, "tried" => sessions.len(), "opened" => c.opened,
                "empty" => c.empty, "failed" => counts(&c.failed), "steps" => c.steps, "unknown" => counts(&c.unknown),
                "trouble" => listed.trouble.len(), "list_ms" => (listing * 1000.0).round() as usize,
                "slowest_ms" => (c.slowest * 1000.0).round() as usize,
            }
            .into(),
        );
        if as_json {
            continue;
        }
        say!(
            "{}: {} sessions and {agents} agents, listed in {:.0} ms",
            harness.name(),
            found - agents,
            listing * 1000.0
        );
        say!(
            "  opened {} of {} tried, {} steps, the slowest in {:.0} ms",
            c.opened,
            sessions.len(),
            c.steps,
            c.slowest * 1000.0
        );
        if c.empty > 0 {
            say!("  {} have nothing in them", c.empty);
        }
        if failed > 0 {
            say!("  {failed} don't open:");
            c.failed.iter().for_each(|(why, n)| say!("    {n:>6}  {why}"));
        }
        if c.unknown.is_empty() {
            say!("  no record of a type ct doesn't know");
        } else {
            say!("  records of types ct doesn't know:");
            c.unknown.iter().for_each(|(k, n)| say!("    {n:>6}  {}", crate::out::plain(k)));
        }
        for t in &listed.trouble {
            say!("  {}", crate::out::plain(t));
        }
    }
    if as_json {
        json_lines(out);
    } else if !all {
        say!("ct doctor --all opens every one of them.");
    }
    Ok(0)
}

/// ct show: a session as text, as the reader draws it.
pub fn show(env: &Env, id: &str, width: usize, open: bool) -> Done<u8> {
    let homes = super::homes(env);
    let mut all = list(&homes, Harness::Codex).sessions;
    all.extend(list(&homes, Harness::Claude).sessions);
    let known = all.iter().find(|s| s.id == id).or_else(|| all.iter().find(|s| s.id.starts_with(id)));
    let info = known.ok_or_else(|| format!("There's no session {id}."))?;
    let mut trace = ct_trace::open(&homes, info)?;
    let mut got = None;
    trace.read(&mut |part| {
        if let Part::All { steps, turns, .. } = part {
            got = Some((steps, turns));
        }
        true
    })?;
    let (steps, turns): (Vec<_>, Vec<Turn>) = got.unwrap_or_default();
    let look = Look { width, open, folder: &info.folder, home: &env.home, now: crate::listing::now() };
    let mut turn = turns.iter().enumerate().peekable();
    for (i, s) in steps.iter().enumerate() {
        while let Some((n, t)) = turn.next_if(|(_, t)| t.first <= i) {
            say!("\n=== turn {} {:?} {}", n + 1, t.status, t.took.map(render::took).unwrap_or_default());
        }
        for l in render::step(s, &look) {
            say!("{}", l.text.as_str().trim_end());
        }
    }
    Ok(0)
}
