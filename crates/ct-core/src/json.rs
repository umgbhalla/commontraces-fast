//! JSON the way Python's json module reads and writes it.
//!
//! The site's hash of a trace is taken over json.dumps's output, and what a session's text looks like after
//! cleaning is json.dumps's output too, so the details matter: NaN and Infinity are read and written, whole
//! numbers have no upper size, a key given twice keeps its first place and its last value, and floats are
//! written the way repr writes them.
//!
//! A Python string can hold half of a surrogate pair (a JavaScript agent that cut an emoji in two writes one).
//! A Rust string can't, so a lone "\ud83d" is kept as the character 0x100000 above it, in a private plane, and
//! written back as the escape it was. [check_utf8] refuses text that holds one where Python would fail to encode it.

use std::fmt::Write as _;

use indexmap::IndexMap;

/// A dict: in the order its keys arrived.
pub type Map = IndexMap<String, Value>;

/// Deeper than this and Python's own walk over the value runs out of stack.
pub const MAX_DEPTH: usize = 900;
/// Python refuses to turn a longer run of digits into an int.
const MAX_DIGITS: usize = 4300;
const LONE: u32 = 0x10_0000;

/// Any JSON value.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    /// A whole number too big for an i64, as its digits.
    Big(Box<str>),
    Float(f64),
    Str(String),
    List(Vec<Value>),
    Dict(Map),
}

pub(crate) static NULL: Value = Value::Null;

impl Value {
    /// Python's truth test.
    #[must_use]
    pub fn truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Int(n) => *n != 0,
            Value::Big(_) => true,
            Value::Float(f) => *f != 0.0,
            Value::Str(s) => !s.is_empty(),
            Value::List(l) => !l.is_empty(),
            Value::Dict(d) => !d.is_empty(),
        }
    }

    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        if let Value::Str(s) = self { Some(s) } else { None }
    }

    #[must_use]
    pub fn as_dict(&self) -> Option<&Map> {
        if let Value::Dict(d) = self { Some(d) } else { None }
    }

    pub fn as_dict_mut(&mut self) -> Option<&mut Map> {
        if let Value::Dict(d) = self { Some(d) } else { None }
    }

    #[must_use]
    pub fn as_list(&self) -> Option<&[Value]> {
        if let Value::List(l) = self { Some(l) } else { None }
    }

    /// A number as a float, for a score or a time.
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(n) => Some(*n as f64),
            Value::Float(f) => Some(*f),
            Value::Big(s) => s.parse().ok(),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        if let Value::Int(n) = self { Some(*n) } else { None }
    }

    /// The value under a key: null for a missing key, and for anything that isn't a dict.
    #[must_use]
    pub fn at(&self, key: &str) -> &Value {
        self.as_dict().and_then(|d| d.get(key)).unwrap_or(&NULL)
    }

    /// Whether this is this very string.
    #[must_use]
    pub fn is(&self, s: &str) -> bool {
        self.as_str() == Some(s)
    }

    /// Python's str().
    #[must_use]
    pub fn py_str(&self) -> String {
        match self {
            Value::Str(s) => s.clone(),
            other => other.py_repr(),
        }
    }

    fn py_repr(&self) -> String {
        match self {
            Value::Null => "None".into(),
            Value::Bool(true) => "True".into(),
            Value::Bool(false) => "False".into(),
            Value::Int(n) => n.to_string(),
            Value::Big(s) => s.to_string(),
            Value::Float(f) if f.is_nan() => "nan".into(),
            Value::Float(f) if f.is_infinite() => if *f > 0.0 { "inf" } else { "-inf" }.into(),
            Value::Float(f) => float_repr(*f),
            Value::Str(s) => str_repr(s),
            Value::List(l) => format!("[{}]", l.iter().map(Value::py_repr).collect::<Vec<_>>().join(", ")),
            Value::Dict(d) => {
                let items: Vec<_> = d.iter().map(|(k, v)| format!("{}: {}", str_repr(k), v.py_repr())).collect();
                format!("{{{}}}", items.join(", "))
            }
        }
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Str(s.to_owned())
    }
}
impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::Str(s)
    }
}
impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}
impl From<i64> for Value {
    fn from(n: i64) -> Self {
        Value::Int(n)
    }
}
impl From<usize> for Value {
    fn from(n: usize) -> Self {
        Value::Int(i64::try_from(n).unwrap_or(i64::MAX))
    }
}
impl From<f64> for Value {
    fn from(f: f64) -> Self {
        Value::Float(f)
    }
}
impl From<Map> for Value {
    fn from(m: Map) -> Self {
        Value::Dict(m)
    }
}
impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(l: Vec<T>) -> Self {
        Value::List(l.into_iter().map(Into::into).collect())
    }
}
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(o: Option<T>) -> Self {
        o.map_or(Value::Null, Into::into)
    }
}

/// A dict from pairs, in order.
#[macro_export]
macro_rules! dict {
    ($($k:expr => $v:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut m = $crate::json::Map::new();
        $( m.insert(String::from($k), $crate::json::Value::from($v)); )*
        m
    }};
}

/// Python's repr of a string.
#[must_use]
pub fn str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if crate::unicode::is_printable(c) => out.push(c),
            c => {
                let n = lone_of(c).map_or(c as u32, u32::from);
                let _ = if n < 0x100 {
                    write!(out, "\\x{n:02x}")
                } else if n < 0x10000 {
                    write!(out, "\\u{n:04x}")
                } else {
                    write!(out, "\\U{n:08x}")
                };
            }
        }
    }
    out.push(quote);
    out
}

/// The half of a surrogate pair that a stand-in character is for.
fn lone_of(c: char) -> Option<u16> {
    let n = c as u32;
    if (LONE + 0xD800..=LONE + 0xDFFF).contains(&n) { u16::try_from(n - LONE).ok() } else { None }
}

/// Text that Python couldn't write as UTF-8, because half of a character pair is in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoneSurrogate(pub u16);

impl LoneSurrogate {
    /// The character that is in a text for it.
    pub(crate) fn stand_in(&self) -> Option<char> {
        char::from_u32(LONE + u32::from(self.0))
    }
}

impl std::fmt::Display for LoneSurrogate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "it holds half of a character (\\u{:04x}), which can't be written as UTF-8", self.0)
    }
}
impl std::error::Error for LoneSurrogate {}

/// What Python's str.encode() checks before a string can be hashed, saved or sent.
pub fn check_utf8(s: &str) -> Result<(), LoneSurrogate> {
    // Every stand-in is F4 8D A0..BF xx in UTF-8, and nothing else starts that way.
    for i in memchr::memmem::find_iter(s.as_bytes(), b"\xF4\x8D") {
        if let Some(half) = s[i..].chars().next().and_then(lone_of) {
            return Err(LoneSurrogate(half));
        }
    }
    Ok(())
}

/// Python's encode("utf-8", "replace"): a lone half becomes a question mark.
#[must_use]
pub fn utf8_or_question_marks(s: &str) -> std::borrow::Cow<'_, str> {
    if check_utf8(s).is_ok() {
        return s.into();
    }
    s.chars().map(|c| if lone_of(c).is_some() { '?' } else { c }).collect::<String>().into()
}

/// Why text couldn't be read as JSON.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonError {
    /// It isn't JSON: Python's JSONDecodeError.
    Decode,
    /// It is, but Python gives up on it all the same: too many digits in one number, or nested too deep.
    Limit,
}

impl std::fmt::Display for JsonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            JsonError::Decode => "it isn't JSON",
            JsonError::Limit => "it holds a number with too many digits, or JSON nested too deep",
        })
    }
}
impl std::error::Error for JsonError {}

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
}

/// json.loads.
pub fn loads(text: &str) -> Result<Value, JsonError> {
    let mut p = Parser { text, bytes: text.as_bytes(), at: 0 };
    p.space();
    let v = p.value(0)?;
    p.space();
    if p.at == p.bytes.len() { Ok(v) } else { Err(JsonError::Decode) }
}

impl Parser<'_> {
    fn space(&mut self) {
        while matches!(self.bytes.get(self.at), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn word(&mut self, w: &str, v: Value) -> Result<Value, JsonError> {
        if self.bytes[self.at..].starts_with(w.as_bytes()) {
            self.at += w.len();
            Ok(v)
        } else {
            Err(JsonError::Decode)
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, JsonError> {
        if depth > MAX_DEPTH {
            return Err(JsonError::Limit);
        }
        match self.bytes.get(self.at) {
            Some(b'"') => {
                self.at += 1;
                self.string().map(Value::Str)
            }
            Some(b'{') => self.dict(depth),
            Some(b'[') => self.list(depth),
            Some(b'n') => self.word("null", Value::Null),
            Some(b't') => self.word("true", Value::Bool(true)),
            Some(b'f') => self.word("false", Value::Bool(false)),
            Some(b'N') => self.word("NaN", Value::Float(f64::NAN)),
            Some(b'I') => self.word("Infinity", Value::Float(f64::INFINITY)),
            Some(b'-') if self.bytes.get(self.at + 1) == Some(&b'I') => {
                self.word("-Infinity", Value::Float(f64::NEG_INFINITY))
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(JsonError::Decode),
        }
    }

    fn digits(&self, mut i: usize) -> usize {
        while matches!(self.bytes.get(i), Some(b'0'..=b'9')) {
            i += 1;
        }
        i
    }

    fn number(&mut self) -> Result<Value, JsonError> {
        let start = self.at;
        let first = start + usize::from(self.bytes[start] == b'-');
        let mut end = match self.bytes.get(first) {
            Some(b'0') => first + 1,
            Some(b'1'..=b'9') => self.digits(first),
            _ => return Err(JsonError::Decode),
        };
        let whole = end;
        if self.bytes.get(end) == Some(&b'.') && matches!(self.bytes.get(end + 1), Some(b'0'..=b'9')) {
            end = self.digits(end + 1);
        }
        if matches!(self.bytes.get(end), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(self.bytes.get(end + 1), Some(b'+' | b'-')));
            let e = self.digits(end + 1 + sign);
            if e > end + 1 + sign {
                end = e;
            }
        }
        self.at = end;
        let s = &self.text[start..end];
        if end > whole {
            return s.parse().map(Value::Float).map_err(|_| JsonError::Decode);
        }
        if let Ok(n) = s.parse() {
            return Ok(Value::Int(n));
        }
        if whole - first > MAX_DIGITS {
            return Err(JsonError::Limit);
        }
        Ok(Value::Big(s.into()))
    }

    fn hex4(&self, i: usize) -> Option<u32> {
        let h = self.bytes.get(i..i + 4)?;
        h.iter().try_fold(0, |n, &b| Some(n * 16 + (b as char).to_digit(16)?))
    }

    /// The rest of a string whose opening quote has been read.
    fn string(&mut self) -> Result<String, JsonError> {
        let mut out = String::new();
        loop {
            let from = self.at;
            let rest = &self.bytes[from..];
            let n = rest.iter().position(|&b| b == b'"' || b == b'\\' || b < 0x20).ok_or(JsonError::Decode)?;
            out.push_str(&self.text[from..from + n]);
            self.at = from + n + 1;
            match rest[n] {
                b'"' => return Ok(out),
                b'\\' => {}
                _ => return Err(JsonError::Decode),
            }
            let esc = *self.bytes.get(self.at).ok_or(JsonError::Decode)?;
            self.at += 1;
            out.push(match esc {
                b'"' => '"',
                b'\\' => '\\',
                b'/' => '/',
                b'b' => '\u{8}',
                b'f' => '\u{c}',
                b'n' => '\n',
                b'r' => '\r',
                b't' => '\t',
                b'u' => {
                    let mut n = self.hex4(self.at).ok_or(JsonError::Decode)?;
                    self.at += 4;
                    if (0xD800..0xDC00).contains(&n)
                        && self.bytes[self.at..].starts_with(b"\\u")
                        && let Some(low @ 0xDC00..=0xDFFF) = self.hex4(self.at + 2)
                    {
                        n = 0x10000 + ((n - 0xD800) << 10) + (low - 0xDC00);
                        self.at += 6;
                    }
                    char::from_u32(n).or_else(|| char::from_u32(n + LONE)).ok_or(JsonError::Decode)?
                }
                _ => return Err(JsonError::Decode),
            });
        }
    }

    fn list(&mut self, depth: usize) -> Result<Value, JsonError> {
        self.at += 1;
        let mut out = Vec::new();
        self.space();
        if self.bytes.get(self.at) == Some(&b']') {
            self.at += 1;
            return Ok(Value::List(out));
        }
        loop {
            self.space();
            out.push(self.value(depth + 1)?);
            self.space();
            match self.bytes.get(self.at) {
                Some(b',') => self.at += 1,
                Some(b']') => {
                    self.at += 1;
                    return Ok(Value::List(out));
                }
                _ => return Err(JsonError::Decode),
            }
        }
    }

    fn dict(&mut self, depth: usize) -> Result<Value, JsonError> {
        self.at += 1;
        let mut out = Map::new();
        self.space();
        if self.bytes.get(self.at) == Some(&b'}') {
            self.at += 1;
            return Ok(Value::Dict(out));
        }
        loop {
            self.space();
            if self.bytes.get(self.at) != Some(&b'"') {
                return Err(JsonError::Decode);
            }
            self.at += 1;
            let key = self.string()?;
            self.space();
            if self.bytes.get(self.at) != Some(&b':') {
                return Err(JsonError::Decode);
            }
            self.at += 1;
            self.space();
            let v = self.value(depth + 1)?;
            out.insert(key, v);
            self.space();
            match self.bytes.get(self.at) {
                Some(b',') => self.at += 1,
                Some(b'}') => {
                    self.at += 1;
                    return Ok(Value::Dict(out));
                }
                _ => return Err(JsonError::Decode),
            }
        }
    }
}

/// The arguments of json.dumps that commontraces uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub ascii: bool,
    pub compact: bool,
    pub sort: bool,
    pub indent: Option<usize>,
}

impl Style {
    /// json.dumps(o, ensure_ascii=False)
    pub const PLAIN: Style = Style { ascii: false, compact: false, sort: false, indent: None };
    /// json.dumps(o)
    pub const ASCII: Style = Style { ascii: true, ..Style::PLAIN };
    /// What the hash of a trace is taken over.
    pub const SORTED: Style = Style { sort: true, ..Style::PLAIN };

    #[must_use]
    pub const fn compact(self) -> Style {
        Style { compact: true, ..self }
    }
    #[must_use]
    pub const fn indented(self, by: usize) -> Style {
        Style { indent: Some(by), ..self }
    }
}

/// json.dumps.
#[must_use]
pub fn dumps(v: &Value, style: Style) -> String {
    let mut out = String::new();
    write_value(&mut out, v, style, 0);
    out
}

/// json.dumps(o, ensure_ascii=False)
#[must_use]
pub fn dumps_plain(v: &Value) -> String {
    dumps(v, Style::PLAIN)
}

fn new_line(out: &mut String, style: Style, level: usize) {
    if let Some(by) = style.indent {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', by * level));
    }
}

fn comma(out: &mut String, style: Style) {
    out.push(',');
    if !style.compact && style.indent.is_none() {
        out.push(' ');
    }
}

fn write_value(out: &mut String, v: &Value, style: Style, level: usize) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Int(n) => {
            let _ = write!(out, "{n}");
        }
        Value::Big(s) => out.push_str(s),
        Value::Float(f) if f.is_nan() => out.push_str("NaN"),
        Value::Float(f) if f.is_infinite() => out.push_str(if *f > 0.0 { "Infinity" } else { "-Infinity" }),
        Value::Float(f) => out.push_str(&float_repr(*f)),
        Value::Str(s) => write_str(out, s, style.ascii),
        Value::List(l) if l.is_empty() => out.push_str("[]"),
        Value::List(l) => {
            out.push('[');
            for (i, x) in l.iter().enumerate() {
                if i > 0 {
                    comma(out, style);
                }
                new_line(out, style, level + 1);
                write_value(out, x, style, level + 1);
            }
            new_line(out, style, level);
            out.push(']');
        }
        Value::Dict(d) => write_dict(out, d, style, level),
    }
}

fn write_dict(out: &mut String, d: &Map, style: Style, level: usize) {
    if d.is_empty() {
        out.push_str("{}");
        return;
    }
    let mut items: Vec<_> = d.iter().collect();
    if style.sort {
        items.sort_by(|a, b| a.0.cmp(b.0));
    }
    out.push('{');
    for (i, (k, v)) in items.into_iter().enumerate() {
        if i > 0 {
            comma(out, style);
        }
        new_line(out, style, level + 1);
        write_str(out, k, style.ascii);
        out.push_str(if style.compact { ":" } else { ": " });
        write_value(out, v, style, level + 1);
    }
    new_line(out, style, level);
    out.push('}');
}

fn write_str(out: &mut String, s: &str, ascii: bool) {
    out.push('"');
    let mut from = 0;
    for (i, &b) in s.as_bytes().iter().enumerate() {
        let short = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x8 => "\\b",
            0xC => "\\f",
            0..0x20 => "",
            0x7F.. if ascii => "",
            _ => continue,
        };
        if i < from {
            continue; // the rest of a character that is already written
        }
        out.push_str(&s[from..i]);
        from = i + 1;
        if !short.is_empty() {
            out.push_str(short);
            continue;
        }
        let c = s[i..].chars().next().unwrap_or_default();
        from = i + c.len_utf8();
        if let Some(half) = lone_of(c) {
            let _ = write!(out, "\\u{half:04x}");
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                let _ = write!(out, "\\u{unit:04x}");
            }
        }
    }
    out.push_str(&s[from..]);
    out.push('"');
}

/// float.__repr__ for a finite float: the shortest digits that read back the same, with an exponent
/// from 1e16 up and under 1e-4.
#[must_use]
pub fn float_repr(f: f64) -> String {
    let sci = format!("{f:e}");
    let (digits, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    if (-4..16).contains(&exp) {
        let s = format!("{f}");
        return if s.contains('.') { s } else { s + ".0" };
    }
    format!("{digits}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
}
