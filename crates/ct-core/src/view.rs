//! What one row of a session says, for showing it. Each row is read by itself and only as far as it needs to be,
//! so a session of any size can be shown from any place in it. Nothing here cleans: the text is as the agent
//! wrote it. The converters in convert.rs say what a session is when it is shared, and the two are compared in
//! conformance/tests/view.rs.

use crate::scan::{Head, Raw, push};

/// How a row is laid out. The first ones are lines of a file, in the order convert::detect tries them; then the
/// messages inside one JSON document; then what the databases hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Format {
    Codex,
    Copilot,
    Qwen,
    /// Gemini CLI's log, and the messages of its older documents.
    Gemini,
    ClaudeCode,
    /// pi, Factory's droid, and the format traces are shared in.
    Pi,
    OpenAi,
    /// Cline, Roo and Kilo.
    Anthropic,
    Continue,
    /// A row of OpenCode 1.x's part table. The role is its message's.
    OpenCodePart,
    /// A row of OpenCode 2.x's session_message table. The role is its type.
    OpenCode,
    /// A row of Goose's messages table, with its role, and "hidden " before that when the model never saw it.
    Goose,
    CursorBubble,
    CursorCli,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Kind {
    User,
    #[default]
    Assistant,
    Thinking,
    /// The model using a tool. The text is what it gave the tool, usually JSON.
    Call,
    /// What the tool gave back.
    Result,
    System,
    /// What the harness wrote in the place of earlier messages.
    Summary,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    /// Like image/png, or "" when the row doesn't say.
    pub kind: String,
    /// About how many bytes it is. None when it isn't in the row.
    pub bytes: Option<usize>,
}

/// One thing a row says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    pub kind: Kind,
    pub text: String,
    /// Whether there is more text than was asked for, or than there was of the row.
    pub cut: bool,
    pub pictures: Vec<Picture>,
    /// Ties a tool's result to its call.
    pub call: String,
    /// The tool's name.
    pub tool: String,
    pub failed: bool,
    pub model: String,
    /// In Unix seconds.
    pub time: Option<f64>,
    /// The harness's own, not part of the conversation: its system prompt, say.
    pub aside: bool,
    /// The message's own id, where a later row may replace it (Gemini) or go on from an earlier one (pi).
    pub id: String,
    /// The row before this one, in pi.
    pub parent: String,
}

/// Unix seconds from an ISO 8601 time, taken as UTC when it doesn't say.
#[must_use]
pub fn unix_time(s: &str) -> Option<f64> {
    fn number(b: &mut &[u8], digits: usize) -> Option<i64> {
        let (n, rest) = b.split_at_checked(digits)?;
        *b = rest;
        n.iter().try_fold(0, |a, c| c.is_ascii_digit().then(|| a * 10 + i64::from(c - b'0')))
    }
    fn skip(b: &mut &[u8], any: &[u8]) -> Option<u8> {
        let (&c, rest) = b.split_first().filter(|(c, _)| any.contains(c))?;
        *b = rest;
        Some(c)
    }
    let b = &mut s.as_bytes();
    let year = number(b, 4)?;
    skip(b, b"-")?;
    let month = number(b, 2).filter(|m| (1..=12).contains(m))?;
    skip(b, b"-")?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last =
        [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][usize::try_from(month - 1).ok()?];
    let day = number(b, 2).filter(|d| (1..=last).contains(d))?;
    // days since 1970, with the year starting in March so the leap day is its last
    let (y, m) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days =
        y * 365 + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + day - 1 - 719_468;
    let (mut secs, mut part) = (0, 0.0);
    if !b.is_empty() {
        skip(b, b"Tt ")?;
        let hour = number(b, 2).filter(|h| *h < 24)?;
        skip(b, b":")?;
        secs = hour * 3600 + number(b, 2).filter(|m| *m < 60)? * 60;
        if skip(b, b":").is_some() {
            secs += number(b, 2).filter(|s| *s < 60)?;
            if skip(b, b".,").is_some() {
                let n = b.iter().take_while(|c| c.is_ascii_digit()).count();
                part = format!("0.{}", std::str::from_utf8(&b[..n]).ok()?).parse().ok()?;
                *b = &b[n..];
            }
        }
        if skip(b, b"Zz").is_none()
            && let Some(sign) = skip(b, b"+-")
        {
            let mut off = number(b, 2)? * 3600;
            if !b.is_empty() {
                skip(b, b":");
                off += number(b, 2)? * 60;
            }
            secs += if sign == b'-' { off } else { -off };
        }
        if !b.is_empty() {
            return None;
        }
    }
    Some((days * 86400 + secs) as f64 + part)
}

fn time(v: Option<Raw>) -> Option<f64> {
    let v = v?;
    if v.is_str() { unix_time(&short(Some(v))) } else { v.number().map(|n| if n > 1e11 { n / 1000.0 } else { n }) }
}

/// A name or an id: nothing long.
fn short(v: Option<Raw>) -> String {
    v.map(|v| v.str(200).text).unwrap_or_default()
}

fn truthy(v: Option<Raw>) -> bool {
    v.is_some_and(Raw::truthy)
}

fn text(v: Option<Raw>) -> Option<Raw> {
    v.filter(|v| v.is_str())
}

fn dict(v: Option<Raw>) -> Option<Raw> {
    v.filter(|v| v.is_dict())
}

/// Content being put together from the blocks it is in.
struct Said {
    head: Head,
    pictures: Vec<Picture>,
    most: usize,
}

impl Said {
    fn new(most: usize) -> Self {
        Said { head: Head::default(), pictures: Vec::new(), most }
    }

    fn add(&mut self, s: &Head) {
        if !s.text.is_empty() && !self.head.cut {
            if !self.head.text.is_empty() {
                push(&mut self.head, "\n", self.most);
            }
            push(&mut self.head, &s.text, self.most);
        }
        self.head.cut |= s.cut;
    }

    /// The text and pictures of a message's content, as convert::text_of finds them.
    fn content(&mut self, v: Option<Raw>, depth: usize) {
        let Some(v) = v.filter(|_| depth < 32) else { return };
        if v.is_str() {
            self.add(&v.str(self.most));
        } else if v.is_list() {
            for b in v.items() {
                if self.head.cut {
                    break;
                }
                if b.is_str() || b.is_dict() {
                    self.block(b, depth);
                }
            }
        } else if v.is_dict() {
            self.block(v, depth);
        } else if v.truthy() {
            self.source(v);
        }
    }

    fn block(&mut self, b: Raw, depth: usize) {
        if b.is_str() {
            self.add(&b.str(self.most));
        } else if let Some(p) = picture(b) {
            self.pictures.push(p);
        } else {
            let [text, content, output] = b.pick(["text", "content", "output"]);
            self.content(text.filter(|t| t.is_str()).or(content).or(output), depth + 1);
        }
    }

    /// A value as it is written, or a string's text.
    fn source(&mut self, v: Raw) {
        if v.is_str() {
            return self.add(&v.str(self.most));
        }
        let all = v.source();
        let some = &all[..all.len().min(self.most.saturating_add(4))];
        let mut head = Head::default();
        push(&mut head, &String::from_utf8_lossy(some), self.most);
        self.add(&head);
    }

    fn event(self, kind: Kind) -> Event {
        Event { kind, text: self.head.text, cut: self.head.cut, pictures: self.pictures, ..Event::default() }
    }

    fn is_empty(&self) -> bool {
        self.head.text.is_empty() && self.pictures.is_empty() && !self.head.cut
    }
}

/// How big the bytes in a base64 string are.
fn base64_size(v: Raw) -> usize {
    v.source().len().saturating_sub(2) / 4 * 3
}

fn data_url(v: Raw) -> Option<Picture> {
    let head = v.str(120).text;
    let (kind, _) = head.strip_prefix("data:")?.split_once(";base64,")?;
    Some(Picture { kind: kind.into(), bytes: Some(base64_size(v).saturating_sub(18)) })
}

/// The picture or file a block is, found the way convert::blob_of finds it.
fn picture(b: Raw) -> Option<Picture> {
    let [kind, source, a1, a2, a3, a4, a5, inline, inline_, data, m1, m2, m3, m4, m5] = b.pick([
        "type",
        "source",
        "image_url",
        "imageUrl",
        "url",
        "uri",
        "image",
        "inlineData",
        "inline_data",
        "data",
        "mimeType",
        "mime_type",
        "media_type",
        "mediaType",
        "mime",
    ]);
    let named = |all: &[Option<Raw>]| all.iter().map(|v| short(*v)).find(|s| !s.is_empty()).unwrap_or_default();
    let held = |kind: String, data: Raw| Some(Picture { kind, bytes: Some(base64_size(data)) });
    if let Some([how, kind, data]) = dict(source).map(|s| s.pick(["type", "media_type", "data"]))
        && let Some(data) = text(data).filter(|_| how.is_none_or(|h| h.is("base64")))
    {
        return held(short(kind), data);
    }
    for v in [a1, a2, a3, a4, a5].into_iter().flatten() {
        let v = v.get("url").unwrap_or(v);
        if let Some(p) = data_url(v) {
            return Some(p);
        }
        if let Some(hex) = text(v.get("hex")) {
            return Some(Picture { kind: named(&[m1, m4]), bytes: Some(hex.source().len().saturating_sub(2) / 2) });
        }
    }
    if let Some([data, x, y]) = dict(inline).or(dict(inline_)).map(|d| d.pick(["data", "mimeType", "mime_type"]))
        && let Some(data) = text(data)
    {
        return held(named(&[x, y]), data);
    }
    let says = named(&[m1, m2, m3, m4, m5]);
    if let Some(data) = text(data).filter(|_| says.contains('/')) {
        return held(says, data);
    }
    short(kind).contains("image").then_some(Picture { kind: says, bytes: None })
}

/// A tool call. What it was given is shown as it is written.
fn call(id: Option<Raw>, name: Option<Raw>, input: Option<Raw>, most: usize) -> Event {
    let mut said = Said::new(most);
    if let Some(v) = input {
        said.source(v);
    }
    Event { call: short(id), tool: short(name), ..said.event(Kind::Call) }
}

fn result(id: Option<Raw>, content: Option<Raw>, most: usize) -> Event {
    let mut said = Said::new(most);
    said.content(content, 0);
    Event { call: short(id), ..said.event(Kind::Result) }
}

fn said(kind: Kind, content: Option<Raw>, most: usize) -> Option<Event> {
    let mut said = Said::new(most);
    said.content(content, 0);
    (!said.is_empty()).then(|| said.event(kind))
}

fn role(name: &str) -> Kind {
    match name {
        "assistant" | "model" | "gemini" => Kind::Assistant,
        "tool" | "function" | "toolResult" => Kind::Result,
        "system" | "developer" => Kind::System,
        _ => Kind::User,
    }
}

/// The argument that says most about a call, for showing it on one line: a command, a file, a question.
#[must_use]
pub fn main_argument(input: &str) -> String {
    const KEYS: [&str; 14] = [
        "command",
        "cmd",
        "file_path",
        "path",
        "filePath",
        "target_file",
        "notebook_path",
        "pattern",
        "query",
        "url",
        "prompt",
        "description",
        "skill",
        "input",
    ];
    let Some(v) = Raw::of(input.as_bytes()).filter(|v| v.is_dict()) else {
        return crate::unicode::one_line(crate::unicode::head(input, 300));
    };
    let found = v.pick(KEYS);
    let best = found.into_iter().flatten().find(|v| v.truthy()).or_else(|| v.entries().next().map(|(_, v)| v));
    let mut said = Said::new(300);
    match best {
        // ["bash", "-lc", "ls"]: the last one is the command
        Some(l) if l.is_list() => {
            let words: Vec<String> = l.items().map(|w| w.str(300).text).collect();
            let shell = words.len() == 3 && words[1].starts_with('-');
            let head = Head { text: if shell { words[2].clone() } else { words.join(" ") }, cut: false };
            said.add(&head);
        }
        Some(v) => said.source(v),
        None => {}
    }
    crate::unicode::one_line(&said.head.text)
}

impl Format {
    /// The layout a line of a file shows, if it alone shows one. A file has the layout that comes first among
    /// its lines: Format is ordered so.
    #[must_use]
    pub fn of_line(line: &[u8]) -> Option<Format> {
        let row = Raw::of(line).filter(|r| r.is_dict())?;
        let [kind, message, hash, session, uuid, who, payload] =
            row.pick(["type", "message", "projectHash", "sessionId", "uuid", "role", "payload"]);
        let kind = short(kind);
        match kind.as_str() {
            "session_meta" | "response_item" | "turn_context" => return Some(Format::Codex),
            "user.message" | "assistant.message" | "session.start" => return Some(Format::Copilot),
            _ => {}
        }
        if dict(message).is_some_and(|m| m.get("parts").is_some()) {
            return Some(Format::Qwen);
        }
        if kind == "gemini" || hash.is_some() {
            return Some(Format::Gemini);
        }
        if matches!(kind.as_str(), "user" | "assistant") && dict(message).is_some() && (session.or(uuid)).is_some() {
            return Some(Format::ClaudeCode);
        }
        if kind == "session" || (kind == "message" && dict(message).is_some()) {
            return Some(Format::Pi);
        }
        if (kind == "message" && dict(payload).is_some()) || matches!(kind.as_str(), "function_call" | "reasoning") {
            return Some(Format::Codex);
        }
        who.map(|_| Format::OpenAi)
    }

    /// The rows inside a session that is one JSON document: their layout, and where each starts and ends.
    #[must_use]
    pub fn of_document(text: &[u8]) -> Option<(Format, Vec<std::ops::Range<usize>>)> {
        let doc = Raw::of(text)?;
        let [history, messages] = doc.pick(["history", "messages"]);
        let list = history.or(messages).unwrap_or(doc);
        let rows: Vec<Raw> = list.items().filter(|m| m.is_dict()).collect();
        let place = |r: &Raw| {
            let source = r.source();
            let start = source.as_ptr() as usize - text.as_ptr() as usize;
            start..start + source.len()
        };
        let format = if history.is_some() {
            Format::Continue
        } else if messages.is_some() {
            let gemini = |m: &Raw| m.get("type").is_some_and(|t| t.is("gemini") || t.is("model"));
            if rows.iter().any(gemini) { Format::Gemini } else { Format::OpenAi }
        } else {
            let tool = |b: Raw| b.get("type").is_some_and(|t| t.is("tool_use") || t.is("tool_result"));
            let uses = |m: &Raw| m.get("content").is_some_and(|c| c.items().any(tool));
            if rows.iter().any(uses) { Format::Anthropic } else { Format::OpenAi }
        };
        (!rows.is_empty() && list.is_list()).then(|| (format, rows.iter().map(place).collect()))
    }

    /// What a row says, with at most so many bytes of each text. given is the role or type that a database
    /// keeps beside the row. The row may be cut anywhere: what is there is shown.
    #[must_use]
    pub fn events(self, row: &[u8], given: &str, most: usize) -> Vec<Event> {
        let Some(row) = Raw::of(row).filter(|r| r.is_dict() || r.is_list()) else { return Vec::new() };
        let mut out = Vec::new();
        match self {
            Format::ClaudeCode => claude(row, most, &mut out),
            Format::Codex => codex(row, most, &mut out),
            Format::Copilot => copilot(row, most, &mut out),
            Format::Qwen => qwen(row, most, &mut out),
            Format::Gemini => gemini(row, most, &mut out),
            Format::Pi => pi(row, most, &mut out),
            Format::OpenAi => openai(row, "tool_calls", "tool_call_id", most, &mut out),
            Format::Anthropic => {
                let [who, content, model] = row.pick(["role", "content", "model"]);
                anthropic(who.is_some_and(|r| r.is("assistant")), content, &short(model), most, &mut out);
            }
            Format::Continue => {
                if let Some(m) = dict(row.get("message")) {
                    openai(m, "toolCalls", "toolCallId", most, &mut out);
                }
            }
            Format::OpenCodePart => opencode_part(row, given, most, &mut out),
            Format::OpenCode => opencode(row, given, most, &mut out),
            Format::Goose => goose(row, given, most, &mut out),
            Format::CursorBubble => cursor(row, most, &mut out),
            Format::CursorCli => cursor_cli(row, most, &mut out),
        }
        out
    }
}

/// Anthropic's content blocks.
fn anthropic(assistant: bool, content: Option<Raw>, model: &str, most: usize, out: &mut Vec<Event>) {
    let Some(content) = content else { return };
    if !content.is_list() {
        out.extend(said(if assistant { Kind::Assistant } else { Kind::User }, Some(content), most));
        return;
    }
    let mut plain = Said::new(most);
    for b in content.items().filter(|b| b.is_dict() || b.is_str()) {
        let kind = short(b.get("type"));
        match kind.as_str() {
            "tool_use" if assistant => {
                let [id, name, input] = b.pick(["id", "name", "input"]);
                out.push(Event { model: model.into(), ..call(id, name, input, most) });
            }
            "thinking" | "redacted_thinking" if assistant => {
                let text = b.get("thinking").filter(|t| t.truthy());
                let text =
                    text.map_or_else(|| Head { text: "[redacted thinking]".into(), cut: false }, |t| t.str(most));
                out.push(Event { text: text.text, cut: text.cut, model: model.into(), ..of(Kind::Thinking) });
            }
            "text" if assistant => {
                out.extend(said(Kind::Assistant, b.get("text"), most).map(|e| Event { model: model.into(), ..e }));
            }
            _ if assistant => {}
            "tool_result" => {
                let [id, content, error] = b.pick(["tool_use_id", "content", "is_error"]);
                out.push(Event { failed: truthy(error), ..result(id, content, most) });
            }
            _ => plain.block(b, 0),
        }
    }
    if !plain.is_empty() {
        out.push(plain.event(Kind::User));
    }
}

fn of(kind: Kind) -> Event {
    Event { kind, ..Event::default() }
}

fn claude(row: Raw, most: usize, out: &mut Vec<Event>) {
    let [kind, message, at, meta, summary, content] =
        row.pick(["type", "message", "timestamp", "isMeta", "isCompactSummary", "content"]);
    let kind = short(kind);
    if kind == "system" {
        out.extend(said(Kind::System, content, most).map(|e| Event { aside: true, ..e }));
    } else if kind == "user" || kind == "assistant" {
        let Some([content, model]) = dict(message).map(|m| m.pick(["content", "model"])) else { return };
        anthropic(kind == "assistant", content, &short(model), most, out);
    }
    for e in out {
        e.time = time(at);
        if truthy(meta) {
            // The harness's own words. The pictures in them are what a tool showed the model.
            (e.kind, e.aside) = (Kind::System, true);
        } else if truthy(summary) && e.kind == Kind::User {
            e.kind = Kind::Summary;
        }
    }
}

fn codex(row: Raw, most: usize, out: &mut Vec<Event>) {
    let [kind, payload, at] = row.pick(["type", "payload", "timestamp"]);
    if ["event_msg", "session_meta", "turn_context"].iter().any(|t| kind.is_some_and(|k| k.is(t))) {
        return;
    }
    if kind.is_some_and(|k| k.is("compacted")) {
        let e = said(Kind::Summary, payload.and_then(|p| p.get("message")), most);
        out.extend(e.map(|e| Event { time: time(at), aside: true, ..e }));
        return;
    }
    let Some(p) = dict(Some(payload.unwrap_or(row))) else { return };
    let [kind, who, content, summary, id, call_id, name, arguments, input, action, output, result_] = p.pick([
        "type",
        "role",
        "content",
        "summary",
        "id",
        "call_id",
        "name",
        "arguments",
        "input",
        "action",
        "output",
        "result",
    ]);
    match short(kind).as_str() {
        "message" => {
            let kind = role(&who.map_or("user".into(), |r| short(Some(r))));
            out.extend(said(kind, content, most).map(|e| Event { aside: kind == Kind::System, ..e }));
        }
        "reasoning" => out.extend(said(Kind::Thinking, summary, most).or_else(|| said(Kind::Thinking, content, most))),
        t @ ("function_call" | "custom_tool_call" | "local_shell_call") => {
            let input = if t == "function_call" { arguments } else { input.filter(|v| v.truthy()).or(action) };
            let mut e = call(call_id.filter(|v| v.truthy()).or(id), name, input, most);
            if e.tool.is_empty() {
                e.tool = "shell".into();
            }
            out.push(e);
        }
        "function_call_output" | "custom_tool_call_output" | "local_shell_call_output" => {
            let mut content = output;
            if let Some(d) = dict(output) {
                content = d.pick(["content_items", "content", "output"]).into_iter().flatten().find(|v| v.truthy());
            }
            out.push(result(call_id, content, most));
        }
        "image_generation_call" => {
            if let Some(data) = result_.filter(|d| d.is_str() && d.truthy()) {
                let p = Picture { kind: "image/png".into(), bytes: Some(base64_size(data)) };
                out.push(Event { pictures: vec![p], ..of(Kind::Assistant) });
            }
        }
        _ => {}
    }
    for e in out {
        e.time = time(at);
    }
}

fn copilot(row: Raw, most: usize, out: &mut Vec<Event>) {
    let [kind, data, at] = row.pick(["type", "data", "timestamp"]);
    let Some(d) = dict(data) else { return };
    match short(kind).as_str() {
        "user.message" => {
            let [content, attached] = d.pick(["content", "attachments"]);
            let mut text = Said::new(most);
            text.content(content, 0);
            if let Some(list) = attached {
                text.pictures.extend(list.items().filter(|x| x.is_dict()).filter_map(picture));
            }
            if !text.is_empty() {
                out.push(text.event(Kind::User));
            }
        }
        "assistant.message" => {
            let [content, think, calls, model] = d.pick(["content", "reasoningText", "toolRequests", "model"]);
            out.extend(said(Kind::Thinking, think, most));
            out.extend(said(Kind::Assistant, content, most));
            for c in calls.into_iter().flat_map(Raw::items) {
                let [id, name, input] = c.pick(["toolCallId", "name", "arguments"]);
                out.push(call(id, name, input, most));
            }
            for e in &mut *out {
                e.model = short(model);
            }
        }
        "tool.execution_complete" => {
            let [id, res, error, success] = d.pick(["toolCallId", "result", "error", "success"]);
            let mut text = Said::new(most);
            if let Some(res) = dict(res) {
                let [content, detailed, shown, binary] =
                    res.pick(["content", "detailedContent", "contents", "binaryResultsForLlm"]);
                text.content(content.filter(|v| v.truthy()).or(detailed), 0);
                let lists = [shown, binary].into_iter().flatten().flat_map(Raw::items);
                text.pictures.extend(lists.filter(|x| x.is_dict()).filter_map(picture));
            } else {
                text.content(res, 0);
            }
            if text.head.text.is_empty() && !text.head.cut && text.pictures.iter().all(|p| p.bytes.is_none()) {
                text.content(error.and_then(|e| e.get("message")), 0);
            }
            let failed = truthy(error) || success.is_some_and(|s| !s.truthy());
            out.push(Event { call: short(id), failed, ..text.event(Kind::Result) });
        }
        _ => {}
    }
    for e in out {
        e.time = time(at);
    }
}

fn qwen(row: Raw, most: usize, out: &mut Vec<Event>) {
    let [kind, message, at, model, sub, side] =
        row.pick(["type", "message", "timestamp", "model", "subtype", "isSidechain"]);
    let (kind, sub) = (short(kind), short(sub));
    let Some(m) = dict(message).filter(|_| matches!(kind.as_str(), "user" | "assistant" | "tool_result")) else {
        return;
    };
    let [who, parts] = m.pick(["role", "parts"]);
    let theirs = role(&who.map_or(kind.clone(), |r| short(Some(r)))) == Kind::Assistant;
    let mut plain = Said::new(most);
    for p in parts.into_iter().flat_map(Raw::items).filter(|p| p.is_dict()) {
        let [fc, fr, thought, text] = p.pick(["functionCall", "functionResponse", "thought", "text"]);
        if let Some(fc) = fc {
            let [id, name, input] = fc.pick(["id", "name", "args"]);
            if theirs {
                out.push(call(id, name, input, most));
            }
        } else if let Some(fr) = fr {
            out.push(function_response(fr, most));
        } else if truthy(thought) {
            out.extend(said(Kind::Thinking, text, most).filter(|_| theirs));
        } else if text.is_some() {
            plain.content(text, 0);
        } else if let Some(p) = picture(p) {
            plain.pictures.push(p);
        }
    }
    if !plain.is_empty() {
        out.push(plain.event(if theirs { Kind::Assistant } else { Kind::User }));
    }
    let own = kind == "user" && !matches!(sub.as_str(), "" | "mid_turn_user_message" | "realtime_message");
    for e in out {
        (e.time, e.model, e.aside) = (time(at), short(model), own || truthy(side));
    }
}

/// Gemini's answer from a tool.
fn function_response(fr: Raw, most: usize) -> Event {
    let [id, response, parts] = fr.pick(["id", "response", "parts"]);
    let mut text = Said::new(most);
    let mut failed = false;
    if let Some(r) = response {
        let [output, error] = r.pick(["output", "error"]);
        failed = truthy(error);
        text.source(output.unwrap_or(r));
    }
    text.content(parts, 0);
    Event { call: short(id), failed, ..text.event(Kind::Result) }
}

fn gemini(row: Raw, most: usize, out: &mut Vec<Event>) {
    if let Some(patch) = dict(row.get("$patch")) {
        // A change to earlier messages: what each says now, under its id.
        for u in patch.get("updates").into_iter().flat_map(Raw::items).filter(|u| u.is_dict()) {
            gemini_message(u, Kind::Assistant, most, out);
        }
        return;
    }
    let kind = short(row.get("type"));
    match kind.as_str() {
        "user" => gemini_message(row, Kind::User, most, out),
        "gemini" | "model" | "assistant" => gemini_message(row, Kind::Assistant, most, out),
        "info" | "error" | "warning" => {
            out.extend(said(Kind::System, row.get("content"), most).map(|e| Event { aside: true, ..e }));
        }
        _ => {}
    }
}

fn gemini_message(m: Raw, who: Kind, most: usize, out: &mut Vec<Event>) {
    let [id, content, thoughts, calls, model, at] =
        m.pick(["id", "content", "thoughts", "toolCalls", "model", "timestamp"]);
    let from = out.len();
    if who == Kind::Assistant {
        let mut think = Said::new(most);
        for t in thoughts.into_iter().flat_map(Raw::items) {
            let [subject, more] =
                t.pick(["subject", "description"]).map(|v| v.map(|v| v.str(most)).unwrap_or_default());
            let both = if subject.cut { subject.text } else { format!("{}: {}", subject.text, more.text) };
            think.add(&Head { text: both, cut: subject.cut || more.cut });
        }
        if !think.is_empty() {
            out.push(think.event(Kind::Thinking));
        }
    }
    out.extend(said(who, content, most));
    for c in calls.into_iter().flat_map(Raw::items).filter(|_| who == Kind::Assistant) {
        let [id, name, input, res, status] = c.pick(["id", "name", "args", "result", "status"]);
        out.push(call(id, name, input, most));
        let mut text = Said::new(most);
        match res {
            Some(l) if l.is_list() => {
                for x in l.items().filter(|x| x.is_dict()) {
                    if let Some(fr) = dict(x.get("functionResponse")) {
                        let [response, parts] = fr.pick(["response", "parts"]);
                        text.content(response.and_then(|r| r.get("output")), 0);
                        text.content(parts, 0);
                    } else {
                        text.block(x, 0);
                    }
                }
            }
            v => text.content(v, 0),
        }
        let failed = status.is_some_and(|s| s.is("error"));
        out.push(Event { call: short(id), failed, ..text.event(Kind::Result) });
    }
    for e in &mut out[from..] {
        (e.id, e.model, e.time) = (short(id), short(model), time(at));
    }
}

fn pi(row: Raw, most: usize, out: &mut Vec<Event>) {
    let [kind, message, summary, id, parent, at] =
        row.pick(["type", "message", "summary", "id", "parentId", "timestamp"]);
    let kind = short(kind);
    if kind == "compaction" || kind == "branch_summary" {
        out.extend(said(Kind::Summary, summary, most));
    } else if let Some(m) = dict(message).filter(|_| kind == "message") {
        let [who, content, think, calls, call_id, model, shown, error] = m.pick([
            "role",
            "content",
            "reasoningContent",
            "toolCalls",
            "toolCallId",
            "model",
            "attachments",
            "isError",
        ]);
        let who = role(&short(who));
        let mut text = Said::new(most);
        let known = |a: &Raw| a.is_dict();
        text.pictures.extend(shown.into_iter().flat_map(Raw::items).filter(known).map(|a| {
            let [kind, data] = a.pick(["type", "data"]);
            Picture { kind: short(kind), bytes: data.map(base64_size) }
        }));
        if who == Kind::Result {
            text.content(content, 0);
            out.push(Event { call: short(call_id), failed: truthy(error), ..text.event(who) });
        } else {
            out.extend(said(Kind::Thinking, think, most));
            let mut asked = Vec::new();
            for b in content.filter(|c| c.is_list()).into_iter().flat_map(Raw::items) {
                let [kind, id, name, input, think] = b.pick(["type", "id", "name", "arguments", "thinking"]);
                match short(kind).as_str() {
                    "toolCall" => asked.push(call(id, name, input, most)),
                    "thinking" => out.extend(said(Kind::Thinking, think, most)),
                    _ if b.is_dict() || b.is_str() => text.block(b, 0),
                    _ => {}
                }
            }
            if content.is_some_and(|c| !c.is_list()) {
                text.content(content, 0);
            }
            if !text.is_empty() {
                out.push(text.event(who));
            }
            out.extend(asked);
            openai_calls(calls, most, out);
            for e in &mut *out {
                e.model = short(model);
            }
        }
    }
    for e in out {
        (e.id, e.parent, e.time) = (short(id), short(parent), time(at));
    }
}

fn openai_calls(calls: Option<Raw>, most: usize, out: &mut Vec<Event>) {
    for c in calls.into_iter().flat_map(Raw::items).filter(|c| c.is_dict()) {
        let [id, f] = c.pick(["id", "function"]);
        let [name, input] = f.map(|f| f.pick(["name", "arguments"])).unwrap_or_default();
        out.push(call(id, name, input, most));
    }
}

fn openai(m: Raw, calls_key: &str, id_key: &str, most: usize, out: &mut Vec<Event>) {
    let [who, content, calls, id, a, b, model] =
        m.pick(["role", "content", calls_key, id_key, "reasoning_content", "reasoning", "model"]);
    let who = short(who);
    if who == "thinking" {
        out.extend(said(Kind::Thinking, content, most));
        return;
    }
    let kind = role(&who);
    out.extend(said(Kind::Thinking, a.filter(|v| v.truthy()).or(b), most));
    if kind == Kind::Result {
        out.push(result(id, content, most));
    } else {
        out.extend(said(kind, content, most).map(|e| Event { aside: who == "developer", ..e }));
    }
    if who != "tool" || calls_key == "tool_calls" {
        openai_calls(calls, most, out);
    }
    for e in out {
        e.model = short(model);
    }
}

/// A tool OpenCode ran: the call and its result are one part.
fn opencode_tool(id: Option<Raw>, name: Option<Raw>, state: Option<Raw>, most: usize, out: &mut Vec<Event>) {
    let [status, input, output, content, attached, error] = dict(state)
        .map(|s| s.pick(["status", "input", "output", "content", "attachments", "error"]))
        .unwrap_or_default();
    out.push(call(id, name, input, most));
    let status = short(status);
    let mut text = Said::new(most);
    let failed = status == "error";
    if failed {
        text.content(error.map(|e| e.get("message").unwrap_or(e)), 0);
    } else if status == "completed" {
        text.content(output.or(content), 0);
        text.content(attached.filter(|a| a.is_list()), 0);
    } else {
        return; // still running
    }
    out.push(Event { call: short(id), failed, ..text.event(Kind::Result) });
}

fn opencode_part(p: Raw, who: &str, most: usize, out: &mut Vec<Event>) {
    let [kind, text, ignored, name, prompt, id, tool, state, times] =
        p.pick(["type", "text", "ignored", "name", "prompt", "callID", "tool", "state", "time"]);
    // each kind of part belongs to one side
    let (kind, theirs) = (short(kind), who == "assistant");
    let fits = match kind.as_str() {
        "file" | "agent" | "subtask" => who == "user",
        "reasoning" | "tool" => theirs,
        _ => theirs || who == "user",
    };
    match kind.as_str() {
        _ if !fits => {}
        "text" => {
            let e = said(role(who), text, most);
            out.extend(e.map(|e| Event { aside: truthy(ignored), ..e }));
        }
        "reasoning" => out.extend(said(Kind::Thinking, text, most)),
        "agent" => out.push(Event { text: format!("@{}", short(name)), ..of(role(who)) }),
        "subtask" => out.extend(said(role(who), prompt, most)),
        "file" => out.push(file_part(p, role(who))),
        "tool" => opencode_tool(id, tool, state, most, out),
        _ => {}
    }
    for e in out {
        e.time = time(times.and_then(|t| t.get("start")));
    }
}

/// A file someone attached: a picture when its bytes are there, and otherwise its name.
fn file_part(p: Raw, kind: Kind) -> Event {
    if let Some(p) = picture(p) {
        return Event { pictures: vec![p], ..of(kind) };
    }
    let name = p.pick(["name", "filename", "mime"]).into_iter().flatten().find(|v| v.truthy());
    Event { text: format!("[file: {}]", short(name)), ..of(kind) }
}

fn opencode(d: Raw, kind: &str, most: usize, out: &mut Vec<Event>) {
    let [text, files, command, output, content, model, times] =
        d.pick(["text", "files", "command", "output", "content", "model", "time"]);
    match kind {
        "user" => {
            out.extend(said(Kind::User, text, most));
            let files = files.into_iter().flat_map(Raw::items).filter(|f| f.is_dict());
            out.extend(files.map(|f| file_part(f, Kind::User)));
        }
        "synthetic" | "skill" => out.extend(said(Kind::User, text, most)),
        "system" => out.extend(said(Kind::System, text, most)),
        "shell" => {
            let mut all = Said::new(most);
            all.add(&Head {
                text: "$ ".to_owned() + &command.map(|c| c.str(most).text).unwrap_or_default(),
                cut: false,
            });
            all.content(output.map(|o| if o.is_dict() { o.get("output").unwrap_or(o) } else { o }), 0);
            out.push(all.event(Kind::User));
        }
        "assistant" => {
            let model = model.map(|m| if m.is_dict() { short(m.get("id")) } else { short(Some(m)) });
            for c in content.into_iter().flat_map(Raw::items) {
                let [kind, text, id, name, state] = c.pick(["type", "text", "id", "name", "state"]);
                match short(kind).as_str() {
                    "text" => out.extend(said(Kind::Assistant, text, most)),
                    "reasoning" => out.extend(said(Kind::Thinking, text, most)),
                    "tool" => opencode_tool(id, name, state, most, out),
                    _ => {}
                }
            }
            for e in &mut *out {
                e.model = model.clone().unwrap_or_default();
            }
        }
        _ => {}
    }
    for e in out {
        e.time = time(times.and_then(|t| t.get("created")));
    }
}

fn goose(blocks: Raw, who: &str, most: usize, out: &mut Vec<Event>) {
    // shown in the app, never sent to the model
    let (who, hidden) = who.strip_prefix("hidden ").map_or((who, false), |w| (w, true));
    let who = if who == "assistant" { Kind::Assistant } else { Kind::User };
    let mut text = Said::new(most);
    for b in blocks.items() {
        let [kind, id, asked, answer, think, name, mime] =
            b.pick(["type", "id", "toolCall", "toolResult", "thinking", "name", "mimeType"]);
        match short(kind).as_str() {
            "text" => text.content(b.get("text"), 0),
            "image" => text.block(b, 0),
            "document" => {
                let name = short(name.filter(|n| n.truthy()).or(mime));
                text.add(&Head { text: format!("[document: {name}]"), cut: false });
            }
            "thinking" => out.extend(said(Kind::Thinking, think, most)),
            "redactedThinking" => out.push(Event { text: "[redacted thinking]".into(), ..of(Kind::Thinking) }),
            "toolRequest" => {
                let [status, v] = asked.map(|c| c.pick(["status", "value"])).unwrap_or_default();
                let made = status.is_some_and(|s| s.is("success"));
                let v = v.filter(|_| made);
                let [name, input] = v.map(|v| v.pick(["name", "arguments"])).unwrap_or_default();
                out.push(Event { failed: !made, ..call(id, name, input, most) });
            }
            "toolResponse" => {
                let [status, value, error] = answer.map(|a| a.pick(["status", "value", "error"])).unwrap_or_default();
                let failed = status.is_some_and(|s| s.is("error"));
                let content = match value {
                    _ if failed => error,
                    Some(v) if v.is_dict() => v.get("content"),
                    Some(v) => Some(v),
                    None => answer,
                };
                out.push(Event { failed, ..result(id, content, most) });
            }
            _ => {}
        }
    }
    if who == Kind::User {
        out.retain(|e| e.kind == Kind::Result); // only the model thinks and calls tools
    }
    if !text.is_empty() {
        out.push(text.event(who));
    }
    for e in out {
        e.aside = hidden;
    }
}

fn cursor(b: Raw, most: usize, out: &mut Vec<Event>) {
    let [kind, text, think, tool, model, id, at] =
        b.pick(["type", "text", "thinking", "toolFormerData", "modelInfo", "bubbleId", "createdAt"]);
    match kind.and_then(Raw::number) {
        Some(1.0) => out.extend(said(Kind::User, text, most)),
        Some(2.0) => {
            let think = think.and_then(|t| if t.is_dict() { t.get("text") } else { Some(t) });
            out.extend(said(Kind::Thinking, think, most));
            out.extend(said(Kind::Assistant, text, most));
            let [name, call_id, raw, params, res, status] = dict(tool)
                .map(|t| t.pick(["name", "toolCallId", "rawArgs", "params", "result", "status"]))
                .unwrap_or_default();
            if truthy(name) {
                let id = call_id.filter(|v| v.truthy()).or(id);
                out.push(call(id, name, raw.filter(|v| v.truthy()).or(params), most));
                let status = short(status);
                let failed = status == "error";
                if let Some(res) = res.filter(|r| r.truthy()) {
                    // the result is JSON inside a string
                    let inside = if res.is_str() { res.string() } else { String::new() };
                    let v = Raw::of(inside.as_bytes()).filter(|v| v.is_dict() || v.is_list()).unwrap_or(res);
                    let mut said = Said::new(most);
                    said.content(Some(v.get("contents").filter(|c| c.is_str()).unwrap_or(v)), 0);
                    if said.is_empty() {
                        said.source(res);
                    }
                    out.push(Event { call: short(id), failed, ..said.event(Kind::Result) });
                } else if !matches!(status.as_str(), "" | "loading" | "pending" | "running") {
                    let text = if status == "completed" { String::new() } else { format!("[{status}]") };
                    out.push(Event { call: short(id), text, failed, ..of(Kind::Result) });
                }
            }
            let model = short(model.and_then(|m| m.get("modelName")));
            for e in &mut *out {
                e.model.clone_from(&model);
            }
        }
        _ => {}
    }
    for e in out {
        e.time = time(at);
    }
}

fn cursor_cli(m: Raw, most: usize, out: &mut Vec<Event>) {
    let [who, content, options] = m.pick(["role", "content", "providerOptions"]);
    let who = role(&short(who));
    let Some(content) = content else { return };
    if truthy(options.and_then(|o| o.get("cursor")).and_then(|c| c.get("isSummary"))) {
        out.extend(said(Kind::Summary, Some(content), most).map(|e| Event { aside: true, ..e }));
        return;
    }
    if who == Kind::User {
        // the typed request; the rest is details of the machine, which are short
        let Some(e) = said(who, Some(content), most.saturating_add(64 * 1024)) else { return };
        let asked = crate::convert::user_queries(&e.text);
        let text = if asked.is_empty() { e.text } else { asked.join("\n") };
        let mut head = Head::default();
        push(&mut head, &text, most);
        out.push(Event { text: head.text, cut: e.cut || head.cut, ..e });
        return;
    }
    if !content.is_list() || who == Kind::System {
        out.extend(said(who, Some(content), most).map(|e| Event { aside: who == Kind::System, ..e }));
        return;
    }
    for b in content.items() {
        let [kind, text, id, name, args, input, res, output] =
            b.pick(["type", "text", "toolCallId", "toolName", "args", "input", "result", "output"]);
        match short(kind).as_str() {
            "text" => out.extend(said(who, text, most)),
            "reasoning" | "redacted-reasoning" => {
                let hidden = || Event { text: "[redacted thinking]".into(), ..of(Kind::Thinking) };
                out.push(said(Kind::Thinking, text, most).unwrap_or_else(hidden));
            }
            "tool-call" => out.push(call(id, name, args.or(input), most)),
            "tool-result" => {
                let v = res.or(output).map(|v| v.get("value").unwrap_or(v));
                let mut text = Said::new(most);
                text.content(v, 0);
                if let Some(v) = v.filter(|v| text.is_empty() && !v.is_str()) {
                    text.source(v);
                }
                out.push(Event { call: short(id), tool: short(name), ..text.event(Kind::Result) });
            }
            _ => {}
        }
    }
}
