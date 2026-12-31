//! JSON for a person: on one line, or laid out without its quotes and braces.

use ct_trace::{Body, text::one_line};
use serde_json::Value;

use super::numbers::many;
use super::page::Page;
use crate::viewer::text::{Style, Text};

/// Longer texts aren't taken apart: they are shown as they are.
const LONG: usize = 512 * 1024;
/// How much of one value is said on a line.
const SHORT: usize = 60;

/// An object or a list, when all of it is there.
pub fn parse(b: &Body) -> Option<Value> {
    let s = b.head.trim_start();
    (b.cut == 0 && s.len() <= LONG && s.starts_with(['{', '['])).then(|| serde_json::from_str(s).ok()).flatten()
}

/// The arguments of a tool on one line. What is empty isn't said.
pub fn line(page: &Page, b: &Body) -> Text {
    let mut t = Text::new();
    let Some(Value::Object(fields)) = parse(b) else {
        // a script can begin with a line for the tool that runs it
        let mut script = b.head.trim_start();
        while let Some((_, rest)) = script.split_once('\n').filter(|(first, _)| first.starts_with("//")) {
            script = rest.trim_start();
        }
        let s = one_line(script, 300);
        t.add(Style::DIM, if s == "{}" { "" } else { &s });
        return t;
    };
    for (key, v) in &fields {
        let said = short(page, v);
        if !said.is_empty() {
            t.add(Style::DIM, if t.is_empty() { "" } else { "  " });
            t.add(Style::DIM, key).add(Style::DIM, ": ").add(Style::PLAIN, &said);
        }
    }
    t
}

fn short(page: &Page, v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => {
            let s = one_line(&page.short(s), SHORT + 1);
            if s.chars().count() > SHORT { s.chars().take(SHORT - 1).chain(['…']).collect() } else { s }
        }
        Value::Array(a) if a.is_empty() => String::new(),
        Value::Array(a) => {
            let flat = a.iter().all(|v| !v.is_object() && !v.is_array());
            let all = a.iter().take(8).map(|v| short(page, v)).collect::<Vec<_>>().join(", ");
            if flat && a.len() <= 8 && all.chars().count() <= SHORT { all } else { many(a.len(), "item") }
        }
        Value::Object(o) if o.is_empty() => String::new(),
        Value::Object(o) => many(o.len(), "field"),
        other => other.to_string(),
    }
}

/// All of it: a field on a line, what is inside it further in, and strings with their real line breaks.
pub fn lay(page: &mut Page, indent: usize, v: &Value) {
    match v {
        Value::Object(o) if !o.is_empty() => {
            for (key, v) in o {
                let mut t = Text::of(Style::TYPE, key);
                t.add(Style::DIM, ":");
                field(page, indent, t, v);
            }
        }
        Value::Array(a) if !a.is_empty() => {
            for v in a {
                field(page, indent, Text::of(Style::DIM, "-"), v);
            }
        }
        v => page.wrapped(indent, scalar(v)),
    }
}

fn scalar(v: &Value) -> Text {
    match v {
        Value::String(s) if s.is_empty() => Text::of(Style::DIM, "\"\""),
        Value::String(s) => Text::of(Style::PLAIN, s),
        Value::Array(_) => Text::of(Style::DIM, "[]"),
        Value::Object(_) => Text::of(Style::DIM, "{}"),
        other => Text::of(Style::NUMBER, &other.to_string()),
    }
}

fn field(page: &mut Page, indent: usize, mut name: Text, v: &Value) {
    if page.full() {
        return page.leave(1);
    }
    // far inside, going further in would leave no room
    let inside = if indent + 2 < page.width / 2 { indent + 2 } else { indent };
    match v {
        Value::Object(o) if !o.is_empty() && name.as_str() == "-" => {
            // the first field stands beside the dash
            for (i, (key, v)) in o.iter().enumerate() {
                let mut t = Text::of(Style::DIM, if i == 0 { "- " } else { "  " });
                t.add(Style::TYPE, key).add(Style::DIM, ":");
                field(page, indent, t, v);
            }
        }
        Value::Object(o) if !o.is_empty() => {
            page.row(indent, name);
            lay(page, inside, v);
        }
        Value::Array(a) if !a.is_empty() => {
            page.row(indent, name);
            lay(page, inside, v);
        }
        Value::String(s) if s.trim_end().contains('\n') => {
            page.row(indent, name);
            page.text(inside + 2 * usize::from(indent == inside), Style::PLAIN, s);
        }
        v => {
            name.add(Style::PLAIN, " ").append(&scalar(v));
            let mut rows = name.split(page.width.saturating_sub(indent)).into_iter();
            if let Some(first) = rows.next() {
                page.row(indent, first);
            }
            let rest = rows.fold(Text::new(), |mut all, r| {
                all.append(&r);
                all
            });
            if !rest.is_empty() {
                page.wrapped(inside, rest);
            }
        }
    }
}
