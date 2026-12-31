//! Looking into JSON without reading all of it. A value is known by where it starts, so what comes after the
//! part that is wanted is never read, and text that stops in the middle (the head of a huge row, or a row still
//! being written) gives what is there. It is for showing a session: the converters read with json::loads.

use std::borrow::Cow;

use memchr::memchr2;

/// A JSON value, from its first byte on to wherever the text ends.
#[derive(Clone, Copy, Debug)]
pub struct Raw<'a>(&'a [u8]);

/// Text with at most so many bytes, and whether that cut it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Head {
    pub text: String,
    pub cut: bool,
}

fn after_space(b: &[u8]) -> &[u8] {
    let n = b.iter().position(|c| !matches!(c, b' ' | b'\t' | b'\n' | b'\r'));
    &b[n.unwrap_or(b.len())..]
}

/// How long the string at the start of b is, with its quotes. All of b when nothing closes it.
fn string_len(b: &[u8]) -> usize {
    let mut at = 1;
    while let Some(n) = b.get(at..).and_then(|rest| memchr2(b'"', b'\\', rest)) {
        at += n;
        if b[at] == b'"' {
            return at + 1;
        }
        at += 2;
    }
    b.len()
}

/// How long the value at the start of b is.
fn value_len(b: &[u8]) -> usize {
    match b.first() {
        Some(b'"') => string_len(b),
        Some(b'{' | b'[') => {
            let (mut at, mut depth) = (0, 0_usize);
            while let Some(c) = b.get(at) {
                match c {
                    b'"' => {
                        at += string_len(&b[at..]);
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return at + 1;
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
            b.len()
        }
        _ => b.iter().position(|c| matches!(c, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r')).unwrap_or(b.len()),
    }
}

impl<'a> Raw<'a> {
    /// The value that text starts with.
    #[must_use]
    pub fn of(text: &'a [u8]) -> Option<Self> {
        let text = after_space(text);
        (!text.is_empty()).then_some(Raw(text))
    }

    #[must_use]
    pub fn is_dict(self) -> bool {
        self.0[0] == b'{'
    }

    #[must_use]
    pub fn is_list(self) -> bool {
        self.0[0] == b'['
    }

    #[must_use]
    pub fn is_str(self) -> bool {
        self.0[0] == b'"'
    }

    /// The value as it is written.
    #[must_use]
    pub fn source(self) -> &'a [u8] {
        &self.0[..value_len(self.0)]
    }

    /// Python's truth of it.
    #[must_use]
    pub fn truthy(self) -> bool {
        match self.0[0] {
            b'"' => self.0.get(1) != Some(&b'"'),
            open @ (b'{' | b'[') => after_space(&self.0[1..]).first() != Some(&(open + 2)),
            b'n' | b'f' => false,
            b't' => true,
            _ => self.number() != Some(0.0),
        }
    }

    #[must_use]
    pub fn number(self) -> Option<f64> {
        std::str::from_utf8(self.source()).ok()?.parse().ok()
    }

    /// What is in a dict. Nothing when it isn't one.
    #[must_use]
    pub fn entries(self) -> Entries<'a> {
        Entries(Walk { rest: if self.is_dict() { &self.0[1..] } else { b"" }, on_value: false })
    }

    /// What is in a list. Nothing when it isn't one.
    #[must_use]
    pub fn items(self) -> Items<'a> {
        Items(Walk { rest: if self.is_list() { &self.0[1..] } else { b"" }, on_value: false })
    }

    /// The values under some keys. It reads no further than the last of them.
    #[must_use]
    pub fn pick<const N: usize>(self, keys: [&str; N]) -> [Option<Raw<'a>>; N] {
        let (mut out, mut left) = ([None; N], N);
        for (k, v) in self.entries() {
            if let Some(i) = keys.iter().position(|want| *want == k)
                && out[i].replace(v).is_none()
            {
                left -= 1;
                if left == 0 {
                    break;
                }
            }
        }
        out
    }

    #[must_use]
    pub fn get(self, key: &str) -> Option<Raw<'a>> {
        self.pick([key])[0]
    }

    #[must_use]
    pub fn is(self, text: &str) -> bool {
        self.is_str() && self.str(text.len() + 1).text == text
    }

    /// The start of a string: at most most bytes of it. Empty for anything else.
    #[must_use]
    pub fn str(self, most: usize) -> Head {
        let mut out = Head::default();
        if !self.is_str() {
            return out;
        }
        let mut b = &self.0[1..];
        loop {
            let room = most - out.text.len();
            // a little more than there is room for, so a character isn't taken for a broken one
            let window = &b[..b.len().min(room + 4)];
            let stop = memchr2(b'"', b'\\', window);
            let plain = &window[..stop.unwrap_or(window.len())];
            let said = if stop.is_none() { whole_chars(plain) } else { plain };
            push(&mut out, &String::from_utf8_lossy(said), most);
            let Some(stop) = stop else {
                out.cut = true; // by the limit, or because the text ends here
                return out;
            };
            if window[stop] == b'"' || out.cut {
                return out;
            }
            let (c, len) = unescape(&b[stop..]);
            push(&mut out, c.encode_utf8(&mut [0; 4]), most);
            if out.cut {
                return out;
            }
            b = b.get(stop + len..).unwrap_or_default();
        }
    }

    /// A string whole, whatever its length.
    #[must_use]
    pub fn string(self) -> String {
        self.str(usize::MAX - 8).text
    }
}

/// Without the start of a character at its end that the rest is missing of.
fn whole_chars(b: &[u8]) -> &[u8] {
    match std::str::from_utf8(b) {
        Err(e) if e.error_len().is_none() => &b[..e.valid_up_to()],
        _ => b,
    }
}

pub(crate) fn push(out: &mut Head, s: &str, most: usize) {
    let mut n = s.len().min(most - out.text.len());
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    out.text.push_str(&s[..n]);
    out.cut |= n < s.len();
}

/// The character an escape stands for, and how long the escape is. Half a surrogate pair is U+FFFD.
fn unescape(b: &[u8]) -> (char, usize) {
    let unit = |at: usize| {
        let digits = b.get(at..at + 4).filter(|d| d.iter().all(u8::is_ascii_hexdigit))?;
        u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
    };
    let c = match b.get(1) {
        Some(b'n') => '\n',
        Some(b't') => '\t',
        Some(b'r') => '\r',
        Some(b'b') => '\u{8}',
        Some(b'f') => '\u{c}',
        Some(b'u') => {
            let Some(high) = unit(2) else { return ('\u{FFFD}', b.len().min(6)) };
            if (0xD800..0xDC00).contains(&high)
                && b.get(6..8) == Some(b"\\u")
                && let Some(low @ 0xDC00..=0xDFFF) = unit(8)
            {
                let both = 0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00);
                return (char::from_u32(both).unwrap_or('\u{FFFD}'), 12);
            }
            return (char::from_u32(high).unwrap_or('\u{FFFD}'), 6);
        }
        Some(&c) if c.is_ascii() => c as char,
        _ => '\u{FFFD}',
    };
    (c, 2)
}

/// Where a walk through a dict or a list is.
struct Walk<'a> {
    rest: &'a [u8],
    /// Whether rest starts with the value given last, which is only passed over when the next one is wanted.
    on_value: bool,
}

impl<'a> Walk<'a> {
    /// On to the next entry. None at the end, or where it stops being JSON.
    fn next(&mut self) -> Option<&'a [u8]> {
        let mut rest = self.rest;
        if self.on_value {
            rest = after_space(&rest[value_len(rest)..]);
            rest = after_space(rest.strip_prefix(b",").unwrap_or_default());
        } else {
            rest = after_space(rest);
        }
        self.on_value = true;
        self.rest = rest;
        (!matches!(rest.first(), None | Some(b'}' | b']' | b',' | b':'))).then_some(rest).or_else(|| {
            (self.rest, self.on_value) = (b"", false);
            None
        })
    }
}

pub struct Items<'a>(Walk<'a>);

impl<'a> Iterator for Items<'a> {
    type Item = Raw<'a>;
    fn next(&mut self) -> Option<Raw<'a>> {
        self.0.next().map(Raw)
    }
}

pub struct Entries<'a>(Walk<'a>);

impl<'a> Iterator for Entries<'a> {
    type Item = (Cow<'a, str>, Raw<'a>);
    fn next(&mut self) -> Option<Self::Item> {
        let at = self.0.next().filter(|r| r[0] == b'"')?;
        let len = string_len(at);
        let key = &at[1..(len - 1).max(1)];
        let key = match std::str::from_utf8(key) {
            Ok(k) if !k.contains('\\') => Cow::Borrowed(k),
            _ => Cow::Owned(Raw(at).string()),
        };
        self.0.rest = after_space(after_space(&at[len..]).strip_prefix(b":").unwrap_or_default());
        Some((key, Raw::of(self.0.rest)?))
    }
}
