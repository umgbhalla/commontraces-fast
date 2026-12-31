//! Pictures. Agents keep the pictures a session used inside their logs, and a trace keeps them too, each on
//! the message it came with, as "attachments": [{"type": "image/png", "data": "<base64>"}]. The text says
//! where each one stood: "[image 3]", numbered through the trace.

use std::collections::BTreeSet;

use base64::Engine as _;
use base64::alphabet;
use base64::engine::general_purpose::STANDARD as B64;
use base64::engine::{GeneralPurpose, GeneralPurposeConfig};

use crate::convert::{ConvertError, IMG, Msg, Result, content, detect, field, from_pi_or_sts, lines};
use crate::dict;
use crate::json::{self, Map, Style, Value, check_utf8, dumps, dumps_plain};
use crate::trace::to_sts;
use crate::unicode;

/// Pictures in one trace: what a person can look through, and what one check can read.
pub const MAX_IMAGES: usize = 20;
/// One picture, in bytes.
pub const MAX_IMAGE: usize = 5 << 20;
/// Everything in a trace that isn't a picture.
pub const MAX_TEXT: usize = 10 << 20;
/// A whole trace, pictures included. The site checks the same numbers.
pub const MAX_UPLOAD: usize = 25 << 20;

/// What a picture is, going by its first bytes and not by what it's called.
#[must_use]
pub fn image_kind(raw: &[u8]) -> Option<&'static str> {
    match raw {
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

fn extension(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => return None,
    })
}

/// base64.b64decode(s, validate=True): the padding has to be right, but the spare bits may be anything.
fn decode(data: &str) -> Option<Vec<u8>> {
    const STRICT: GeneralPurpose =
        GeneralPurpose::new(&alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true));
    let data: String = data.chars().filter(|&c| !unicode::is_space(c)).collect();
    STRICT.decode(data).ok()
}

/// What became of one picture.
enum Fate {
    Kept(Value),
    Picture(String),
    File(String),
}

fn fate(a: &Value, images: bool, kept: usize) -> Fate {
    if a.as_dict().is_none() {
        return Fate::Picture("unreadable".into());
    }
    let left = a.at("left_out");
    if left.truthy() {
        return Fate::Picture(unicode::head(&left.py_str(), 80).into()); // its owner took it out: see put_back_files
    }
    if !images {
        return Fate::Picture("pictures are turned off".into());
    }
    let kind = a.at("type");
    let kind = if kind.truthy() { kind.py_str() } else { String::new() };
    let full = || Fate::Picture(format!("a trace carries {MAX_IMAGES}"));
    if kept >= MAX_IMAGES && (kind.starts_with("image/") || !kind.contains('/')) {
        return full();
    }
    let Some(raw) = a.at("data").as_str().and_then(decode) else { return Fate::Picture("unreadable".into()) };
    let Some(real) = image_kind(&raw) else {
        let known = kind.contains('/') && !kind.starts_with("image/");
        return Fate::File(if known { kind } else { "not a PNG, JPEG, GIF or WebP".into() });
    };
    if raw.len() > MAX_IMAGE {
        return Fate::Picture(format!("over {} MB", MAX_IMAGE >> 20));
    }
    if kept >= MAX_IMAGES {
        return full();
    }
    Fate::Kept(dict! { "type" => real, "data" => B64.encode(raw) }.into())
}

/// The last step of reading any session: number its pictures through the trace, and leave out what a trace
/// doesn't carry, saying so where each one stood. A picture is kept when it really is a PNG, JPEG, GIF or
/// WebP, it's within MAX_IMAGE, it's among the first MAX_IMAGES, and the whole trace stays within
/// MAX_UPLOAD. Reading a trace that was already through here changes nothing.
pub fn finish(msgs: &mut [Msg], images: bool) -> Result<()> {
    finish_beside(msgs, images, 0)
}

/// The same for messages that something was cut out of: more is how long that was.
pub(crate) fn finish_beside(msgs: &mut [Msg], images: bool, more: i64) -> Result<()> {
    let mut slots = Vec::new();
    let mut kept = 0;
    for a in msgs.iter().flat_map(pictures) {
        let f = fate(a, images, kept);
        kept += usize::from(matches!(f, Fate::Kept(_)));
        slots.push(f);
    }
    if slots.is_empty() && !msgs.iter().any(|m| content(m).contains(IMG)) {
        return Ok(());
    }
    // The whole trace has a size too. The last pictures go first.
    let mut room = MAX_UPLOAD as i64 - more - 200 * msgs.len() as i64;
    for m in msgs.iter() {
        check_utf8(content(m))?;
        let calls = field(m, "toolCalls");
        let calls = if calls.truthy() { dumps(calls, Style::ASCII).len() } else { 2 };
        let think = match field(m, "reasoningContent") {
            Value::Str(s) => unicode::len(s),
            Value::List(l) => l.len(),
            Value::Dict(d) => d.len(),
            v if !v.truthy() => 0,
            _ => return Err(ConvertError::Shape("reasoning that isn't text")),
        };
        room -= (content(m).len() + calls + think) as i64;
    }
    for s in &mut slots {
        if let Fate::Kept(a) = s {
            room -= a.at("data").as_str().map_or(0, str::len) as i64 + 60;
            if room < 0 {
                *s = Fate::Picture(format!("the trace would be over {} MB", MAX_UPLOAD >> 20));
            }
        }
    }
    let (mut n, mut slots) = (0, slots.into_iter());
    for m in msgs {
        let (mut marks, mut keep) = (Vec::new(), Vec::new());
        for f in slots.by_ref().take(pictures(m).len()) {
            marks.push(match f {
                Fate::Kept(a) => {
                    n += 1;
                    keep.push(a);
                    format!("[image {n}]")
                }
                Fate::File(why) => format!("[file left out: {why}]"),
                Fate::Picture(why) => format!("[image left out: {why}]"),
            });
        }
        let mut marks = marks.into_iter();
        let mut bits = content(m).split(IMG);
        let mut out = bits.next().unwrap_or_default().to_owned();
        for bit in bits {
            out += &marks.next().unwrap_or_default();
            out += bit;
        }
        for lost in marks {
            // its place in the text was lost: say it at the end
            if !out.is_empty() {
                out.push('\n');
            }
            out += &lost;
        }
        m.insert("content".into(), out.into());
        if keep.is_empty() {
            m.shift_remove("attachments");
        } else {
            m.insert("attachments".into(), keep.into());
        }
    }
    Ok(())
}

/// A message's pictures.
#[must_use]
pub fn pictures(m: &Msg) -> &[Value] {
    field(m, "attachments").as_list().unwrap_or_default()
}

/// Every picture in a trace, in the order its numbers go.
pub fn attachments(msgs: &[Msg]) -> impl Iterator<Item = &Value> {
    msgs.iter().flat_map(pictures)
}

/// How many bytes of a trace are pictures.
#[must_use]
pub fn picture_bytes(msgs: &[Msg]) -> usize {
    attachments(msgs).map(|a| a.at("data").as_str().map_or(0, unicode::len)).sum()
}

/// A trace with some of its pictures left out: numbers as in "[image 2]", or None for all of them. Each
/// leaves a note where it stood and the rest are numbered again. id is the new trace's.
pub fn drop_pictures(text: &str, numbers: Option<&BTreeSet<usize>>, why: &str, id: &str) -> Result<(String, Vec<Msg>)> {
    let head = lines(text, true)?.and_then(|l| l.into_iter().next()).unwrap_or_default();
    let mut s = detect(text)?;
    let mut n = 0;
    for m in &mut s.msgs {
        let Some(Value::List(l)) = m.get_mut("attachments") else { continue };
        for a in l {
            n += 1;
            if numbers.is_some_and(|w| !w.contains(&n)) {
                continue;
            }
            if let Some(a) = a.as_dict_mut() {
                a.shift_remove("data");
                a.insert("left_out".into(), why.into());
            }
        }
    }
    finish(&mut s.msgs, true)?;
    let name = head.at("name");
    let name = if name.truthy() { name.py_str() } else { String::new() };
    let out = to_sts(&s.harness, &s.model, &s.msgs, &name, id);
    Ok((out, s.msgs))
}

/// The same messages with the pictures' bytes taken off, for anything that reads text.
#[must_use]
pub fn without_pictures(msgs: &[Msg]) -> Vec<Msg> {
    msgs.iter()
        .map(|m| m.iter().filter(|(k, _)| *k != "attachments").map(|(k, v)| (k.clone(), v.clone())).collect())
        .collect()
}

/// A row that has pictures in it, read.
fn picture_row(line: &str) -> Option<Value> {
    if !line.contains("\"attachments\"") {
        return None;
    }
    json::loads(line).ok().filter(|r| r.at("message").at("attachments").as_list().is_some())
}

fn message_of(row: &mut Value) -> Option<&mut Map> {
    row.as_dict_mut()?.get_mut("message")?.as_dict_mut()
}

/// A picture file's name: only one this program would have written.
#[must_use]
pub fn is_picture_file(name: &str) -> bool {
    name.split_once('.').is_some_and(|(n, ext)| {
        !n.is_empty() && n.chars().all(unicode::is_decimal) && matches!(ext, "png" | "jpg" | "gif" | "webp")
    })
}

/// A picture taken out of a trace.
pub struct PictureFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// Take a cleaned trace's pictures out: 1.png, 2.jpg and so on, by their numbers. The text that is left names
/// each one's file. None when the trace has no pictures.
pub fn to_files(text: &str) -> Result<Option<(String, Vec<PictureFile>)>> {
    let (mut files, mut any) = (Vec::new(), false);
    let mut out = Vec::new();
    for line in text.split('\n') {
        let Some(mut row) = picture_row(line) else {
            out.push(line.to_owned());
            continue;
        };
        any = true;
        let mut refs = Vec::new();
        for a in row.at("message").at("attachments").as_list().unwrap_or_default() {
            let bad = ConvertError::Shape("a picture that isn't one");
            let ext = a.at("type").as_str().and_then(extension).ok_or(bad.clone())?;
            let bytes = a.at("data").as_str().and_then(decode).ok_or(bad)?;
            let name = format!("{}.{ext}", files.len() + 1);
            refs.push(Value::Dict(dict! { "type" => a.at("type").clone(), "file" => name.as_str() }));
            files.push(PictureFile { name, bytes });
        }
        if let Some(m) = message_of(&mut row) {
            m.insert("attachments".into(), refs.into());
        }
        out.push(dumps_plain(&row));
    }
    Ok(any.then(|| (out.join("\n"), files)))
}

/// The reverse, for upload: put the pictures' bytes back from their files. A picture whose file is gone is
/// left out, and the rest are numbered again. None when the text names no picture files.
pub fn from_files(text: &str, mut read: impl FnMut(&str) -> Option<Vec<u8>>) -> Result<Option<String>> {
    let mut any = false;
    let mut out = Vec::new();
    for line in text.split('\n') {
        let row = if line.contains("\"file\"") { picture_row(line) } else { None };
        let Some(mut row) = row else {
            out.push(line.to_owned());
            continue;
        };
        any = true;
        let mut att = Vec::new();
        for a in row.at("message").at("attachments").as_list().unwrap_or_default() {
            let Some(name) = a.at("file").as_str().filter(|_| a.as_dict().is_some_and(|d| !d.contains_key("data")))
            else {
                att.push(a.clone());
                continue;
            };
            let kind = a.at("type").clone();
            att.push(Value::Dict(match read(name).filter(|_| is_picture_file(name)) {
                Some(raw) => dict! { "type" => kind, "data" => B64.encode(raw) },
                None => dict! { "type" => kind, "left_out" => "taken out before upload" },
            }));
        }
        if let Some(m) = message_of(&mut row) {
            m.insert("attachments".into(), att.into());
        }
        out.push(dumps_plain(&row));
    }
    if !any {
        return Ok(None);
    }
    let rows = lines(&out.join("\n"), false)?.unwrap_or_default();
    let Some(head) = rows.iter().find(|r| r.at("type").is("session")) else { return Ok(None) };
    let (mut msgs, _, _) = from_pi_or_sts(&rows)?;
    finish(&mut msgs, true)?;
    Ok(Some(crate::trace::write_rows(head, &msgs)))
}

/// How many pictures and files a message says were left out: \[(?:image|file) left out: [^\]\n]*\]
#[must_use]
pub fn left_out(text: &str) -> usize {
    let (mut n, mut at) = (0, 0);
    while let Some(i) = text[at..].find('[').map(|i| at + i) {
        at = i + 1;
        let rest = &text[at..];
        let Some(why) = rest.strip_prefix("image left out: ").or_else(|| rest.strip_prefix("file left out: ")) else {
            continue;
        };
        if why.find([']', '\n']).is_some_and(|e| why[e..].starts_with(']')) {
            n += 1;
            at = text.len() - why.len();
        }
    }
    n
}
