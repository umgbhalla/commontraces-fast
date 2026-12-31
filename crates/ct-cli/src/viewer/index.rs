//! One pass over all of an open session: where every line starts, and where the results of calls may be. It is kept
//! in memory only, for as long as the session is open.

use std::fs::File;

use ct_core::view::Format;
use ct_sys::{Matters, matters};
use memchr::memchr_iter;
use memchr::memmem::Finder;

use super::catalog::hash;

const CHUNK: usize = 1024 * 1024;
/// A match may go this far into the next chunk.
const OVERLAP: usize = 256;
/// A file smaller than this is read by one thread.
const SMALL: u64 = 16 * 1024 * 1024;
const THREADS: u64 = 4;

/// Where the results of calls may be: by the hash of the call's id, the place of the key that holds it. An id can be
/// there more than once, and a place may turn out to be something else.
#[derive(Clone, Debug, Default)]
pub struct Hints {
    all: Vec<(u64, u64)>,
    /// Places whose id couldn't be told: they may be of any call.
    odd: Vec<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct Index {
    pub starts: Vec<u64>,
    pub hints: Hints,
    /// How much of the file it is of.
    pub size: u64,
}

/// The key that holds the id of a result's call. None where a format has none.
#[must_use]
pub fn key_of(format: Format) -> Option<&'static str> {
    match format {
        Format::ClaudeCode | Format::Anthropic => Some("\"tool_use_id\""),
        Format::Codex => Some("\"call_id\""),
        Format::Pi | Format::Copilot => Some("\"toolCallId\""),
        Format::OpenAi => Some("\"tool_call_id\""),
        _ => None,
    }
}

impl Hints {
    /// Every place a result of this call may be, in order.
    #[must_use]
    pub fn of(&self, call: &str) -> Vec<u64> {
        let want = hash(call.as_bytes());
        let from = self.all.partition_point(|h| h.0 < want);
        let mut out: Vec<u64> = self.all[from..].iter().take_while(|h| h.0 == want).map(|h| h.1).collect();
        out.extend(&self.odd);
        out.sort_unstable();
        out
    }

    pub fn add(&mut self, other: Hints) {
        self.all.extend(other.all);
        self.all.sort_unstable();
        self.odd.extend(other.odd);
    }

    /// Look for them in part of a file. b starts at at, and only what starts before upto counts.
    fn look(&mut self, find: &Finder, b: &[u8], at: u64, upto: usize) {
        for i in find.find_iter(b).take_while(|i| *i < upto) {
            let rest = b[i + find.needle().len()..].trim_ascii_start();
            let rest = rest.strip_prefix(b":").map(<[u8]>::trim_ascii_start);
            let id = match rest.and_then(|r| r.strip_prefix(b"\"")) {
                Some(r) => r.iter().take(200).position(|c| *c == b'"').map(|n| &r[..n]),
                // null, a number, or not a key: no id. At the end of what was read it can't be told.
                None if rest.is_none_or(<[u8]>::is_empty) && i + OVERLAP > b.len() => None,
                None => continue,
            };
            match id.filter(|id| !id.contains(&b'\\')) {
                Some(id) => self.all.push((hash(id), at + i as u64)),
                None => self.odd.push(at + i as u64),
            }
        }
    }
}

/// Read part of a file. Lines are given by where they start, from the first that starts after from.
fn part(
    file: &File,
    format: Format,
    from: u64,
    to: u64,
    size: u64,
    stop: &impl Fn() -> bool,
) -> std::io::Result<Index> {
    let find = key_of(format).map(Finder::new);
    let mut out = Index { size, ..Index::default() };
    if from == 0 && size > 0 {
        out.starts.push(0);
    }
    let mut buffer = vec![0; CHUNK + OVERLAP];
    let mut at = from;
    while at < to && !stop() {
        let want = to.min(at + CHUNK as u64);
        // one buffer for all of it: a new one each time costs more than the search
        let mut n = 0;
        let room = ((want - at) as usize + OVERLAP).min((size - at) as usize);
        while n < room {
            match super::session::read_at(file, &mut buffer[n..room], at + n as u64) {
                Ok(0) => break,
                Ok(more) => n += more,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        let b = &buffer[..n];
        let upto = b.len().min((want - at) as usize);
        if upto == 0 {
            break;
        }
        out.starts.extend(memchr_iter(b'\n', &b[..upto]).map(|i| at + i as u64 + 1).filter(|s| *s < size));
        if let Some(f) = &find {
            out.hints.look(f, b, at, upto);
        }
        at += upto as u64;
    }
    Ok(out)
}

/// Index what a file has up to size, from a line's start. None when stop said so, or it couldn't be read.
#[must_use]
pub fn build(file: &File, format: Format, from: u64, size: u64, stop: &(impl Fn() -> bool + Sync)) -> Option<Index> {
    let threads = if size - from < SMALL { 1 } else { THREADS };
    let place = |i: u64| from + (size - from) / threads * i;
    let work = |i: u64| {
        let to = if i + 1 == threads { size } else { place(i + 1) };
        part(file, format, place(i), to, size, stop)
    };
    let work = &work;
    let parts: Vec<std::io::Result<Index>> = std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads)
            .map(|i| {
                scope.spawn(move || {
                    matters(Matters::Later);
                    work(i)
                })
            })
            .collect();
        let mut all = vec![work(0)];
        // without one of its parts it would be wrong
        let part =
            |o: std::thread::ScopedJoinHandle<'_, _>| o.join().unwrap_or_else(|_| Err(std::io::Error::other("")));
        all.extend(others.into_iter().map(part));
        all
    });
    let mut out = Index { size, ..Index::default() };
    if from > 0 {
        out.starts.push(from);
    }
    for p in parts {
        let p = p.ok()?;
        out.starts.extend(p.starts);
        out.hints.all.extend(p.hints.all);
        out.hints.odd.extend(p.hints.odd);
    }
    out.hints.all.sort_unstable();
    (!stop()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ct_core::view::Kind;
    use std::io::Write;

    /// The lines are the lines, and every result that an exact parse finds is among the hints, wherever its id is in
    /// its row, and wherever the chunks end.
    #[test]
    fn has_every_line_and_every_result() {
        let mut n = 5_u64;
        let mut next = |most: usize| {
            n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (n >> 33) as usize % most
        };
        let mut text = String::new();
        for i in 0..9000 {
            let id = match next(20) {
                0 => "same".to_owned(),
                1 => format!("odd\\u0041{i}"),
                2 => "long".repeat(60) + &i.to_string(),
                _ => format!("toolu_{i}"),
            };
            let (gap, body) =
                (["", " "][next(2)], "y".repeat([10, 900, 70_000][if next(30) == 0 { 2 } else { next(2) }]));
            let said = format!("\\\"tool_use_id\\\": \\\"no\\\" {body}");
            let block = if next(2) == 0 {
                format!("{{\"type\":\"tool_result\",\"content\":\"{said}\",\"tool_use_id\"{gap}:{gap}\"{id}\"}}")
            } else {
                format!("{{\"tool_use_id\"{gap}:{gap}\"{id}\",\"type\":\"tool_result\",\"content\":\"{said}\"}}")
            };
            text += &format!(
                "{{\"type\":\"user\",\"uuid\":\"u\",\"message\":{{\"role\":\"user\",\"content\":[{block}]}}}}\n"
            );
        }
        assert!(text.len() as u64 > SMALL, "{}", text.len());
        let mut f = tempfile::tempfile().unwrap();
        f.write_all(text.as_bytes()).unwrap();
        let turn = || false;
        let all = build(&f, Format::ClaudeCode, 0, text.len() as u64, &turn).unwrap();
        let (mut at, mut starts) = (0, vec![]);
        for l in text.split_inclusive('\n') {
            starts.push(at);
            let end = at + l.len() as u64;
            for e in Format::ClaudeCode.events(l.as_bytes(), "", 10) {
                assert_eq!(e.kind, Kind::Result);
                assert!(all.hints.of(&e.call).iter().any(|p| (at..end).contains(p)), "{}", e.call);
            }
            at = end;
        }
        assert_eq!(all.starts, starts);
        // in two goes it is the same
        let half = starts[4000];
        let mut two = build(&f, Format::ClaudeCode, 0, half, &turn).unwrap();
        let rest = build(&f, Format::ClaudeCode, half, text.len() as u64, &turn).unwrap();
        two.starts.extend(rest.starts);
        two.hints.add(rest.hints);
        assert_eq!((two.starts, two.hints.all.len()), (all.starts, all.hints.all.len()));
    }
}
