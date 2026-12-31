//! Native session files to the shared format's messages (Hugging Face's Session Trace Simple Format).
//!
//! A message is a dict and stays one here, since what a trace holds under each key is whatever the agent
//! wrote there. Where the Python would stop with a TypeError or an AttributeError on a file that isn't laid
//! out as its agent lays files out, these return ConvertError::Shape.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use crate::dict;
use crate::json::{self, JsonError, LoneSurrogate, Map, NULL, Value, dumps_plain};
use crate::pictures::finish;
use crate::unicode::{is_space, strip};

/// Stands where a picture was, until finish() gives it its number.
pub const IMG: &str = "\u{e000}";
/// Stands where Codex kept its reasoning encrypted, with no summary to show.
pub const NO_REASONING: &str = "[reasoning]";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConvertError {
    /// Python's ValueError, with its words.
    Unrecognised(&'static str),
    /// A field held something its agent never puts there.
    Shape(&'static str),
    Json(JsonError),
    Text(LoneSurrogate),
}

impl std::fmt::Display for ConvertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConvertError::Unrecognised(s) => f.write_str(s),
            ConvertError::Shape(s) => write!(f, "it isn't laid out the way its agent writes sessions: {s}"),
            ConvertError::Json(e) => e.fmt(f),
            ConvertError::Text(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for ConvertError {}
impl From<JsonError> for ConvertError {
    fn from(e: JsonError) -> Self {
        ConvertError::Json(e)
    }
}
impl From<LoneSurrogate> for ConvertError {
    fn from(e: LoneSurrogate) -> Self {
        ConvertError::Text(e)
    }
}

pub type Result<T> = std::result::Result<T, ConvertError>;
/// One message of a trace.
pub type Msg = Map;
/// A converter's answer: the messages, and the model.
pub type Read = (Vec<Msg>, Value);

fn shape<T>(what: &'static str) -> Result<T> {
    Err(ConvertError::Shape(what))
}

/// v.get(k): null for a missing key, an error for anything that isn't a dict.
pub fn get<'a>(v: &'a Value, k: &str) -> Result<&'a Value> {
    match v {
        Value::Dict(d) => Ok(d.get(k).unwrap_or(&NULL)),
        _ => shape("a value where an object should be"),
    }
}

/// v.get(k) or {}
pub fn get_dict<'a>(v: &'a Value, k: &str) -> Result<&'a Value> {
    static EMPTY: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| Value::Dict(Map::new()));
    Ok(or(get(v, k)?, &EMPTY))
}

/// a or b
#[must_use]
pub fn or<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if a.truthy() { a } else { b }
}

/// v.get(k) or []
pub fn items<'a>(v: &'a Value, k: &str) -> Result<&'a [Value]> {
    match get(v, k)? {
        Value::List(l) => Ok(l),
        v if !v.truthy() => Ok(&[]),
        _ => shape("a value where a list should be"),
    }
}

/// v.get(k) or [], for a loop that passes over whatever isn't a dict: a dict's keys and a string's
/// characters aren't.
fn dict_items<'a>(v: &'a Value, k: &str) -> Result<&'a [Value]> {
    if matches!(get(v, k)?, Value::Dict(_) | Value::Str(_)) { Ok(&[]) } else { items(v, k) }
}

/// v.get(k, default)
fn get_or(v: &Value, k: &str, default: Value) -> Result<Value> {
    match v {
        Value::Dict(d) => Ok(d.get(k).cloned().unwrap_or(default)),
        _ => shape("a value where an object should be"),
    }
}

fn has(v: &Value, k: &str) -> bool {
    v.as_dict().is_some_and(|d| d.contains_key(k))
}

/// Whether Python could use this as a key or in a set.
fn hashable(v: &Value) -> Result<&Value> {
    if matches!(v, Value::List(_) | Value::Dict(_)) { shape("a list where a name should be") } else { Ok(v) }
}

/// "\n".join(parts)
fn join_all(parts: &[Value]) -> Result<String> {
    let strs = parts.iter().map(|v| v.as_str().ok_or(ConvertError::Shape("text that isn't a string")));
    Ok(strs.collect::<Result<Vec<_>>>()?.join("\n"))
}

/// "\n".join(x for x in parts if x)
pub fn join_some<'a>(parts: impl IntoIterator<Item = &'a Value>) -> Result<String> {
    let strs = parts
        .into_iter()
        .filter(|v| v.truthy())
        .map(|v| v.as_str().ok_or(ConvertError::Shape("text that isn't a string")));
    Ok(strs.collect::<Result<Vec<_>>>()?.join("\n"))
}

/// The same for strings: the empty ones are left out.
#[must_use]
pub fn join_strs<S: AsRef<str>>(parts: impl IntoIterator<Item = S>) -> String {
    let mut out = String::new();
    for p in parts {
        let p = p.as_ref();
        if !p.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(p);
        }
    }
    out
}

/// JSONL rows, or None if a line isn't JSON. Lines end at "\n" only: JSON allows U+2028 and friends inside
/// a string. lenient drops a last line that was cut off mid-write.
pub fn lines(raw: &str, lenient: bool) -> std::result::Result<Option<Vec<Value>>, JsonError> {
    let mut out = Vec::new();
    let mut rows = raw.split('\n').filter(|ln| !ln.chars().all(is_space)).peekable();
    while let Some(ln) = rows.next() {
        match json::loads(ln) {
            Ok(v) => out.push(v),
            Err(JsonError::Decode) if lenient && !out.is_empty() && rows.peek().is_none() => break,
            Err(JsonError::Decode) => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    Ok(Some(out))
}

/// A file's bytes, when a content block carries them, in any of the shapes agents write.
pub struct Blob {
    pub kind: String,
    pub data: String,
    pub name: String,
}

fn first_str(b: &Value, keys: &[&str]) -> String {
    keys.iter().map(|k| b.at(k)).find(|v| v.truthy()).map(Value::py_str).unwrap_or_default()
}

/// A picture given only by path, link or file id has no bytes here.
#[must_use]
pub fn blob_of(b: &Value) -> Option<Blob> {
    let name = first_str(b, &["filename", "name", "title"]);
    let src = b.at("source");
    if let Some(data) = src.at("data").as_str()
        && (!has(src, "type") || src.at("type").is("base64"))
    {
        return Some(Blob { kind: first_str(src, &["media_type"]), data: data.into(), name }); // Anthropic
    }
    for k in ["image_url", "imageUrl", "url", "uri", "image"] {
        // OpenAI, Codex, Continue, OpenCode: a data: URL
        let u = b.at(k);
        let u = if has(u, "url") { u.at("url") } else { u };
        if let Some(s) = u.as_str()
            && s.starts_with("data:")
            && crate::unicode::head(s, 120).contains(";base64,")
        {
            let (kind, data) = (s.find(';')?, s.find(',')?);
            return Some(Blob { kind: s.get(5..kind)?.into(), data: s[data + 1..].into(), name });
        }
        if u.at("__type").is("Uint8Array")
            && let Some(hex) = u.at("hex").as_str()
        {
            let raw = from_hex(hex)?; // Cursor CLI
            return Some(Blob { kind: first_str(b, &["mimeType", "mediaType"]), data: B64.encode(raw), name });
        }
    }
    let inline = or(b.at("inlineData"), b.at("inline_data")); // Gemini
    if let Some(data) = inline.at("data").as_str() {
        return Some(Blob { kind: first_str(inline, &["mimeType", "mime_type"]), data: data.into(), name });
    }
    // pi, Goose, Cline, MCP tools
    let kind =
        ["mimeType", "mime_type", "media_type", "mediaType", "mime"].iter().map(|k| b.at(k)).find(|v| v.truthy());
    match (b.at("data").as_str(), kind.and_then(Value::as_str)) {
        (Some(data), Some(kind)) if kind.contains('/') => Some(Blob { kind: kind.into(), data: data.into(), name }),
        _ => None,
    }
}

/// bytes.fromhex: pairs of digits, with space allowed between them.
#[must_use]
pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() / 2);
    let mut b = s.bytes().peekable();
    loop {
        while b.next_if(|c| matches!(c, b' ' | 9..=13)).is_some() {}
        let Some(hi) = b.next() else { return Some(out) };
        let digit = |c: u8| (c as char).to_digit(16);
        out.push(u8::try_from(digit(hi)? * 16 + digit(b.next()?)?).ok()?);
    }
}

/// Where the pictures met on the way go, or None to leave them be.
pub type Att<'a> = Option<&'a mut Vec<Value>>;

fn keep_blob(b: &Value, att: &mut Att) -> bool {
    let Some(att) = att else { return false };
    let Some(blob) = blob_of(b) else { return false };
    att.push(dict! { "type" => blob.kind, "data" => blob.data, "name" => blob.name }.into());
    true
}

/// The text of a message's content. Given a list, att collects the pictures met on the way, and IMG marks
/// where each stood.
#[must_use]
pub fn text_of(content: &Value, mut att: Att) -> String {
    match content {
        Value::Null => String::new(),
        Value::Str(s) => s.clone(),
        Value::List(l) => {
            let mut parts = Vec::new();
            for b in l {
                match b {
                    Value::Str(s) => parts.push(s.clone()),
                    Value::Dict(d) => {
                        if keep_blob(b, &mut att) {
                            parts.push(IMG.into());
                        } else if first_str(b, &["type"]).contains("image") {
                            parts.push("[image]".into());
                        } else if let Some(s) = b.at("text").as_str() {
                            parts.push(s.into());
                        } else if let Some(c) = d.get("content") {
                            parts.push(text_of(c, att.as_deref_mut()));
                        } else if let Some(c) = d.get("output") {
                            parts.push(text_of(c, att.as_deref_mut()));
                        }
                    }
                    _ => {}
                }
            }
            join_strs(parts)
        }
        Value::Dict(_) => {
            if keep_blob(content, &mut att) {
                return IMG.into();
            }
            text_of(or(or(content.at("text"), content.at("content")), content.at("output")), att)
        }
        other => other.py_str(),
    }
}

/// Blocks harnesses inject into user turns: instructions files, memory, environment details. They are long,
/// mostly about the uploader's machine, and not part of the task.
pub(crate) const BOILERPLATE: [&str; 6] = [
    "system-reminder",
    "environment_context",
    "environment_details",
    "user_instructions",
    "INSTRUCTIONS",
    "permissions instructions",
];

fn next_boilerplate(text: &str, from: usize) -> Option<(usize, usize)> {
    memchr::memchr_iter(b'<', &text.as_bytes()[from..]).map(|i| from + i).find_map(|i| {
        let rest = &text[i + 1..];
        BOILERPLATE.iter().position(|t| rest.strip_prefix(t).is_some_and(|r| r.starts_with('>'))).map(|t| (i, t))
    })
}

/// Take those blocks out, each with the space after it. The text is read once, whatever the tags in it.
fn clean(text: &str) -> String {
    if !text.contains('<') {
        return text.to_owned();
    }
    let (mut out, mut pos, mut unclosed) = (String::new(), 0, [false; BOILERPLATE.len()]);
    let mut found = next_boilerplate(text, 0);
    while let Some((start, tag)) = found {
        let name = BOILERPLATE[tag];
        let after = start + name.len() + 2;
        let end = if unclosed[tag] { None } else { text[after..].find(&format!("</{name}>")) };
        let Some(end) = end else {
            unclosed[tag] = true; // nothing closes it from here on, so nothing closes a later one either
            found = next_boilerplate(text, after);
            continue;
        };
        out.push_str(&text[pos..start]);
        let rest = &text[after + end + name.len() + 3..];
        pos = text.len() - rest.trim_start_matches(is_space).len();
        found = next_boilerplate(text, pos);
    }
    out.push_str(&text[pos..]);
    strip(&out).to_owned()
}

/// What stands between each <user_query> and its </user_query>.
#[must_use]
pub fn user_queries(text: &str) -> Vec<&str> {
    const OPEN: &str = "<user_query>";
    const CLOSE: &str = "</user_query>";
    let (mut out, mut rest) = (Vec::new(), text);
    while let Some((_, after)) = rest.split_once(OPEN) {
        let Some((said, more)) = after.split_once(CLOSE) else { break };
        out.push(strip(said));
        rest = more;
    }
    out
}

/// A tool call's arguments as the string a trace keeps them in.
#[must_use]
pub fn args(a: &Value) -> String {
    a.as_str().map_or_else(|| dumps_plain(a), str::to_owned)
}

/// {"id": ..., "function": {"name": ..., "arguments": ...}}
#[must_use]
pub fn tool_call(id: &Value, name: &Value, arguments: String) -> Value {
    dict! { "id" => id.clone(), "function" => dict! { "name" => name.clone(), "arguments" => arguments } }.into()
}

/// One message. What has nothing in it is left out.
#[must_use]
pub fn msg(role: impl Into<Value>, content: impl AsRef<str>, more: Vec<(&str, Value)>) -> Msg {
    let (role, content) = (role.into(), content.as_ref());
    let content = if role.is("user") || role.is("system") { clean(content) } else { content.to_owned() };
    let mut m = dict! { "role" => role, "content" => content };
    for (k, v) in more {
        let nothing = match &v {
            Value::Null => true,
            Value::Str(s) => s.is_empty(),
            Value::List(l) => l.is_empty(),
            _ => false,
        };
        if !nothing {
            m.insert(k.into(), v);
        }
    }
    m
}

/// A message's value under a key.
#[must_use]
pub fn field<'a>(m: &'a Msg, k: &str) -> &'a Value {
    m.get(k).unwrap_or(&NULL)
}

/// A message's content.
#[must_use]
pub fn content(m: &Msg) -> &str {
    field(m, "content").as_str().unwrap_or("")
}

fn has_content(m: &Msg) -> bool {
    field(m, "content").truthy()
}

/// The last message, when it is the assistant's.
pub fn last_assistant(msgs: &mut [Msg]) -> Option<&mut Msg> {
    msgs.last_mut().filter(|m| field(m, "role").is("assistant"))
}

fn add_calls(m: &mut Msg, calls: Vec<Value>) -> Result<()> {
    match m.entry("toolCalls".into()).or_insert_with(|| Value::List(Vec::new())) {
        Value::List(l) => l.extend(calls),
        _ => return shape("tool calls that aren't a list"),
    }
    Ok(())
}

/// Whether a message is the model saying or doing something: text, a picture, reasoning or a tool call. A
/// call that failed leaves a message with none of them.
#[must_use]
pub fn has_reply(m: &Msg) -> bool {
    if !field(m, "role").is("assistant") {
        return false;
    }
    let words = |k: &str| {
        let v = field(m, k);
        if v.truthy() { v.py_str() } else { String::new() }
    };
    let (said, think) = (words("content"), words("reasoningContent"));
    let think = strip(&think);
    !strip(&said).is_empty()
        || field(m, "attachments").truthy()
        || field(m, "toolCalls").truthy()
        || (!think.is_empty() && think != NO_REASONING)
}

/// One Anthropic-style message (string or content blocks): Claude Code, and Cline, Roo and Kilo.
fn add_anthropic(msgs: &mut Vec<Msg>, assistant: bool, content: &Value, model: &Value, merge: bool) -> Result<()> {
    let one;
    let blocks: &[Value] = if let Value::List(l) = content {
        l
    } else {
        let text = if content.truthy() { content.clone() } else { "".into() };
        one = [dict! { "type" => "text", "text" => text }.into()];
        &one
    };
    if assistant {
        let (mut text, mut think, mut calls) = (vec![], vec![], vec![]);
        for b in blocks {
            match b.at("type").as_str() {
                Some("text") => text.push(get_or(b, "text", "".into())?),
                Some("thinking" | "redacted_thinking") => {
                    think.push(or(b.at("thinking"), &"[redacted thinking]".into()).clone());
                }
                Some("tool_use") => {
                    let input = get_or(b, "input", Map::new().into())?;
                    calls.push(tool_call(b.at("id"), b.at("name"), args(&input)));
                }
                _ => {}
            }
        }
        if let Some(prev) = last_assistant(msgs).filter(|_| merge) {
            // Claude Code writes one line per content block
            if !text.is_empty() {
                let all = join_some(std::iter::once(field(prev, "content")).chain(&text))?;
                prev.insert("content".into(), all.into());
            }
            if !think.is_empty() {
                let all = join_some(std::iter::once(field(prev, "reasoningContent")).chain(&think))?;
                prev.insert("reasoningContent".into(), all.into());
            }
            if !calls.is_empty() {
                add_calls(prev, calls)?;
            }
        } else {
            msgs.push(msg(
                "assistant",
                join_all(&text)?,
                vec![
                    ("reasoningContent", join_all(&think)?.into()),
                    ("toolCalls", calls.into()),
                    ("model", model.clone()),
                ],
            ));
        }
        return Ok(());
    }
    let mut plain = Vec::new();
    for b in blocks {
        if b.at("type").is("tool_result") {
            let mut att = Vec::new();
            let text = text_of(b.at("content"), Some(&mut att));
            msgs.push(msg(
                "tool",
                text,
                vec![("toolCallId", b.at("tool_use_id").clone()), ("attachments", att.into())],
            ));
        } else {
            plain.push(b.clone());
        }
    }
    if !plain.is_empty() {
        let mut att = Vec::new();
        push_said(msgs, "user", &text_of(&Value::List(plain), Some(&mut att)), att);
    }
    Ok(())
}

/// Add a message, unless there is nothing in it.
pub fn push_said(msgs: &mut Vec<Msg>, role: &str, text: &str, att: Vec<Value>) {
    let m = msg(role, text, vec![("attachments", att.into())]);
    if has_content(&m) {
        msgs.push(m);
    }
}

fn from_claude_code(rows: &[Value]) -> Result<Read> {
    let (mut msgs, mut model, mut last_id) = (Vec::<Msg>::new(), Value::Null, Value::Null);
    for r in rows {
        let (t, m) = (r.at("type"), get_dict(r, "message")?);
        let meta = r.at("isMeta").truthy();
        if t.is("user")
            && meta
            && !msgs.is_empty()
            && let Value::List(blocks) = get(m, "content")?
        {
            // The harness's own rows are left out, except what it shows the model there: the pages of
            // a PDF a tool read arrive as pictures in the row after the tool's result.
            let shown = blocks.iter().filter(|b| b.as_dict().is_some() && blob_of(b).is_some()).cloned().collect();
            let mut att = Vec::new();
            let marks = text_of(&Value::List(shown), Some(&mut att));
            if let Some(last) = msgs.last_mut().filter(|_| !att.is_empty()) {
                let all = join_some([field(last, "content"), &marks.into()])?;
                last.insert("content".into(), all.into());
                let mut have = field(last, "attachments").as_list().unwrap_or_default().to_vec();
                have.append(&mut att);
                last.insert("attachments".into(), have.into());
            }
        }
        if meta || !(t.is("user") || t.is("assistant")) {
            continue;
        }
        if t.is("assistant") {
            model = or(get(m, "model")?, &model).clone();
            let id = m.at("id");
            add_anthropic(&mut msgs, true, m.at("content"), m.at("model"), id.truthy() && *id == last_id)?;
            last_id = id.clone();
        } else {
            last_id = Value::Null;
            add_anthropic(&mut msgs, false, get(m, "content")?, &NULL, false)?;
        }
    }
    Ok((msgs, model))
}

fn from_anthropic_messages(list: &[Value]) -> Result<Read> {
    let mut msgs = Vec::new();
    for m in list {
        add_anthropic(&mut msgs, get(m, "role")?.is("assistant"), m.at("content"), m.at("model"), false)?;
    }
    Ok((msgs, Value::Null))
}

/// Gemini API Content parts (Qwen Code records).
fn gemini_parts(msgs: &mut Vec<Msg>, role: &Value, parts: &[Value], model: &Value) -> Result<()> {
    let (mut text, mut think, mut calls, mut att) = (vec![], vec![], vec![], vec![]);
    for p in parts.iter().filter(|p| p.as_dict().is_some()) {
        if has(p, "functionCall") {
            let fc = get_dict(p, "functionCall")?;
            let a = get_or(fc, "args", Map::new().into())?;
            calls.push(tool_call(fc.at("id"), fc.at("name"), args(&a)));
        } else if has(p, "functionResponse") {
            let fr = get_dict(p, "functionResponse")?;
            let resp = get(fr, "response")?;
            let out = if has(resp, "output") { resp.at("output") } else { resp };
            let mut seen = Vec::new(); // what the tool showed: pictures ride inside the response
            let marks = text_of(fr.at("parts"), Some(&mut seen));
            msgs.push(msg(
                "tool",
                join_strs([args(out), marks]),
                vec![("toolCallId", fr.at("id").clone()), ("attachments", seen.into())],
            ));
        } else if p.at("thought").truthy() {
            think.push(get_or(p, "text", "".into())?);
        } else if has(p, "text") {
            text.push(p.at("text").clone());
        } else if blob_of(p).is_some() {
            text.push(text_of(p, Some(&mut att)).into());
        }
    }
    if role.is("model") || role.is("assistant") {
        if !(text.is_empty() && think.is_empty() && calls.is_empty()) {
            msgs.push(msg(
                "assistant",
                join_all(&text)?,
                vec![
                    ("reasoningContent", join_all(&think)?.into()),
                    ("toolCalls", calls.into()),
                    ("model", model.clone()),
                    ("attachments", att.into()),
                ],
            ));
        }
    } else if !text.is_empty() {
        push_said(msgs, "user", &join_all(&text)?, att);
    }
    Ok(())
}

fn from_qwen(rows: &[Value]) -> Result<Read> {
    let (mut msgs, mut model) = (Vec::new(), Value::Null);
    for r in rows {
        let (t, m) = (r.at("type"), r.at("message"));
        if !(t.is("user") || t.is("assistant") || t.is("tool_result"))
            || m.as_dict().is_none()
            || r.at("isSidechain").truthy()
        {
            continue;
        }
        let sub = r.at("subtype");
        if t.is("user") && !(*sub == Value::Null || sub.is("mid_turn_user_message") || sub.is("realtime_message")) {
            continue;
        }
        model = or(r.at("model"), &model).clone();
        gemini_parts(&mut msgs, &get_or(m, "role", t.clone())?, dict_items(m, "parts")?, r.at("model"))?;
    }
    Ok((msgs, model))
}

/// The pictures among a message's attachments or a tool's results.
fn copilot_held(list: &[Value], assets: &HashMap<String, &Value>, att: &mut Vec<Value>) -> Result<String> {
    let mut had: HashSet<String> = HashSet::new();
    let mut marks = Vec::new();
    for x in list {
        let Value::Dict(d) = x else { continue };
        let mut d = d.clone();
        if let Some(asset) = assets.get(&dumps_plain(hashable(x.at("assetId"))?)) {
            for (k, v) in asset.as_dict().into_iter().flatten() {
                if k == "data" || k == "mimeType" {
                    d.insert(k.clone(), v.clone());
                }
            }
        }
        if let Some(blob) = blob_of(&Value::Dict(d))
            && had.insert(blob.data.clone())
        {
            att.push(dict! { "type" => blob.kind, "data" => blob.data, "name" => blob.name }.into());
            marks.push(IMG);
        }
    }
    Ok(marks.join("\n"))
}

fn from_copilot(rows: &[Value]) -> Result<Read> {
    let (mut msgs, mut model) = (Vec::new(), Value::Null);
    let mut assets = HashMap::new();
    for r in rows.iter().filter(|r| r.at("type").is("session.binary_asset")) {
        let d = get_dict(r, "data")?;
        if r.at("data").as_dict().is_some() {
            assets.insert(dumps_plain(hashable(d.at("assetId"))?), d);
        }
    }
    for r in rows {
        let d = get_dict(r, "data")?;
        match r.at("type").as_str() {
            Some("user.message") => {
                let mut att = Vec::new();
                let marks = copilot_held(dict_items(d, "attachments")?, &assets, &mut att)?;
                push_said(&mut msgs, "user", &join_strs([text_of(d.at("content"), None), marks]), att);
            }
            Some("assistant.message") => {
                model = or(get(d, "model")?, &model).clone();
                let mut calls = Vec::new();
                for c in items(d, "toolRequests")? {
                    let a = get_or(c, "arguments", Map::new().into())?;
                    calls.push(tool_call(c.at("toolCallId"), c.at("name"), args(&a)));
                }
                msgs.push(msg(
                    "assistant",
                    text_of(d.at("content"), None),
                    vec![
                        ("reasoningContent", d.at("reasoningText").clone()),
                        ("toolCalls", calls.into()),
                        ("model", d.at("model").clone()),
                    ],
                ));
            }
            Some("tool.execution_complete") => {
                let res = get_dict(d, "result")?;
                let mut att = Vec::new();
                let mut out;
                if res.as_dict().is_some() {
                    out = text_of(or(res.at("content"), res.at("detailedContent")), None);
                    let shown = [items(res, "contents")?, items(res, "binaryResultsForLlm")?].concat();
                    let marks = copilot_held(&shown, &assets, &mut att)?;
                    out = join_strs([out, marks]);
                } else {
                    out = text_of(res, None);
                }
                if out.is_empty() && d.at("error").truthy() {
                    out = "error: ".to_owned() + &text_of(get(d.at("error"), "message")?, None);
                }
                msgs.push(msg(
                    "tool",
                    out,
                    vec![("toolCallId", d.at("toolCallId").clone()), ("attachments", att.into())],
                ));
            }
            _ => {}
        }
    }
    Ok((msgs, model))
}

/// OpenAI-style tool calls: {"id", "function": {"name", "arguments"}}
fn openai_calls(m: &Value, key: &str) -> Result<Vec<Value>> {
    items(m, key)?
        .iter()
        .map(|c| {
            let f = get_dict(c, "function")?;
            let a = get_or(f, "arguments", "".into())?;
            Ok(tool_call(c.at("id"), f.at("name"), args(&a)))
        })
        .collect()
}

fn from_continue(obj: &Value) -> Result<Read> {
    let (mut msgs, model, mut think) = (Vec::new(), obj.at("chatModelTitle").clone(), String::new());
    for item in items(obj, "history")? {
        if !item.truthy() {
            continue;
        }
        let m = get_dict(item, "message")?;
        let role = get(m, "role")?;
        match role.as_str() {
            Some("thinking") => think += &text_of(m.at("content"), None),
            Some("tool") => {
                let text = text_of(m.at("content"), None);
                msgs.push(msg("tool", text, vec![("toolCallId", m.at("toolCallId").clone())]));
            }
            Some(who @ ("user" | "assistant")) => {
                let calls = openai_calls(m, "toolCalls")?;
                let mut att = Vec::new();
                let text = text_of(m.at("content"), Some(&mut att));
                let theirs = who == "assistant";
                let some = theirs || !calls.is_empty();
                let new = msg(
                    who,
                    text,
                    vec![
                        ("reasoningContent", if theirs { think.as_str() } else { "" }.into()),
                        ("toolCalls", calls.into()),
                        ("attachments", att.into()),
                    ],
                );
                if some || has_content(&new) {
                    msgs.push(new);
                }
                think.clear();
            }
            _ => {}
        }
    }
    Ok((msgs, model))
}

/// Newer Gemini CLI writes a JSONL event log: metadata, message records, and $set / $patch updates. Rebuild
/// the final message list.
fn gemini_jsonl(rows: &[Value]) -> Result<Vec<Value>> {
    let (mut order, mut by_id) = (Vec::new(), HashMap::<String, Value>::new());
    for r in rows {
        if matches!(r.at("type").as_str(), Some("user" | "gemini" | "info" | "error" | "warning")) && has(r, "id") {
            let id = dumps_plain(hashable(r.at("id"))?);
            if !by_id.contains_key(&id) {
                order.push(id.clone());
            }
            by_id.insert(id, r.clone());
        }
        let patch = r.at("$patch");
        if patch.as_dict().is_none() {
            continue;
        }
        let one = [patch.clone()];
        let updates = match patch.at("updates") {
            Value::List(l) if !l.is_empty() => l,
            v if !v.truthy() => &one[..],
            Value::Dict(_) | Value::Str(_) => &[],
            _ => return shape("updates that aren't a list"),
        };
        for u in updates.iter().filter(|u| u.as_dict().is_some()) {
            let id = dumps_plain(hashable(u.at("id"))?);
            if let Some(m) = by_id.get_mut(&id).and_then(Value::as_dict_mut) {
                for k in u.as_dict().into_iter().flat_map(Map::keys) {
                    if k == "content" || k == "toolCalls" {
                        m.insert(k.clone(), u.at(k).clone());
                    }
                }
            }
        }
        match patch.at("removeIds") {
            Value::Str(s) => s.chars().for_each(|c| drop(by_id.remove(&dumps_plain(&c.to_string().into())))),
            Value::Dict(d) => d.keys().for_each(|k| drop(by_id.remove(&dumps_plain(&k.as_str().into())))),
            _ => {
                for id in items(patch, "removeIds")? {
                    by_id.remove(&dumps_plain(hashable(id)?));
                }
            }
        }
    }
    Ok(order.iter().filter_map(|id| by_id.get(id).cloned()).collect())
}

fn from_codex(rows: &[Value]) -> Result<Read> {
    let (mut msgs, mut model) = (Vec::<Msg>::new(), Value::Null);
    for r in rows {
        let rt = r.at("type");
        if rt.is("turn_context") {
            model = or(get(get_dict(r, "payload")?, "model")?, &model).clone();
            continue;
        }
        let p = if has(r, "payload") { r.at("payload") } else { r };
        if rt.is("event_msg") || rt.is("session_meta") || rt.is("compacted") || p.as_dict().is_none() {
            continue;
        }
        // With rollout_image_blobs on, Codex keeps pictures in a database of its own and leaves a stand-in
        // picture here, with a line-level "images" list. A stand-in isn't uploaded.
        let aside = r.at("images").as_list().is_some_and(|l| !l.is_empty());
        let mut seen = Vec::new();
        let mut read = |v: &Value| text_of(v, if aside { None } else { Some(&mut seen) });
        match p.at("type").as_str() {
            Some("message") => {
                let role = get_or(p, "role", "user".into())?;
                if role.is("developer") || role.is("system") {
                    continue; // harness system prompt, not part of the task
                }
                let text = read(p.at("content"));
                let m = msg(role, text, vec![("attachments", seen.into())]);
                if has_content(&m) {
                    msgs.push(m);
                }
            }
            Some("reasoning") => {
                let mut txt = text_of(p.at("summary"), None);
                if txt.is_empty() {
                    txt = text_of(p.at("content"), None);
                }
                if let Some(last) = last_assistant(&mut msgs).filter(|m| !has_content(m)) {
                    if !txt.is_empty() {
                        // several in a row are one step: each adds to it, and one with nothing changes nothing
                        let had = field(last, "reasoningContent");
                        if had.truthy() && !had.is(NO_REASONING) {
                            txt = format!("{}\n{txt}", had.py_str());
                        }
                        last.insert("reasoningContent".into(), txt.into());
                    }
                } else {
                    let think = if txt.is_empty() { NO_REASONING.to_owned() } else { txt };
                    msgs.push(msg("assistant", "", vec![("reasoningContent", think.into())]));
                }
            }
            Some(t @ ("function_call" | "custom_tool_call" | "local_shell_call")) => {
                let a = if t == "function_call" { p.at("arguments") } else { or(p.at("input"), p.at("action")) };
                let shell = Value::from("shell");
                let call = tool_call(or(p.at("call_id"), p.at("id")), or(p.at("name"), &shell), args(a));
                if let Some(last) = last_assistant(&mut msgs) {
                    add_calls(last, vec![call])?;
                } else {
                    msgs.push(msg("assistant", "", vec![("toolCalls", vec![call].into())]));
                }
            }
            Some("function_call_output" | "custom_tool_call_output" | "local_shell_call_output") => {
                let mut out = p.at("output");
                if out.as_dict().is_some() {
                    out = or(or(out.at("content_items"), out.at("content")), out.at("output"));
                }
                let text = read(out);
                msgs.push(msg(
                    "tool",
                    text,
                    vec![("toolCallId", p.at("call_id").clone()), ("attachments", seen.into())],
                ));
            }
            Some("image_generation_call") => {
                if let Some(data) = p.at("result").as_str().filter(|s| !s.is_empty()) {
                    let att: Value = dict! { "type" => "image/png", "data" => data, "name" => "" }.into();
                    msgs.push(msg("assistant", IMG, vec![("attachments", vec![att].into())]));
                }
            }
            _ => {}
        }
    }
    Ok((msgs, model))
}

fn from_gemini(list: &[Value]) -> Result<Read> {
    let (mut msgs, mut model) = (Vec::new(), Value::Null);
    for m in list {
        model = or(get(m, "model")?, &model).clone();
        match m.at("type").as_str() {
            Some("user") => {
                let mut att = Vec::new();
                let text = text_of(m.at("content"), Some(&mut att));
                msgs.push(msg("user", text, vec![("attachments", att.into())]));
            }
            Some("gemini" | "model" | "assistant") => {
                let mut think = Vec::new();
                for x in items(m, "thoughts")? {
                    let part = |k| get_or(x, k, "".into()).map(|v| v.py_str());
                    think.push(format!("{}: {}", part("subject")?, part("description")?));
                }
                let (mut calls, mut results) = (Vec::new(), Vec::new());
                for c in items(m, "toolCalls")? {
                    let a = get_or(c, "args", Map::new().into())?;
                    calls.push(tool_call(c.at("id"), c.at("name"), args(&a)));
                    let mut att = Vec::new();
                    let text = match c.at("result") {
                        Value::List(res) => gemini_result(res, &mut att)?,
                        v => text_of(v, Some(&mut att)),
                    };
                    results.push(msg(
                        "tool",
                        text,
                        vec![("toolCallId", c.at("id").clone()), ("attachments", att.into())],
                    ));
                }
                let mut att = Vec::new();
                let text = text_of(m.at("content"), Some(&mut att));
                msgs.push(msg(
                    "assistant",
                    text,
                    vec![
                        ("reasoningContent", think.join("\n").into()),
                        ("toolCalls", calls.into()),
                        ("model", m.at("model").clone()),
                        ("attachments", att.into()),
                    ],
                ));
                msgs.append(&mut results);
            }
            _ => {}
        }
    }
    Ok((msgs, model))
}

/// A picture is inside the function's response, or the part after it.
fn gemini_result(res: &[Value], att: &mut Vec<Value>) -> Result<String> {
    let mut bits = Vec::new();
    for x in res.iter().filter(|x| x.as_dict().is_some()) {
        let fr = x.at("functionResponse");
        if fr.as_dict().is_some() {
            bits.push(text_of(get(get_dict(fr, "response")?, "output")?, None));
            bits.push(text_of(fr.at("parts"), Some(att)));
        } else {
            bits.push(text_of(x, Some(att)));
        }
    }
    Ok(join_strs(bits))
}

/// What stands before a summary the harness made of earlier messages, which the model reads as a message
/// from the user. The words are pi's; Antigravity's summaries get the same ones.
fn summary_words(kind: &str) -> Option<&'static str> {
    match kind {
        "compaction" => Some("The conversation history before this point was compacted into the following summary:"),
        "branch_summary" => Some("The following is a summary of a branch that this conversation came back from:"),
        _ => None,
    }
}

/// The message that keeps a summary where the harness made it. What it sums up is still there, before it.
#[must_use]
pub fn summed_up(kind: &str, text: &str) -> Msg {
    let text = strip(text);
    let text = text.strip_prefix("<summary>").unwrap_or(text);
    let text = strip(text.strip_suffix("</summary>").unwrap_or(text)); // Antigravity's come with the tags on
    let words = summary_words(kind).unwrap_or_default();
    msg("user", format!("{words}\n\n<summary>\n{text}\n</summary>"), vec![])
}

/// The rows on a pi session's final branch. Going back in pi (/tree) and trying something else keeps both
/// attempts in the file, each row naming the one before it. pi goes on from the last row, so the
/// conversation is what leads to that one. Files without those names are one conversation already.
fn pi_branch(rows: &[Value]) -> Vec<&Value> {
    let other = |r: &&Value| !r.at("type").is("session");
    let id = |r: &Value| r.at("id").as_str().map(str::to_owned);
    let by_id: HashMap<String, &Value> = rows.iter().filter(other).filter_map(|r| Some((id(r)?, r))).collect();
    if by_id.is_empty() || !rows.iter().filter(other).all(|r| id(r).is_some() && has(r, "parentId")) {
        return rows.iter().collect();
    }
    let (mut on, mut at) = (HashSet::new(), rows.iter().rfind(other));
    while let Some(r) = at {
        if !on.insert(id(r)) {
            break;
        }
        at = r.at("parentId").as_str().and_then(|p| by_id.get(p).copied());
    }
    rows.iter().filter(|r| !other(r) || on.contains(&id(r))).collect()
}

/// (messages, model, harness) of a pi session or a trace in the shared format.
pub fn from_pi_or_sts(rows: &[Value]) -> Result<(Vec<Msg>, Value, Value)> {
    let (mut msgs, mut model, mut harness) = (Vec::new(), Value::Null, Value::Null);
    let mut seen = 0; // pictures so far: the next one's marker says seen + 1
    for r in pi_branch(rows) {
        let kind = r.at("type").as_str().unwrap_or("");
        if let Some(said) = r.at("summary").as_str().filter(|s| summary_words(kind).is_some() && !strip(s).is_empty()) {
            msgs.push(summed_up(kind, said));
            continue;
        }
        if kind == "session" {
            harness = r.at("harness").clone();
            model = or(r.at("model"), &model).clone();
            continue;
        }
        let m = r.at("message");
        if kind != "message" || m.as_dict().is_none() {
            continue;
        }
        let role = m.at("role");
        // A trace in the shared format has its pictures beside the text, already numbered.
        let mut att: Vec<Value> = m
            .at("attachments")
            .as_list()
            .unwrap_or_default()
            .iter()
            .filter(|a| a.as_dict().is_some())
            .cloned()
            .collect();
        let mut said = m.at("content").clone();
        if let Value::Str(s) = &mut said {
            for j in 0..att.len() {
                *s = s.replacen(&format!("[image {}]", seen + j + 1), IMG, 1);
            }
        }
        seen += att.len();
        if role.is("toolResult") || role.is("tool") {
            let text = text_of(&said, Some(&mut att));
            msgs.push(msg("tool", text, vec![("toolCallId", m.at("toolCallId").clone()), ("attachments", att.into())]));
            continue;
        }
        let (mut text, mut think) = (Vec::new(), vec![or(m.at("reasoningContent"), &"".into()).clone()]);
        let mut calls = match m.at("toolCalls") {
            // list(), which also takes a string or a dict apart
            Value::Str(s) => s.chars().map(|c| c.to_string().into()).collect(),
            Value::Dict(d) => d.keys().map(|k| k.as_str().into()).collect(),
            _ => items(m, "toolCalls")?.to_vec(),
        };
        if let Value::List(blocks) = &said {
            for b in blocks {
                match b.at("type").as_str() {
                    Some("toolCall") => {
                        let a = get_or(b, "arguments", Map::new().into())?;
                        calls.push(tool_call(b.at("id"), b.at("name"), args(&a)));
                    }
                    Some("thinking") => think.push(get_or(b, "thinking", "".into())?),
                    _ => text.push(text_of(&Value::List(vec![b.clone()]), Some(&mut att))),
                }
            }
        } else {
            text.push(text_of(&said, Some(&mut att)));
        }
        let known = role.is("user") || role.is("assistant") || role.is("system");
        let new = msg(
            if known { role.clone() } else { "user".into() },
            join_strs(text),
            vec![
                ("reasoningContent", join_some(&think)?.into()),
                ("toolCalls", calls.into()),
                ("model", m.at("model").clone()),
                ("attachments", att.into()),
            ],
        );
        // pi keeps a row for a call that failed, with nothing in it but the error. It isn't a step, and the
        // model it was sent to isn't the one that did the work.
        if role.is("assistant") && !has_reply(&new) && !field(&new, "reasoningContent").truthy() {
            continue;
        }
        model = or(m.at("model"), &model).clone();
        msgs.push(new);
    }
    Ok((msgs, model, harness))
}

fn from_openai_messages(list: &[Value]) -> Result<Read> {
    let mut msgs = Vec::new();
    for m in list {
        let role = match get(m, "role")?.as_str() {
            Some("function" | "tool") => "tool",
            Some("assistant") => "assistant",
            Some("system") => "system",
            _ => "user",
        };
        let calls = openai_calls(m, "tool_calls")?;
        let mut att = Vec::new();
        let text = text_of(m.at("content"), Some(&mut att));
        msgs.push(msg(
            role,
            text,
            vec![
                ("reasoningContent", or(m.at("reasoning_content"), m.at("reasoning")).clone()),
                ("toolCalls", calls.into()),
                ("toolCallId", m.at("tool_call_id").clone()),
                ("attachments", att.into()),
            ],
        ));
    }
    Ok((msgs, Value::Null))
}

/// A session, read.
#[derive(Clone, Debug)]
pub struct Session {
    pub harness: Value,
    pub model: Value,
    pub msgs: Vec<Msg>,
}

/// Read a session in any format that isn't a database. images: whether its pictures are kept.
pub fn detect_and_convert(raw: &str, images: bool) -> Result<Session> {
    let mut s = detect(raw)?;
    finish(&mut s.msgs, images)?;
    Ok(s)
}

fn session(harness: &str, (msgs, model): Read) -> Session {
    Session { harness: harness.into(), model, msgs }
}

/// A session whose file has a JSON object on each line. None when these aren't the rows of one.
pub fn detect_rows(rows: &[Value]) -> Result<Option<Session>> {
    if !rows.is_empty() && rows.iter().all(|v| v.as_dict().is_some()) {
        let mut types = HashSet::new();
        for r in rows {
            if let Some(t) = hashable(r.at("type"))?.as_str() {
                types.insert(t);
            }
        }
        let any_type = |names: &[&str]| names.iter().any(|n| types.contains(n));
        let any = |test: &dyn Fn(&Value) -> bool| rows.iter().any(test);
        if any_type(&["session_meta", "response_item", "turn_context"]) {
            return Ok(Some(session("codex", from_codex(rows)?)));
        }
        if any_type(&["user.message", "assistant.message", "session.start"]) {
            return Ok(Some(session("copilot-cli", from_copilot(rows)?)));
        }
        if any(&|r| has(r.at("message"), "parts")) {
            return Ok(Some(session("qwen-code", from_qwen(rows)?)));
        }
        if any_type(&["gemini"]) || has(&rows[0], "projectHash") {
            return Ok(Some(session("gemini-cli", from_gemini(&gemini_jsonl(rows)?)?)));
        }
        let said = |r: &Value| {
            r.at("message").as_dict().is_some() && matches!(r.at("type").as_str(), Some("user" | "assistant"))
        };
        if any(&said) && any(&|r| has(r, "sessionId") || has(r, "uuid")) {
            return Ok(Some(session("claude-code", from_claude_code(rows)?)));
        }
        if any_type(&["message"]) && any_type(&["session"]) {
            let (msgs, model, harness) = from_pi_or_sts(rows)?;
            let harness = if harness.truthy() { harness } else { "pi".into() };
            return Ok(Some(Session { harness, model, msgs }));
        }
        if rows.iter().all(|r| has(r, "role")) {
            return Ok(Some(session("openai-messages", from_openai_messages(rows)?)));
        }
        if any(&|r| r.at("type").is("message") && r.at("payload").as_dict().is_some())
            || any_type(&["function_call", "reasoning"])
        {
            return Ok(Some(session("codex", from_codex(rows)?)));
        }
    }
    Ok(None)
}

/// detect_and_convert without the last step, which numbers the pictures.
pub fn detect(raw: &str) -> Result<Session> {
    // a session that's still running can end mid-line
    if let Some(rows) = lines(raw, true)?
        && let Some(s) = detect_rows(&rows)?
    {
        return Ok(s);
    }
    let obj = match json::loads(raw) {
        Err(JsonError::Decode) => return Err(ConvertError::Unrecognised("not JSON or JSONL")),
        other => other?,
    };
    if obj.at("history").as_list().is_some() {
        return Ok(session("continue", from_continue(&obj)?));
    }
    if let Value::List(list) = obj.at("messages") {
        if list.iter().any(|m| m.at("type").is("gemini") || m.at("type").is("model")) {
            return Ok(session("gemini-cli", from_gemini(list)?));
        }
        return Ok(session("openai-messages", from_openai_messages(list)?));
    }
    if let Value::List(list) = &obj
        && !list.is_empty()
        && list.iter().all(|m| has(m, "role"))
    {
        let tool = |b: &Value| b.at("type").is("tool_use") || b.at("type").is("tool_result");
        if list.iter().any(|m| m.at("content").as_list().is_some_and(|l| l.iter().any(tool))) {
            return Ok(session("cline", from_anthropic_messages(list)?));
        }
        return Ok(session("openai-messages", from_openai_messages(list)?));
    }
    Err(ConvertError::Unrecognised("unrecognised trace format"))
}
