//! Reading a session that is too large to hold: row by row, with only the ends of each long text kept. The converters
//! look at how texts start and end, at the tags in them and at whether two are the same, so the messages come out as
//! they would from the whole session. Where something was cut out stands how long it was.

use std::hash::{DefaultHasher, Hash, Hasher};

use crate::convert::{BOILERPLATE, IMG, Session, detect_rows};
use crate::json::{self, JsonError, Value};
use crate::pictures::{finish_beside, without_pictures};
use crate::trace::to_sts;
use crate::unicode;

/// Around what stands for a cut: no agent writes this character, and nothing else in a trace is made with it.
const EDGE: char = '\u{10FFFD}';
/// This many pictures are kept whole. A trace takes fewer, and which ones depends on their bytes.
const PICTURES: usize = 64;
/// Where a picture's bytes can be.
const PICTURE_KEYS: [&str; 7] = ["data", "hex", "url", "uri", "image", "image_url", "imageUrl"];

/// Reads the rows. Texts longer than most are cut.
pub struct Slim {
    most: usize,
    pictures: usize,
    rows: Vec<Value>,
    /// The last row that isn't JSON. It may only be the last one of all, cut off while it was written.
    bad: bool,
}

/// How long a character is in JSON, and in JSON that is a string in JSON.
fn lengths(c: char) -> (usize, usize) {
    match c {
        '"' | '\\' => (2, 4),
        '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => (2, 3),
        c if u32::from(c) < 0x20 => (6, 7),
        _ => (1, 1),
    }
}

/// Where the tags are that a converter looks for, and its own marks for pictures, which it takes out of any text.
fn tags(s: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    memchr::memchr2_iter(b'<', IMG.as_bytes()[0], s.as_bytes()).filter_map(|i| {
        if s[i..].starts_with(IMG) {
            return Some((i, i + IMG.len()));
        }
        let rest = &s[i + 1..];
        let name = rest.strip_prefix('/').unwrap_or(rest);
        let slash = rest.len() - name.len();
        let all = BOILERPLATE.iter().chain(&["user_query", "summary"]);
        let tag = all.into_iter().find(|t| name.strip_prefix(**t).is_some_and(|r| r.starts_with('>')))?;
        Some((i, i + 1 + slash + tag.len() + 1))
    })
}

impl Slim {
    #[must_use]
    pub fn new(most: usize) -> Slim {
        Slim { most: most.max(8), pictures: 0, rows: vec![], bad: false }
    }

    /// Take one line in. False when this isn't a session in rows, and the rest needn't be read.
    pub fn line(&mut self, line: &str) -> bool {
        if line.chars().all(unicode::is_space) {
            return true;
        }
        if self.bad {
            return false;
        }
        match json::loads(line) {
            Ok(mut v) => {
                self.cut(&mut v, "");
                self.rows.push(v);
            }
            Err(JsonError::Decode) if !self.rows.is_empty() => self.bad = true,
            Err(_) => return false,
        }
        true
    }

    fn cut(&mut self, v: &mut Value, key: &str) {
        match v {
            Value::Str(s) if s.len() > self.most => {
                if PICTURE_KEYS.contains(&key)
                    && let Some(start) = picture(s)
                {
                    self.pictures += 1;
                    if self.pictures > PICTURES {
                        *s = s[..start].into();
                    }
                } else {
                    *s = self.short(s);
                }
            }
            Value::List(l) => l.iter_mut().for_each(|v| self.cut(v, key)),
            Value::Dict(d) => {
                for (k, v) in d.iter_mut() {
                    self.cut(v, k);
                }
            }
            _ => {}
        }
    }

    /// A text with the middle of each long piece between two tags cut out.
    fn short(&self, s: &str) -> String {
        let (mut out, mut at) = (String::new(), 0);
        for (a, b) in tags(s).chain([(s.len(), s.len())]) {
            self.piece(&s[at..a], &mut out);
            out.push_str(&s[a..b]);
            at = b;
        }
        out.shrink_to_fit();
        out
    }

    fn piece(&self, s: &str, out: &mut String) {
        if s.len() <= self.most {
            return out.push_str(s);
        }
        let near = |at: usize| (0..=at).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0);
        let (a, b) = (near(self.most / 2), near(s.len() - self.most / 2));
        let (mut one, mut two) = (0, 0);
        for c in s[a..b].chars() {
            let n = lengths(c);
            (one, two) = (one + n.0, two + n.1);
        }
        let mut hash = DefaultHasher::new();
        s.hash(&mut hash);
        out.push_str(&s[..a]);
        // the quote shows afterwards how many times this was written into JSON
        *out += &format!("{EDGE}{:016x}:{one}:{two}\"{EDGE}", hash.finish());
        out.push_str(&s[b..]);
    }

    /// The session, and how long it is in the shared format without its pictures. None when it isn't one in rows.
    #[must_use]
    pub fn finish(self, id: &str) -> Option<(Session, usize)> {
        let mut s = detect_rows(&self.rows).ok()??;
        drop(self.rows);
        let long = |s: &Session| {
            let text = to_sts(&s.harness, &s.model, &without_pictures(&s.msgs), "", id);
            (unicode::len(&text), hidden(&text))
        };
        let more = long(&s).1;
        finish_beside(&mut s.msgs, true, more).ok()?;
        let (shown, more) = long(&s);
        Some((s, usize::try_from(i64::try_from(shown).ok()? + more).ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::dumps_plain;

    #[test]
    fn cut_and_counted() {
        for c in "\u{1}\u{8}\u{b}\u{c}\u{1f}\u{7f}\"\\\n\r\t é中😀\u{85}\u{2028}/".chars() {
            let whole = format!("{}{}{}", "a".repeat(20), c.to_string().repeat(50), "z".repeat(20));
            let short = Slim::new(16).short(&whole);
            assert!(short.starts_with("aaaaaaaa\u{10FFFD}") && short.ends_with("\u{10FFFD}zzzzzzzz"), "{short}");
            let once = |s: &str| dumps_plain(&s.into());
            let twice = |s: &str| once(&once(s));
            for (long, cut) in [(once(&whole), once(&short)), (twice(&whole), twice(&short))] {
                assert_eq!(unicode::len(&cut) as i64 + hidden(&cut), unicode::len(&long) as i64, "{c:?}");
            }
        }
    }
}

/// Whether a text is a picture's bytes in base64 or hex, or a data: URL of them. Then, the end of a start of it that
/// still is one.
fn picture(s: &str) -> Option<usize> {
    let from = if s.starts_with("data:") { s.find(',')? + 1 } else { 0 };
    let starts = ["iVBORw0KGg", "/9j/", "R0lGODdh", "R0lGODlh", "UklGR", "89504e47", "ffd8ff", "47494638", "52494646"];
    let bytes = &s[from..];
    let coded = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=');
    let is = bytes.len() > 64 && starts.iter().any(|p| bytes.starts_with(p)) && bytes.bytes().all(coded);
    is.then_some(from + 64)
}

/// How much longer a trace would be with what was cut out of it.
fn hidden(text: &str) -> i64 {
    // what stands for a cut is every other part
    let mut more = 0;
    for part in text.split(EDGE).skip(1).step_by(2) {
        let Some((numbers, slashes)) = part.strip_suffix('"').map(|p| (p.trim_end_matches('\\'), p)) else {
            continue;
        };
        let mut n = numbers.split(':').skip(1).map(|n| n.parse::<i64>().unwrap_or(0));
        let (one, two) = (n.next().unwrap_or(0), n.next().unwrap_or(0));
        let written_once = slashes.len() - numbers.len() <= 1;
        more += if written_once { one } else { two } - i64::try_from(unicode::len(part)).unwrap_or(0) - 2;
    }
    more
}
