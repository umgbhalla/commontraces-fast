//! Taking private values out of a trace, and checking what is left.

use std::collections::{BTreeSet, HashMap};

use indexmap::IndexMap;
use memchr::memmem;

use crate::convert::lines;
use crate::json::{self, JsonError, Map, Style, Value, dumps, dumps_plain};
use crate::rules::{self, Kind};
use crate::unicode;

/// What was found, without its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub rule: String,
    pub kind: Kind,
    pub label: String,
}

/// One value that was replaced. This is the original: show it to the person at the keyboard, and never
/// send or log it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replaced {
    pub placeholder: String,
    pub value: String,
    pub kind: Kind,
    pub times: usize,
}

/// Stable placeholders: the same value gets the same [LABEL_n] everywhere.
#[derive(Clone, Debug, Default)]
pub struct Redactor {
    values: IndexMap<String, Replaced>,
    counts: HashMap<String, usize>,
    pub findings: Vec<Finding>,
}

impl Redactor {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// One that numbers on from the placeholders a text already has.
    #[must_use]
    pub fn continuing(text: &str) -> Self {
        let mut red = Self::default();
        for (label, n) in rules::placeholders(text) {
            let most = red.counts.entry(label.to_owned()).or_default();
            *most = n.max(*most);
        }
        red
    }

    pub fn placeholder(&mut self, value: &str, label: &str, kind: Kind, times: usize) -> String {
        if let Some(r) = self.values.get_mut(value) {
            r.times += times;
            return r.placeholder.clone();
        }
        let n = self.counts.entry(label.to_owned()).or_default();
        *n += 1;
        let placeholder = format!("[{label}_{n}]");
        self.values.insert(
            value.to_owned(),
            Replaced { placeholder: placeholder.clone(), value: value.to_owned(), kind, times },
        );
        placeholder
    }

    /// Each value that was replaced, in the order they were met.
    pub fn replaced(&self) -> impl ExactSizeIterator<Item = &Replaced> {
        self.values.values()
    }

    fn found(&mut self, rule: &str, kind: Kind, label: &str) {
        self.findings.push(Finding { rule: rule.into(), kind, label: label.into() });
    }

    /// prefix is context the rules may read but not change: a JSON key, so that {"api_key": "..."} is
    /// still seen as an assigned secret.
    pub fn apply_rules(&mut self, text: &str, prefix: &str) -> String {
        let joined;
        let all = if prefix.is_empty() {
            text
        } else {
            joined = [prefix, text].concat();
            &joined
        };
        let n = prefix.len();
        let mut hits = rules::find(all, false);
        hits.retain(|h| h.start >= n);
        if hits.is_empty() {
            return text.to_owned();
        }
        hits.sort_by_key(|h| (h.start, std::cmp::Reverse(h.end)));
        let (mut out, mut at) = (String::with_capacity(text.len()), n);
        for h in hits {
            if h.start < at {
                continue; // overlaps an earlier, longer match
            }
            out.push_str(&all[at..h.start]);
            out.push_str(&self.placeholder(h.value, h.rule.label, h.rule.kind, 1));
            self.found(h.rule.id, h.rule.kind, h.rule.label);
            at = h.end;
        }
        out.push_str(&all[at..]);
        out
    }

    /// Redact JSON or JSONL string by string, after decoding escapes. Other text: apply_rules.
    pub fn apply_structured(&mut self, text: &str) -> Result<String, JsonError> {
        Ok(match json_rows(text)? {
            Rows::Text => self.apply_rules(text, ""),
            Rows::Whole(v) => dumps_plain(&self.map_strings(&v)),
            Rows::Lines(rows) => {
                let mut out = String::with_capacity(text.len());
                for r in &rows {
                    out.push_str(&dumps_plain(&self.map_strings(r)));
                    out.push('\n');
                }
                out
            }
        })
    }

    fn map_strings(&mut self, v: &Value) -> Value {
        match v {
            Value::Str(s) => Value::Str(self.apply_rules(s, "")),
            Value::List(l) => Value::List(l.iter().map(|x| self.map_strings(x)).collect()),
            Value::Dict(d) => {
                let mut out = Map::with_capacity(d.len());
                for (k, v) in d {
                    let key = self.apply_rules(k, "");
                    let new = match v {
                        Value::Str(s) if is_blob(k, s, d) => v.clone(),
                        // a string value is read with its key, as key=value
                        Value::Str(s) => Value::Str(self.apply_rules(s, &format!("{k}="))),
                        _ => self.map_strings(v),
                    };
                    out.insert(key, new);
                }
                Value::Dict(out)
            }
            _ => v.clone(),
        }
    }

    /// Replace exact strings wherever they stand as whole words in text a person or an agent wrote.
    /// everywhere reaches a trace's own structure too, for a string a person asked to have taken out.
    /// Returns None when nothing was changed.
    pub fn apply_values(
        &mut self,
        text: &str,
        values: &[(String, String)],
        source: &str,
        everywhere: bool,
    ) -> Result<Option<String>, JsonError> {
        let mut todo: Vec<(&str, &str)> = values
            .iter()
            .map(|(v, label)| (unicode::strip(v), label.as_str()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|(v, _)| unsafe_value(v).is_none())
            .collect();
        if todo.is_empty() {
            return Ok(None);
        }
        todo.sort_by_key(|(v, _)| std::cmp::Reverse(unicode::len(v)));
        let (rows, fields) = text_fields(text, everywhere)?;
        let mut texts: Vec<Vec<(bool, String)>> = fields.iter().map(|f| split_packed(&f.text)).collect();
        let mut changed = false;
        for (value, label) in todo {
            let finder = memmem::Finder::new(value);
            let places: Vec<Vec<Vec<usize>>> = texts
                .iter()
                .map(|parts| {
                    parts
                        .iter()
                        .map(|(packed, p)| if *packed { Vec::new() } else { whole_words(p, value, &finder) })
                        .collect()
                })
                .collect();
            let n = places.iter().flatten().map(Vec::len).sum();
            if n == 0 {
                continue;
            }
            let ph = self.placeholder(value, label, Kind::Pii, n);
            for (parts, at) in texts.iter_mut().zip(&places) {
                for ((_, p), at) in parts.iter_mut().zip(at) {
                    if !at.is_empty() {
                        *p = replace_at(p, at, value.len(), &ph);
                    }
                }
            }
            self.found(source, Kind::Pii, label);
            changed = true;
        }
        if !changed {
            return Ok(None);
        }
        let texts = texts.into_iter().map(|parts| parts.into_iter().map(|(_, p)| p).collect()).collect();
        Ok(Some(put_back(&rows, texts, everywhere)))
    }

    /// Replace what a secret scanner found, wherever it stands in a trace's text, in the middle of a
    /// longer string too. Returns None when nothing was changed.
    pub fn apply_secrets(&mut self, text: &str, values: &[String], source: &str) -> Result<Option<String>, JsonError> {
        let mut todo: Vec<&str> =
            values.iter().map(String::as_str).filter(|v| !v.is_empty()).collect::<BTreeSet<_>>().into_iter().collect();
        todo.sort_by_key(|v| std::cmp::Reverse(unicode::len(v)));
        let (rows, fields) = text_fields(text, false)?;
        let mut texts: Vec<String> = fields.into_iter().map(|f| f.text).collect();
        let mut changed = false;
        for value in todo {
            let n: usize = texts.iter().map(|t| t.matches(value).count()).sum();
            if n == 0 {
                continue;
            }
            let ph = self.placeholder(value, "SECRET", Kind::Secret, n);
            for t in &mut texts {
                if t.contains(value) {
                    *t = t.replace(value, &ph);
                }
            }
            self.found(source, Kind::Secret, "SECRET");
            changed = true;
        }
        Ok(changed.then(|| put_back(&rows, texts, false)))
    }
}

/// Why a string a model flagged isn't replaced, or None when it is.
#[must_use]
pub fn unsafe_value(value: &str) -> Option<&'static str> {
    if value.chars().nth(2).is_none() {
        return Some("under 3 characters");
    }
    if rules::has_placeholder(value) || rules::has_half_placeholder(value) {
        return Some("already a placeholder"); // or cut through one, like "/home/[USER_"
    }
    None
}

/// Where value stands in text as a whole word, so "Ann" doesn't turn "Annotate" into "[PERSON_1]otate".
/// Code writes a new line as \n: a word right after one starts a line, though what is before it is a letter.
fn whole_words(text: &str, value: &str, finder: &memmem::Finder) -> Vec<usize> {
    let b = text.as_bytes();
    let word = |i: usize| b[i].is_ascii_alphanumeric() || b[i] == b'_';
    let (mut out, mut at) = (Vec::new(), 0);
    while let Some(i) = finder.find(&b[at..]).map(|i| at + i) {
        let starts = i == 0 || !word(i - 1) || (i >= 2 && b[i - 2] == b'\\' && matches!(b[i - 1], b'n' | b'r' | b't'));
        let end = i + value.len();
        if starts && (end == b.len() || !word(end)) {
            out.push(i);
            at = end;
        } else {
            at = i + 1;
        }
    }
    out
}

fn replace_at(text: &str, places: &[usize], len: usize, with: &str) -> String {
    let (mut out, mut at) = (String::with_capacity(text.len()), 0);
    for &i in places {
        out.push_str(&text[at..i]);
        out.push_str(with);
        at = i + len;
    }
    out + &text[at..]
}

/// Where each packed run stands: 512 or more characters of base64, or anything else as long with no
/// break in it. A model doesn't read these and nothing it tags is replaced inside them.
fn packed_runs(text: &str) -> Vec<(usize, usize)> {
    let b = text.as_bytes();
    let packed = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'=' | b'_' | b'-');
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        let n = b[i..].iter().take_while(|&&c| packed(c)).count();
        if n >= 512 {
            out.push((i, i + n));
        }
        i += n + 1;
    }
    out
}

fn split_packed(text: &str) -> Vec<(bool, String)> {
    let (mut out, mut at) = (Vec::new(), 0);
    for (a, b) in packed_runs(text) {
        out.push((false, text[at..a].to_owned()));
        out.push((true, text[a..b].to_owned()));
        at = b;
    }
    out.push((false, text[at..].to_owned()));
    out
}

/// How a trace was read.
#[derive(Debug)]
pub enum Rows {
    /// JSONL.
    Lines(Vec<Value>),
    /// One JSON document.
    Whole(Value),
    /// Not JSON.
    Text,
}

pub fn json_rows(text: &str) -> Result<Rows, JsonError> {
    if let Some(rows) = lines(text, false)?.filter(|r| !r.is_empty()) {
        return Ok(Rows::Lines(rows));
    }
    Ok(json::loads(text).map_or(Rows::Text, Rows::Whole))
}

/// Whether a string is a picture's bytes. The rules read text; base64 would only cost time and set them
/// off by accident.
fn is_blob(k: &str, v: &str, o: &Map) -> bool {
    if v.starts_with("data:image/") {
        return true;
    }
    if k != "data" {
        return false;
    }
    let null = Value::Null;
    let get = |k: &str| o.get(k).unwrap_or(&null);
    let kind = get("type");
    let kind = if kind.truthy() && kind.py_str().contains('/') {
        kind
    } else {
        ["media_type", "mimeType", "mime_type"].into_iter().map(get).find(|v| v.truthy()).unwrap_or_else(|| get("mime"))
    };
    kind.as_str().is_some_and(|s| s.starts_with("image/"))
}

const STYLES: [Style; 4] = [Style::PLAIN, Style::PLAIN.compact(), Style::ASCII, Style::ASCII.compact()];

/// (object, how it was written) when a string is itself JSON, as a tool call's arguments and many tool
/// results are, and writing it back gives the same string.
fn nested(s: &str) -> Option<(Value, Style)> {
    if s.len() < 2 || !s.starts_with(['{', '[']) || !s.ends_with(['}', ']']) || unicode::len(s) > 4_000_000 {
        return None;
    }
    let v = json::loads(s).ok()?;
    let style = STYLES.into_iter().find(|&style| dumps(&v, style) == s)?;
    Some((v, style))
}

/// o with f(text, the name it stands under) in place of each piece of text a person or an agent wrote, in
/// reading order. JSON inside a string is opened, and written back the way it was. free: inside such JSON,
/// where every key is somebody's own and none is the trace's structure. everywhere: ids, tool names and the
/// model's name count as text too.
struct TextMap<'f> {
    f: &'f mut dyn FnMut(&str, &str) -> String,
    everywhere: bool,
}

impl TextMap<'_> {
    fn map(&mut self, v: &Value, key: &str, free: bool, depth: usize) -> Value {
        match v {
            Value::Str(s) => {
                let inner = if depth < 2 { nested(s) } else { None };
                Value::Str(match inner {
                    None => (self.f)(s, key),
                    Some((v, style)) => dumps(&self.map(&v, key, true, depth + 1), style),
                })
            }
            Value::List(l) => Value::List(l.iter().map(|x| self.map(x, key, free, depth)).collect()),
            Value::Dict(d) => Value::Dict(
                d.iter()
                    .map(|(k, x)| {
                        let new = if self.keep(k, x, d, free) { x.clone() } else { self.map(x, k, free, depth) };
                        (k.clone(), new)
                    })
                    .collect(),
            ),
            _ => v.clone(),
        }
    }

    /// Whether this is a picture's bytes, the trace's own structure, or a tool's name.
    fn keep(&self, k: &str, v: &Value, o: &Map, free: bool) -> bool {
        if v.as_str().is_some_and(|s| is_blob(k, s, o)) {
            return true;
        }
        !free
            && (matches!(k, "type" | "role" | "attachments")
                || (!self.everywhere
                    && (matches!(k, "harness" | "id" | "model" | "toolCallId")
                        || (k == "name" && o.contains_key("arguments")))))
    }
}

/// One piece of text in a trace.
#[derive(Clone, Debug)]
pub struct Field {
    /// Which row it is in, from 0.
    pub row: usize,
    /// The nearest name it stands under, or "".
    pub key: String,
    pub text: String,
}

/// Every piece of text in a trace, in reading order, and what put_back needs. Text that isn't JSON is one.
pub fn text_fields(text: &str, everywhere: bool) -> Result<(Rows, Vec<Field>), JsonError> {
    let rows = json_rows(text)?;
    let mut fields = Vec::new();
    let mut read = |row: usize, v: &Value| {
        let mut f = |s: &str, key: &str| {
            fields.push(Field { row, key: key.to_owned(), text: s.to_owned() });
            s.to_owned()
        };
        TextMap { f: &mut f, everywhere }.map(v, "", false, 0);
    };
    match &rows {
        Rows::Text => fields.push(Field { row: 0, key: String::new(), text: text.to_owned() }),
        Rows::Whole(v) => read(0, v),
        Rows::Lines(l) => l.iter().enumerate().for_each(|(i, v)| read(i, v)),
    }
    Ok((rows, fields))
}

/// The trace again, with texts where text_fields found its fields.
fn put_back(rows: &Rows, texts: Vec<String>, everywhere: bool) -> String {
    let mut texts = texts.into_iter();
    let mut next = |_: &str, _: &str| texts.next().unwrap_or_default();
    let mut put = |v: &Value| dumps_plain(&TextMap { f: &mut next, everywhere }.map(v, "", false, 0));
    match rows {
        Rows::Whole(v) => put(v),
        Rows::Lines(l) => l.iter().map(|v| put(v) + "\n").collect(),
        Rows::Text => next("", ""),
    }
}

/// Every key and string in a value, each string with its key as key=value, one to a line.
pub(crate) fn all_strings(v: &Value) -> String {
    fn walk(v: &Value, out: &mut String) {
        match v {
            Value::Str(s) => {
                out.push_str(s);
                out.push('\n');
            }
            Value::List(l) => l.iter().for_each(|x| walk(x, out)),
            Value::Dict(d) => {
                for (k, v) in d {
                    out.push_str(k);
                    out.push('\n');
                    match v {
                        Value::Str(s) if is_blob(k, s, d) => {}
                        Value::Str(s) => {
                            out.extend([k, "=", s, "\n"]);
                        }
                        _ => walk(v, out),
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = String::new();
    walk(v, &mut out);
    out.pop();
    out
}

/// A secret that survived redaction. line counts from 1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leftover {
    pub rule: &'static str,
    pub label: &'static str,
    pub line: usize,
}

/// The site's gate: secrets that survived redaction, 20 at most. JSON is checked string by string, after
/// decoding escapes, the same way it is redacted.
pub fn scan_secrets(text: &str) -> Result<Vec<Leftover>, JsonError> {
    const MOST: usize = 20;
    let mut out = Vec::new();
    let mut scan = |chunk: &str, row: Option<usize>| {
        for h in rules::find(chunk, true) {
            let line = row.unwrap_or_else(|| chunk[..h.start].matches('\n').count() + 1);
            out.push(Leftover { rule: h.rule.id, label: h.rule.label, line });
            if out.len() >= MOST {
                return true;
            }
        }
        false
    };
    match json_rows(text)? {
        Rows::Text => {
            scan(text, None);
        }
        Rows::Whole(v) => {
            scan(&all_strings(&v), Some(1));
        }
        Rows::Lines(l) => {
            l.iter().enumerate().any(|(i, v)| scan(&all_strings(v), Some(i + 1)));
        }
    }
    Ok(out)
}
