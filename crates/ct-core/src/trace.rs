//! A finished trace: writing it, its hash, and what is said about it.

use std::io::Write as _;

use sha2::{Digest, Sha256};

use crate::convert::{Msg, content, field};
use crate::dict;
use crate::json::{LoneSurrogate, Style, Value, check_utf8, dumps, dumps_plain, utf8_or_question_marks};
use crate::redact::all_strings;
use crate::unicode::{self, cut_at_word, is_space, one_line, strip};

/// How long the site keeps a draft that nobody publishes.
pub const DRAFT_DAYS: u32 = 7;

/// A trace in the shared format. id is 16 hex digits, picked at random by the caller: the core has no random
/// numbers of its own.
#[must_use]
pub fn to_sts(harness: &Value, model: &Value, msgs: &[Msg], name: &str, id: &str) -> String {
    let mut head = dict! { "type" => "session", "harness" => harness.clone(), "id" => id };
    if !name.is_empty() {
        head.insert("name".into(), name.into());
    }
    if model.truthy() {
        head.insert("model".into(), model.clone());
    }
    write_rows(&head.into(), msgs)
}

pub(crate) fn write_rows(head: &Value, msgs: &[Msg]) -> String {
    let mut out = dumps_plain(head);
    out.push('\n');
    for m in msgs {
        out.push_str(&dumps_plain(&dict! { "type" => "message", "message" => m.clone() }.into()));
        out.push('\n');
    }
    out
}

/// What the person asked for in a session, in order, as (step, words): each of their messages on one line
/// and cut to width. step counts messages from 1, as the trace's page does.
#[must_use]
pub fn asked(msgs: &[Msg], limit: usize, width: usize) -> Vec<(usize, String)> {
    let said = msgs.iter().enumerate().filter(|(_, m)| field(m, "role").is("user")).filter_map(|(i, m)| {
        let said = one_line(content(m));
        let said = strip(&said);
        if said.is_empty() {
            return None;
        }
        let long = said.chars().nth(width).is_some();
        Some((i + 1, if long { format!("{} …", cut_at_word(said, width)) } else { said.to_owned() }))
    });
    said.take(limit).collect()
}

/// asked() as the site keeps it.
#[must_use]
pub fn asked_json(asked: &[(usize, String)]) -> Value {
    Value::List(asked.iter().map(|(n, s)| Value::List(vec![(*n).into(), s.as_str().into()])).collect())
}

/// The messages as one JSON value.
#[must_use]
pub fn msgs_value(msgs: &[Msg]) -> Value {
    Value::List(msgs.iter().cloned().map(Value::Dict).collect())
}

/// What makes two uploads the same trace: its messages, whatever the title says.
pub fn msgs_sha(msgs: &[Msg]) -> Result<String, LoneSurrogate> {
    let text = dumps(&msgs_value(msgs), Style::SORTED);
    check_utf8(&text)?;
    Ok(hex(&Sha256::digest(text)))
}

#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Why a big upload doesn't read like an agent session, or None when it does. The site is public and free,
/// so it mustn't double as file storage.
#[must_use]
pub fn not_a_session(text: &str) -> Option<&'static str> {
    let len = unicode::len(text);
    if len < 200_000 {
        return None;
    }
    let packed: usize = text.split(is_space).map(unicode::len).filter(|&n| n >= 200).sum();
    if packed * 2 > len {
        return Some("more than half of it is long unbroken strings, like encoded files");
    }
    let sample = utf8_or_question_marks(unicode::head(text, 2_000_000));
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    let small = z.write_all(sample.as_bytes()).and_then(|()| z.finish()).map_or(0, |v| v.len());
    (small as f64 > 0.45 * sample.len() as f64).then_some("it reads like packed or random data, not like text")
}

/// Everything said and done in a session as plain text, for not_a_session.
#[must_use]
pub fn session_text(msgs: &[Msg]) -> String {
    all_strings(&msgs_value(msgs))
}

/// round(n / by) in whole numbers, a half going to the even side.
fn round_div(n: u64, by: u64) -> u64 {
    let (q, twice) = (n / by, 2 * (n % by));
    q + u64::from(twice > by || (twice == by && q % 2 == 1))
}

/// A count for a sentence: 950, 45k, 1.2M.
#[must_use]
pub fn how_big(n: u64) -> String {
    match n {
        0..100 => n.to_string(),
        100..1000 => (round_div(n, 10) * 10).to_string(),
        1000..1_000_000 => format!("{}k", round_div(n, 1000)),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

/// 1234567 as 1,234,567.
#[must_use]
pub fn commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The line after an upload: how much was shared, as (turns, tokens) for each trace.
#[must_use]
pub fn thanks(done: &[(u64, u64)]) -> String {
    if done.is_empty() {
        return String::new();
    }
    let (turns, tokens) = done.iter().fold((0, 0), |(a, b), (x, y)| (a + x, b + y));
    let what = if done.len() == 1 { "a trace".into() } else { format!("{} traces", done.len()) };
    format!(
        "Thank you for sharing {what} spanning {} turn{} and about {} tokens!",
        commas(turns),
        if turns == 1 { "" } else { "s" },
        how_big(tokens)
    )
}

/// The first thing the person said, or "".
#[must_use]
pub fn first_said(msgs: &[Msg]) -> &str {
    msgs.iter().filter(|m| field(m, "role").is("user")).map(content).find(|s| !strip(s).is_empty()).unwrap_or("")
}

/// How many things the person asked for.
#[must_use]
pub fn turns(msgs: &[Msg]) -> usize {
    msgs.iter().filter(|m| field(m, "role").is("user")).count()
}
