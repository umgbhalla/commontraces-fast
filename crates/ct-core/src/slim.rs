//! Reading a session that is too large to hold: row by row, with only the ends of each long text kept. The converters
//! look at how texts start and end, at the tags in them and at whether two are the same, so the messages come out as
//! they would from the whole session. Where something was cut out stands how long it was.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};

use crate::convert::{BOILERPLATE, ConvertError, IMG, Session, detect_rows};
use crate::json::{self, JsonError, Value, check_utf8};
use crate::pictures::{finish_beside, without_pictures};
use crate::trace::to_sts;
use crate::unicode;

/// Around what stands for a cut. A session can have it too: only the marks that were made here count.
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
    /// What was cut out, by its hash: how long it is in JSON, and in JSON that is a string in JSON.
    cuts: Cuts,
    hashes: RandomState,
    /// The last row that isn't JSON. It may only be the last one of all, cut off while it was written.
    bad: bool,
}

type Cuts = HashMap<u64, (i64, i64)>;

/// How long a character is in JSON, and in JSON that is a string in JSON.
fn lengths(c: char) -> (i64, i64) {
    match c {
        '"' | '\\' => (2, 4),
        '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => (2, 3),
        c if u32::from(c) < 0x20 => (6, 7),
        _ => (1, 1),
    }
}

/// Where the tags are that a converter looks for, its own marks for pictures, which it takes out of any text, and the
/// places of pictures in the shared format.
fn tags(s: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    memchr::memchr3_iter(b'<', b'[', IMG.as_bytes()[0], s.as_bytes()).filter_map(|i| {
        // other characters start with the same byte as a picture's mark
        let rest = &s.as_bytes()[i..];
        if rest.starts_with(IMG.as_bytes()) {
            return Some((i, i + IMG.len()));
        }
        if let Some(n) = rest.strip_prefix(b"[image ") {
            let digits = n.iter().take_while(|b| b.is_ascii_digit()).count();
            return (digits > 0 && n.get(digits) == Some(&b']')).then_some((i, i + 7 + digits + 1));
        }
        let rest = rest.strip_prefix(b"<")?;
        let name = rest.strip_prefix(b"/").unwrap_or(rest);
        let slash = rest.len() - name.len();
        let all = BOILERPLATE.iter().chain(&["user_query", "summary"]);
        let is = |t: &&&str| name.strip_prefix(t.as_bytes()).is_some_and(|r| r.starts_with(b">"));
        let tag = all.into_iter().find(is)?;
        Some((i, i + 1 + slash + tag.len() + 1))
    })
}

/// How far a text goes until this much of it was read, with a run of spaces as one: they are taken off the ends of a
/// text, and are one space in a title.
fn enough(all: impl Iterator<Item = char>, most: usize) -> usize {
    let (mut read, mut far, mut gap) = (0, 0, true);
    for c in all {
        let space = unicode::is_space(c);
        if read >= most && !space {
            break;
        }
        read += if space && gap { 0 } else { c.len_utf8() };
        (gap, far) = (space, far + c.len_utf8());
    }
    far
}

impl Slim {
    #[must_use]
    pub fn new(most: usize) -> Slim {
        Slim { most: most.max(8), pictures: 0, rows: vec![], cuts: Cuts::new(), hashes: RandomState::new(), bad: false }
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
    fn short(&mut self, s: &str) -> String {
        let (mut out, mut at) = (String::new(), 0);
        for (a, b) in tags(s).chain([(s.len(), s.len())]) {
            self.piece(&s[at..a], &mut out);
            out.push_str(&s[a..b]);
            at = b;
        }
        out.shrink_to_fit();
        out
    }

    fn piece(&mut self, s: &str, out: &mut String) {
        if s.len() <= self.most {
            return out.push_str(s);
        }
        let a = enough(s.chars(), self.most / 2);
        let b = s.len() - enough(s.chars().rev(), self.most / 2);
        if a >= b {
            return out.push_str(s);
        }
        let (mut one, mut two) = (0, 0);
        for c in s[a..b].chars() {
            let n = lengths(c);
            (one, two) = (one + n.0, two + n.1);
        }
        // half of a character pair, for which a session with pictures is refused
        let half = check_utf8(&s[a..b]).err().and_then(|half| half.stand_in());
        // and a text with a tag's start in it is trimmed. In front of the mark it can't be one of the tags
        let kept: String = half.into_iter().chain(s[a..b].contains('<').then_some('<')).collect();
        let n = i64::try_from(unicode::len(&kept)).unwrap_or(0);
        (one, two) = (one - n, two - n);
        let hash = self.hashes.hash_one(s);
        self.cuts.insert(hash, (one, two));
        out.push_str(&s[..a]);
        out.push_str(&kept);
        // the quote shows afterwards how many times this was written into JSON
        *out += &format!("{EDGE}{hash:016x}\"{EDGE}");
        out.push_str(&s[b..]);
    }

    /// The session, and how long it is in the shared format without its pictures. None when it isn't one in rows.
    ///
    /// # Errors
    /// The same as when it is read whole.
    pub fn finish(self, id: &str) -> Result<Option<(Session, usize)>, ConvertError> {
        let Some(mut s) = detect_rows(&self.rows)? else { return Ok(None) };
        drop(self.rows);
        let cuts = &self.cuts;
        let long = |s: &Session| {
            let text = to_sts(&s.harness, &s.model, &without_pictures(&s.msgs), "", id);
            (unicode::len(&text), hidden(&text, cuts))
        };
        let more = long(&s).1;
        finish_beside(&mut s.msgs, true, more)?;
        let (shown, more) = long(&s);
        let all = i64::try_from(shown).unwrap_or(i64::MAX).saturating_add(more);
        Ok(Some((s, usize::try_from(all).unwrap_or(0))))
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
fn hidden(text: &str, cuts: &Cuts) -> i64 {
    let mut more = 0;
    for (i, _) in text.match_indices(EDGE) {
        let rest = &text[i + EDGE.len_utf8()..];
        let Some(n) = rest.get(..16).and_then(|h| u64::from_str_radix(h, 16).ok()).and_then(|h| cuts.get(&h)) else {
            continue;
        };
        let slashes = rest[16..].bytes().take_while(|b| *b == b'\\').count();
        if !rest[16 + slashes..].strip_prefix('"').is_some_and(|r| r.starts_with(EDGE)) {
            continue;
        }
        // the mark is two edges, the hash, and the quote with what is before it
        let shown = 2 + 16 + i64::try_from(slashes).unwrap_or(0) + 1;
        more += if slashes <= 1 { n.0 } else { n.1 } - shown;
    }
    more
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::dumps_plain;

    #[test]
    fn cut_and_counted() {
        for c in "\u{1}\u{8}\u{b}\u{c}\u{1f}\u{7f}\"\\\n\r\t é中😀\u{85}\u{2028}/".chars() {
            let whole = format!("{}{}{}", "a".repeat(20), c.to_string().repeat(50), "z".repeat(20));
            let mut slim = Slim::new(16);
            let short = slim.short(&whole);
            assert!(short.starts_with("aaaaaaaa\u{10FFFD}") && short.ends_with("\u{10FFFD}zzzzzzzz"), "{short}");
            let once = |s: &str| dumps_plain(&s.into());
            let twice = |s: &str| once(&once(s));
            for (long, cut) in [(once(&whole), once(&short)), (twice(&whole), twice(&short))] {
                assert_eq!(unicode::len(&cut) as i64 + hidden(&cut, &slim.cuts), unicode::len(&long) as i64, "{c:?}");
            }
        }
    }
}
