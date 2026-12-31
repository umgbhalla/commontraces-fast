//! What the model asked for, as the log has it when there is no finished item: calls of tools and what came back.

use serde_json::{Map, Value};

use crate::{ChangeKind, FileChange, Hunk, Question, Status};

pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The command without the shell around it. It is a list of words, or one text with quotes.
pub fn command(v: &Value) -> String {
    match v {
        Value::Array(words) => {
            let words: Vec<String> = words.iter().map(|w| w.as_str().unwrap_or_default().to_string()).collect();
            unwrap_shell(&words).unwrap_or_else(|| words.join(" "))
        }
        Value::String(s) => words_of(s).and_then(|w| unwrap_shell(&w)).unwrap_or_else(|| s.clone()),
        _ => String::new(),
    }
}

fn unwrap_shell(words: &[String]) -> Option<String> {
    let [shell, flags, command] = words else { return None };
    let shell = shell.rsplit('/').next()?;
    let is_shell = matches!(shell, "sh" | "bash" | "zsh" | "fish" | "dash");
    (is_shell && matches!(flags.as_str(), "-c" | "-lc" | "-cl" | "-ic" | "-lic")).then(|| command.clone())
}

/// The first three words of a shell command, and None when it has more.
fn words_of(s: &str) -> Option<Vec<String>> {
    let mut words = vec![];
    let mut rest = s.trim_start().chars().peekable();
    while rest.peek().is_some() {
        if words.len() == 3 {
            return None;
        }
        let mut word = String::new();
        while let Some(c) = rest.next_if(|c| !c.is_whitespace()) {
            match c {
                '\'' => word.extend(rest.by_ref().take_while(|c| *c != '\'')),
                '"' => {
                    while let Some(c) = rest.next().filter(|c| *c != '"') {
                        match (c, rest.peek().copied()) {
                            ('\\', Some(n @ ('"' | '\\' | '$' | '`'))) => {
                                word.push(n);
                                rest.next();
                            }
                            _ => word.push(c),
                        }
                    }
                }
                '\\' => word.extend(rest.next()),
                c => word.push(c),
            }
        }
        while rest.next_if(|c| c.is_whitespace()).is_some() {}
        words.push(word);
    }
    Some(words)
}

/// What a tool gave back, without the lines that Codex puts before it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Output {
    pub text: String,
    pub exit: Option<i64>,
    pub took: Option<f64>,
    /// It goes on under this number.
    pub session: Option<String>,
    pub failed: bool,
}

pub fn output(text: &str) -> Output {
    if text.starts_with('{')
        && let Ok(v) = serde_json::from_str::<Value>(text)
        && let Some(out) = v.get("output").and_then(Value::as_str)
    {
        let about = v.get("metadata").unwrap_or(&v);
        let exit = about.get("exit_code").and_then(Value::as_i64);
        let took = ["duration_seconds", "wall_time_seconds"].iter().find_map(|k| about.get(k)?.as_f64());
        let session = about.get("session_id").filter(|s| !s.is_null()).map(|s| s.to_string());
        return Output { text: out.into(), exit, took, session, failed: exit.is_some_and(|e| e != 0) };
    }
    let mut out = Output::default();
    let mut rest = text;
    let mut known = false;
    for _ in 0..7 {
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        let number = |start: &str| line.strip_prefix(start).map(|n| n.trim_end_matches(" seconds").trim());
        if line == "Output:" && known {
            out.text = after.into();
            out.failed |= out.exit.is_some_and(|e| e != 0);
            return out;
        } else if let Some(n) = number("Exit code:").or_else(|| number("Process exited with code")) {
            out.exit = n.parse().ok();
        } else if let Some(n) = number("Wall time:").or_else(|| number("Wall time")) {
            out.took = n.parse().ok();
        } else if let Some(n) = number("Process running with session ID") {
            out.session = Some(n.into());
        } else if let Some(n) = number("Script running with cell ID") {
            out.session = Some(format!("cell {n}"));
        } else if line == "Script failed" {
            out.failed = true;
        } else if !["Script completed", "Chunk ID:", "Original token count:", "Total output lines:"]
            .iter()
            .any(|k| line.starts_with(k))
        {
            break;
        }
        known = true;
        rest = after;
    }
    Output { text: text.into(), ..Output::default() }
}

/// The only call of a tool in a script for code mode, when what it was given can be read without running the script.
pub fn only_call(script: &str) -> Option<(String, Value)> {
    let mut calls = script.match_indices("tools.");
    let (at, _) = calls.next()?;
    if calls.next().is_some() {
        return None;
    }
    let rest = &script[at + 6..];
    let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_')?;
    let mut js = Js { rest: rest[end..].trim_start().strip_prefix('(')? };
    Some((rest[..end].into(), js.value()?))
}

/// Reads literals of JavaScript: texts, numbers, lists and objects. Anything else in them is left out.
struct Js<'a> {
    rest: &'a str,
}

impl Js<'_> {
    fn value(&mut self) -> Option<Value> {
        self.rest = self.rest.trim_start();
        match self.rest.chars().next()? {
            '{' => self.object(),
            '[' => self.list(),
            q @ ('"' | '\'' | '`') => self.string(q).map(Value::String),
            _ => {
                let end = self.rest.find([',', '}', ']', ')', '\n'])?;
                let word = self.rest[..end].trim();
                self.rest = &self.rest[end..];
                serde_json::from_str(word).ok()
            }
        }
    }

    fn eat(&mut self, c: char) -> bool {
        self.rest = self.rest.trim_start();
        let found = self.rest.strip_prefix(c);
        self.rest = found.unwrap_or(self.rest);
        found.is_some()
    }

    fn object(&mut self) -> Option<Value> {
        let mut out = Map::new();
        self.eat('{');
        while !self.eat('}') {
            let q = self.rest.chars().next()?;
            let key = if matches!(q, '"' | '\'') {
                self.string(q)?
            } else {
                let end = self.rest.find(|c: char| !c.is_alphanumeric() && c != '_')?;
                let key = self.rest[..end].to_string();
                self.rest = &self.rest[end..];
                key
            };
            if key.is_empty() || !self.eat(':') {
                return None;
            }
            out.insert(key, self.value()?);
            self.eat(',');
        }
        Some(Value::Object(out))
    }

    fn list(&mut self) -> Option<Value> {
        let mut out = vec![];
        self.eat('[');
        while !self.eat(']') {
            out.push(self.value()?);
            self.eat(',');
        }
        Some(Value::Array(out))
    }

    fn string(&mut self, quote: char) -> Option<String> {
        let mut out = String::new();
        let mut c = self.rest.char_indices().skip(1).peekable();
        while let Some((i, now)) = c.next() {
            match now {
                n if n == quote => {
                    self.rest = &self.rest[i + 1..];
                    // A text that is put together from parts isn't known here.
                    return (!self.rest.trim_start().starts_with('+')).then_some(out);
                }
                '$' if quote == '`' && c.peek().is_some_and(|(_, n)| *n == '{') => return None,
                '\\' => match c.next()?.1 {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    '\n' => {}
                    'u' => {
                        let hex: String = (0..4).filter_map(|_| c.next()).map(|(_, h)| h).collect();
                        out.push(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32).unwrap_or('\u{fffd}'));
                    }
                    other => out.push(other),
                },
                other => out.push(other),
            }
        }
        None
    }
}

/// The changes in the text of an apply_patch. It doesn't say which lines they are.
pub fn patch(text: &str) -> Vec<FileChange> {
    let mut out: Vec<FileChange> = vec![];
    for line in text.lines() {
        let begins = |start: &str| line.strip_prefix(start).map(|p| p.trim().to_string());
        let mut file = |path: String, kind: ChangeKind| out.push(FileChange { path, kind, ..FileChange::default() });
        if let Some(p) = begins("*** Add File:") {
            file(p, ChangeKind::Added);
        } else if let Some(p) = begins("*** Update File:") {
            file(p, ChangeKind::Changed);
        } else if let Some(p) = begins("*** Delete File:") {
            file(p, ChangeKind::Deleted);
        } else if line.starts_with("*** End") || line.starts_with("*** Begin") {
        } else if let Some(now) = out.last_mut() {
            if let Some(p) = begins("*** Move to:") {
                now.moved = Some(p);
            } else if line.starts_with("@@") {
                now.hunks.push(Hunk::default());
            } else {
                if now.hunks.is_empty() {
                    now.hunks.push(Hunk::default());
                }
                let mut c = line.chars();
                let sign = c.next().filter(|s| matches!(s, '-' | '+')).unwrap_or(' ');
                if let Some(h) = now.hunks.last_mut() {
                    h.lines.push((sign, c.as_str().into()));
                }
            }
        }
    }
    out.iter_mut().for_each(count);
    out
}

/// Count the lines that were added and removed.
pub fn count(file: &mut FileChange) {
    let n = |sign| file.hunks.iter().flat_map(|h| &h.lines).filter(|l| l.0 == sign).count();
    (file.added, file.removed) = (n('+'), n('-'));
}

/// The list of things to do in the arguments of update_plan.
pub fn plan(args: &Value) -> Vec<(Status, String)> {
    let items = args.get("plan").and_then(Value::as_array).into_iter().flatten();
    items
        .map(|i| {
            let status = match text(i, "status") {
                "completed" => Status::Done,
                "in_progress" => Status::Running,
                _ => Status::Unknown,
            };
            (status, text(i, "step").to_string())
        })
        .collect()
}

/// The questions of request_user_input, and the ids their answers come under.
pub fn questions(args: &Value) -> (Vec<Question>, Vec<String>) {
    let all = args.get("questions").and_then(Value::as_array).into_iter().flatten();
    all.map(|q| {
        let options = q.get("options").and_then(Value::as_array).into_iter().flatten();
        let options = options.map(|o| match o {
            Value::String(s) => (s.clone(), String::new()),
            o => (text(o, "label").into(), text(o, "description").into()),
        });
        let asked = ["question", "title"].iter().map(|k| text(q, k)).find(|t| !t.is_empty()).unwrap_or_default();
        let question = Question {
            header: text(q, "header").into(),
            text: asked.into(),
            options: options.collect(),
            answers: vec![],
        };
        (question, text(q, "id").to_string())
    })
    .unzip()
}

/// The answers in {"answers": {"id": {"answers": ["..."]}}}.
pub fn answers(out: &str, id: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(out) else { return vec![] };
    let given = v.get("answers").and_then(|a| a.get(id)).and_then(|a| a.get("answers").or(Some(a)));
    match given {
        Some(Value::Array(all)) => all.iter().filter_map(Value::as_str).map(String::from).collect(),
        Some(Value::String(one)) => vec![one.clone()],
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_shell_around_a_command_is_left_out() {
        assert_eq!(command(&json!(["/bin/zsh", "-lc", "ls | wc -l"])), "ls | wc -l");
        assert_eq!(command(&json!("/bin/zsh -lc 'echo '\"'\"'a b'\"'\"''")), "echo 'a b'");
        assert_eq!(command(&json!("/bin/zsh -lc \"echo \\\"\\$x\\\"\"")), "echo \"$x\"");
        assert_eq!(command(&json!("cargo test -p a")), "cargo test -p a");
        assert_eq!(command(&json!(["git", "status"])), "git status");
    }

    #[test]
    fn what_codex_puts_before_an_output() {
        let o = output("Exit code: 2\nWall time: 1.5 seconds\nOutput:\nno\n");
        assert_eq!((o.exit, o.took, o.text.as_str(), o.failed), (Some(2), Some(1.5), "no\n", true));
        let o = output("Chunk ID: ab12\nWall time: 0.1 seconds\nProcess running with session ID 7\nOutput:\nx");
        assert_eq!((o.session.as_deref(), o.text.as_str()), (Some("7"), "x"));
        let o = output(r#"{"output":"ok","metadata":{"exit_code":0,"duration_seconds":0.2}}"#);
        assert_eq!((o.exit, o.took, o.text.as_str()), (Some(0), Some(0.2), "ok"));
        assert_eq!(output("Output:\nplain").text, "Output:\nplain");
        assert!(output("Script failed\nWall time 0.1 seconds\nOutput:\nwhy").failed);
    }

    #[test]
    fn the_only_call_in_a_script() {
        let js = "const r = await tools.exec_command({cmd:\"a \\\"b\\\"\\n\", 'workdir':'/x', n: 5}); text(r.output);";
        assert_eq!(only_call(js), Some(("exec_command".into(), json!({"cmd": "a \"b\"\n", "workdir": "/x", "n": 5}))));
        assert_eq!(only_call("tools.apply_patch(`*** Begin`)"), Some(("apply_patch".into(), json!("*** Begin"))));
        assert_eq!(only_call("tools.exec_command({cmd: `a ${b}`})"), None);
        assert_eq!(only_call("tools.exec_command({cmd: 'a' + b})"), None);
        assert_eq!(only_call("tools.exec_command(c); tools.exec_command(d)"), None);
        assert_eq!(only_call("tools.exec_command({cmd:"), None);
    }

    #[test]
    fn a_patch_in_changes() {
        let p = "*** Begin Patch\n*** Update File: a.rs\n*** Move to: b.rs\n@@ fn x\n one\n-two\n+three\n+four\n\
                 *** Add File: c\n+new\n*** Delete File: d\n*** End Patch";
        let c = patch(p);
        assert_eq!(c.len(), 3);
        assert_eq!((c[0].moved.as_deref(), c[0].added, c[0].removed, c[0].hunks.len()), (Some("b.rs"), 2, 1, 1));
        assert_eq!((c[1].kind, c[1].added, c[2].kind), (ChangeKind::Added, 1, ChangeKind::Deleted));
    }

    #[test]
    fn questions_and_answers() {
        let q = json!({"questions": [{"id": "q", "header": "H", "question": "Which?", "options": [{"label": "A"}]}]});
        let (q, ids) = questions(&q);
        assert_eq!((q[0].text.as_str(), q[0].options.len(), ids), ("Which?", 1, vec!["q".to_string()]));
        assert_eq!(answers(r#"{"answers":{"q":{"answers":["A"]}}}"#, "q"), ["A"]);
    }
}
