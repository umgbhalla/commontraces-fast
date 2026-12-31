//! What the privacy model tagged, sorted into what is replaced and what a person should look at. The model
//! itself runs elsewhere.

use std::collections::HashSet;

use indexmap::{IndexMap, IndexSet};

use crate::convert::lines;
use crate::json::{JsonError, Value, float_repr};
use crate::redact::unsafe_value;
use crate::unicode;

/// Something the model tagged: the text itself, the model's own label, and how sure it was.
#[derive(Clone, Debug, PartialEq)]
pub struct Tag {
    pub text: String,
    pub label: String,
    pub score: f64,
}

/// What the model tagged and the cli left in.
#[derive(Clone, Debug, PartialEq)]
pub struct Unsure {
    pub text: String,
    pub label: String,
    pub score: f64,
    pub times: usize,
    pub why: String,
}

/// The placeholder a model's label becomes. openai/privacy-filter's are known; another model's are matched by
/// what the label says.
#[must_use]
pub fn placeholder_label(name: &str) -> String {
    let known = match name {
        "private_person" => "PERSON",
        "private_email" => "EMAIL",
        "private_phone" => "PHONE",
        "private_address" => "ADDRESS",
        "private_url" => "URL",
        "private_date" => "DATE",
        "account_number" => "ACCOUNT",
        "secret" => "SECRET",
        _ => "",
    };
    if !known.is_empty() {
        return known.into();
    }
    const WORDS: [(&str, &str); 24] = [
        ("mail", "EMAIL"),
        ("phone", "PHONE"),
        ("user", "USER"),
        ("ip", "IP"),
        ("address", "ADDRESS"),
        ("location", "ADDRESS"),
        ("url", "URL"),
        ("birth", "BIRTHDATE"),
        ("dob", "BIRTHDATE"),
        ("date", "DATE"),
        ("secret", "SECRET"),
        ("password", "SECRET"),
        ("key", "SECRET"),
        ("token", "SECRET"),
        ("account", "ACCOUNT"),
        ("card", "ACCOUNT"),
        ("iban", "ACCOUNT"),
        ("ssn", "ACCOUNT"),
        ("financ", "ACCOUNT"),
        ("org", "COMPANY"),
        ("company", "COMPANY"),
        ("person", "PERSON"),
        ("name", "PERSON"),
        ("", ""),
    ];
    let n = name.to_lowercase();
    for (word, label) in &WORDS[..23] {
        if if *word == "ip" { n.starts_with("ip") } else { n.contains(word) } {
            return (*label).into();
        }
    }
    let mut out = String::new();
    for c in n.to_uppercase().chars() {
        if c.is_ascii_uppercase() {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let out = unicode::head(out.trim_matches('_'), 20).to_owned();
    if out.is_empty() { "PRIVATE".into() } else { out }
}

/// What a model may tag that the cli still leaves in, by the model's own label, and whether a person should
/// be shown it.
fn leaves(raw: &str) -> Option<(&'static str, bool)> {
    Some(match raw {
        "ORG" => ("a company or organisation", true),
        "LOCATION" => ("a place", true),
        "URL" => ("a link or a host", true),
        "DATETIME" => ("a date or a time", false),
        "MISC" => ("a detail about a person, like a job title", false),
        _ => return None,
    })
}

/// Agents and models that the privacy model takes for people.
const NOT_PEOPLE: [&str; 18] = [
    "claude",
    "claude code",
    "codex",
    "gemini",
    "copilot",
    "cursor",
    "cline",
    "goose",
    "qwen",
    "aider",
    "chatgpt",
    "gpt",
    "grok",
    "sonnet",
    "opus",
    "haiku",
    "anthropic",
    "openai",
];

/// Why the cli leaves in a value the model tagged, whatever its score, or None when it would replace it.
/// label is the placeholder's (PERSON, ...), raw the model's own, and names the words the trace is made of.
#[must_use]
pub fn model_kept(value: &str, label: &str, names: &HashSet<String>, raw: &str) -> Option<String> {
    if let Some((what, _)) = leaves(raw) {
        return Some(format!("{what}: most are public, so these stay in unless you take one out"));
    }
    if label == "DATE" {
        return Some("dates stay in".into());
    }
    if names.contains(value) {
        return Some("a word the trace itself uses, like a tool's name".into());
    }
    if label == "PERSON" && NOT_PEOPLE.contains(&value.to_lowercase().as_str()) {
        return Some("the name of an agent or a model".into());
    }
    unsafe_value(value).map(str::to_owned)
}

/// Words that are part of the trace's own shape: field names, and the names of the tools and the model it
/// used. Bash is not a person.
pub fn structural_names(text: &str) -> Result<HashSet<String>, JsonError> {
    const WORDS: [&str; 20] = [
        "session",
        "message",
        "user",
        "assistant",
        "tool",
        "system",
        "type",
        "role",
        "content",
        "reasoningContent",
        "toolCalls",
        "toolCallId",
        "function",
        "name",
        "arguments",
        "attachments",
        "data",
        "file",
        "model",
        "harness",
    ];
    let mut names: HashSet<String> = WORDS.iter().map(|&s| s.to_owned()).collect();
    for r in lines(text, false)?.unwrap_or_default() {
        let m = r.at("message");
        if m.as_dict().is_some() {
            let calls = m.at("toolCalls").as_list().unwrap_or_default();
            let used = std::iter::once(m.at("model")).chain(calls.iter().map(|c| c.at("function").at("name")));
            names.extend(used.filter_map(Value::as_str).map(str::to_owned));
        } else if r.at("type").is("session") {
            names.extend(r.as_dict().into_iter().flatten().filter_map(|(_, v)| v.as_str()).map(str::to_owned));
        }
    }
    Ok(names)
}

/// round(x, 2)
fn two_places(x: f64) -> f64 {
    format!("{x:.2}").parse().unwrap_or(x)
}

/// What the model tagged, sorted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Findings {
    /// What gets replaced: (value, label).
    pub sure: Vec<(String, String)>,
    /// What is left in for a person or their agent to look at, highest score first.
    pub unsure: Vec<Unsure>,
}

/// Sorts what the model tagged by whether it is replaced.
pub fn model_findings(text: &str, tags: &[Tag], threshold: f64) -> Result<Findings, JsonError> {
    let names = if text.starts_with('{') { structural_names(text)? } else { HashSet::new() };
    let mut sure = IndexSet::new();
    let mut unsure: IndexMap<&str, Unsure> = IndexMap::new();
    for t in tags {
        let label = placeholder_label(&t.label);
        let kept = model_kept(&t.text, &label, &names, "").is_some();
        let why = if let Some((what, listed)) = leaves(&t.label) {
            if !listed || t.score < threshold || kept {
                continue;
            }
            format!("tagged as {what}. These stay in, since most are public: take it out if this one is private")
        } else if kept {
            continue; // dates are everywhere in a log, and the rest can't be told from noise
        } else if t.score >= threshold {
            sure.insert((t.text.clone(), label));
            continue;
        } else {
            format!("scored {:.2}, under the {} it takes to be replaced", t.score, float_repr(threshold))
        };
        let u =
            unsure.entry(&t.text).or_insert_with(|| Unsure { text: t.text.clone(), label, score: 0.0, times: 0, why });
        u.score = u.score.max(two_places(t.score));
        u.times += 1;
    }
    let mut unsure: Vec<Unsure> = unsure.into_values().filter(|u| !sure.iter().any(|(v, _)| *v == u.text)).collect();
    unsure.sort_by(|a, b| b.score.total_cmp(&a.score));
    Ok(Findings { sure: sure.into_iter().collect(), unsure })
}
