//! The redaction rules, and what they match.
//!
//! The patterns are the Python's, word for word: the site serves them as /rules.json. Rust's regex crate
//! has no look-around and draws word boundaries differently from Python, so each rule is run here as a
//! core pattern plus what has to stand before and after it. conformance/ checks that against the Python.

use std::sync::LazyLock;

use aho_corasick::AhoCorasick;
use regex_automata::{Anchored, Input, meta::Regex};

use crate::unicode::{self, SPACE_CLASS, decimal_class, is_word, word_class};
use crate::{Value, dict};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Refused by the site while it still matches.
    Secret,
    /// Replaced on the device, and shown for review.
    Pii,
}

impl Kind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Kind::Secret => "secret",
            Kind::Pii => "pii",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    Entropy,
    Luhn,
    PublicIp,
    NotExample,
    NotGenericUser,
}

impl Check {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Check::Entropy => "entropy",
            Check::Luhn => "luhn",
            Check::PublicIp => "public_ip",
            Check::NotExample => "not_example",
            Check::NotGenericUser => "not_generic_user",
        }
    }

    #[must_use]
    pub fn passes(self, v: &str) -> bool {
        match self {
            Check::Entropy => shannon(v) >= 3.2 && v.chars().any(unicode::is_digit) && v.chars().any(unicode::is_alpha),
            Check::Luhn => luhn(v),
            Check::PublicIp => public_ip(v),
            Check::NotExample => {
                let v = v.to_lowercase();
                let host = v.rsplit('@').next().unwrap_or(&v);
                !EXAMPLE_DOMAINS.iter().any(|d| host.ends_with(d))
            }
            Check::NotGenericUser => !GENERIC_USERS.contains(&v),
        }
    }
}

#[derive(Debug)]
pub struct Rule {
    pub id: &'static str,
    pub kind: Kind,
    pub label: &'static str,
    pub pattern: &'static str,
    /// The group that holds the value, when that isn't the whole match.
    pub group: Option<u8>,
    pub check: Option<Check>,
}

const fn rule(id: &'static str, kind: Kind, label: &'static str, pattern: &'static str) -> Rule {
    Rule { id, kind, label, pattern, group: None, check: None }
}

impl Rule {
    const fn group(self) -> Rule {
        Rule { group: Some(1), ..self }
    }
    const fn check(self, c: Check) -> Rule {
        Rule { check: Some(c), ..self }
    }
}

use Kind::{Pii, Secret};

/// Every rule, in the order the Python runs them.
pub static RULES: [Rule; 25] = [
    rule("private_key", Secret, "PRIVATE_KEY",
         r"-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----(?:(?:(?!-----BEGIN)[\s\S])*?-----END [A-Z ]*PRIVATE KEY(?: BLOCK)?-----|(?:[^A-Za-z0-9+/=\-]{1,12}(?:\d{1,6}[^A-Za-z0-9+/=]{1,3})?[A-Za-z0-9+/=]{16,}){1,400})"),
    rule("aws_access_key", Secret, "AWS_KEY", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
    rule("anthropic_key", Secret, "API_KEY", r"\bsk-ant-[A-Za-z0-9_\-]{20,}"),
    rule("openai_key", Secret, "API_KEY", r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_\-]{32,}"),
    rule("github_token", Secret, "GITHUB_TOKEN", r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{40,})"),
    rule("gitlab_token", Secret, "API_KEY", r"\bglpat-[A-Za-z0-9_\-]{20,}"),
    rule("slack_token", Secret, "SLACK_TOKEN", r"\bxox[abposr]-[A-Za-z0-9\-]{10,}"),
    rule("slack_webhook", Secret, "WEBHOOK", r"https://hooks\.slack\.com/services/[A-Za-z0-9/]{20,}"),
    rule("google_api_key", Secret, "API_KEY", r"\bAIza[0-9A-Za-z_\-]{35}"),
    rule("stripe_key", Secret, "API_KEY", r"\b(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{20,}"),
    rule("hf_token", Secret, "HF_TOKEN", r"\bhf_[A-Za-z0-9]{30,}"),
    rule("npm_token", Secret, "API_KEY", r"\bnpm_[A-Za-z0-9]{36}"),
    rule("jwt", Secret, "JWT",
         r"(?<![A-Za-z0-9_\-])eyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}"),
    rule("bearer", Secret, "TOKEN", r"[Bb]earer\s+([A-Za-z0-9._~+/=\-]{20,})").group().check(Check::Entropy),
    rule("url_password", Secret, "PASSWORD",
         r#"\b[a-z][a-z0-9+.\-]{1,20}://[^\s:/@\"'\\]{1,64}:([^\s@/\"'\\]{3,128})@"#).group(),
    rule("assigned_secret", Secret, "SECRET",
         r#"(?:[Aa][Pp][Ii][_\-]?[Kk][Ee][Yy]|[Ss][Ee][Cc][Rr][Ee][Tt]|[Tt][Oo][Kk][Ee][Nn]|[Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd]|[Pp][Aa][Ss][Ss][Ww][Dd]|ACCESS_KEY|AUTH)[A-Za-z_]{0,20}\\?[\"']?\s{0,3}[:=]\s{0,3}\\?[\"']?([A-Za-z0-9_\-./+=]{16,})"#)
        .group().check(Check::Entropy),
    rule("cookie", Secret, "COOKIE", r#"[Ss]et-[Cc]ookie:\s{0,3}[^=\s;]{1,64}=([^\s;\"'\\]{12,})"#)
        .group().check(Check::Entropy),
    rule("url_signature", Secret, "TOKEN",
         r#"[?&](?:X-Amz-Signature|X-Amz-Credential|X-Amz-Security-Token|X-Goog-Signature|X-Goog-Credential|Signature|sig|token|access_token|api_key|apikey)=([^&\s\"'\\#]{12,})"#)
        .group().check(Check::Entropy),
    rule("meta_token", Secret, "TOKEN",
         r#"<meta[^>]{0,80}name=\\?[\"']?[A-Za-z_\-]{0,30}(?:token|csrf)[A-Za-z_\-]{0,30}\\?[\"']?[^>]{0,40}content=\\?[\"']([^\"'\\]{12,})"#)
        .group().check(Check::Entropy),
    rule("email", Pii, "EMAIL", r"\b[A-Za-z0-9._%+\-]{1,64}@[A-Za-z0-9.\-]{1,190}\.[A-Za-z]{2,24}\b")
        .check(Check::NotExample),
    rule("phone", Pii, "PHONE",
         r"(?<![\w.\-/])(?:\+\d{1,3}[ .\-]?)?\(?\d{3}\)?[ .\-]\d{3}[ .\-]\d{4}(?![\w.\-/])"),
    rule("ssn", Pii, "ID_NUMBER", r"(?<![\w\-])\d{3}-\d{2}-\d{4}(?![\w\-])"),
    rule("card", Pii, "CARD", r"(?<![\w\-.])(?:\d[ \-]?){12,18}\d(?![\w\-]|\.\d)").check(Check::Luhn),
    rule("ipv4", Pii, "IP", r"(?<![\w.])(?:\d{1,3}\.){3}\d{1,3}(?![\w.])").check(Check::PublicIp),
    rule("home_user", Pii, "USER", r"(?:/Users/|/home/|[A-Za-z]:\\{1,2}Users\\{1,2})([A-Za-z0-9._\-]{2,64})")
        .group().check(Check::NotGenericUser),
];

/// What the site serves as /rules.json.
#[must_use]
pub fn rules_json() -> Value {
    let one = |r: &Rule| {
        let mut d = dict! { "id" => r.id, "kind" => r.kind.name(), "label" => r.label, "pattern" => r.pattern };
        if let Some(g) = r.group {
            d.insert("group".into(), i64::from(g).into());
        }
        if let Some(c) = r.check {
            d.insert("check".into(), c.name().into());
        }
        Value::Dict(d)
    };
    Value::List(RULES.iter().map(one).collect())
}

const GENERIC_USERS: [&str; 27] = [
    "user",
    "ubuntu",
    "root",
    "runner",
    "admin",
    "node",
    "app",
    "USER",
    "shared",
    "Shared",
    "ec2-user",
    "vscode",
    "codespace",
    "debian",
    "you",
    "me",
    "cloud-user",
    "fedora",
    "core",
    "centos",
    "bitnami",
    "almalinux",
    "suse",
    "alpine",
    "nobody",
    "opc",
    "nonroot",
];
const EXAMPLE_DOMAINS: [&str; 7] = [
    "example.com",
    "example.org",
    "example.net",
    "anthropic.com",
    "openai.com",
    "users.noreply.github.com",
    "localhost",
];

/// Bits per character.
#[must_use]
pub fn shannon(s: &str) -> f64 {
    let mut chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return 0.0;
    }
    let n = chars.len() as f64;
    chars.sort_unstable();
    -chars.chunk_by(|a, b| a == b).map(|same| same.len() as f64 / n).map(|p| p * p.log2()).sum::<f64>()
}

fn luhn(s: &str) -> bool {
    let d: Vec<u32> = s.chars().filter_map(unicode::decimal_value).collect();
    if !(13..=19).contains(&d.len()) {
        return false;
    }
    let total: u32 = d
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &x)| {
            if i % 2 == 0 {
                x
            } else if x > 4 {
                2 * x - 9
            } else {
                2 * x
            }
        })
        .sum();
    total.is_multiple_of(10) && d.iter().any(|&x| x != d[0])
}

fn public_ip(s: &str) -> bool {
    let p: Vec<u32> =
        s.split('.').map(|part| part.chars().fold(0, |n, c| n * 10 + unicode::decimal_value(c).unwrap_or(0))).collect();
    let [a, b, c, d] = p[..] else { return false };
    if [a, b, c, d].iter().any(|&x| x > 255) {
        return false;
    }
    let private = matches!(a, 0 | 10 | 127)
        || a >= 224
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 100 && (64..=127).contains(&b));
    if private || matches!(s, "1.1.1.1" | "8.8.8.8" | "8.8.4.4" | "1.0.0.1") {
        return false;
    }
    // version strings like 1.2.3.4 look like IPs; require a real-looking first octet
    a >= 11 || b >= 10
}

/// What may stand before a match. Nothing before it at all is always fine.
enum Before {
    Any,
    /// \b before a word character.
    NotWord,
    /// (?<![A-Za-z0-9_\-])
    NotTokenChar,
}

/// How a rule is run.
enum Engine {
    PrivateKey {
        begin: Regex,
        end: Regex,
    },
    /// Starts with one of a few fixed strings: look for those, then match the rest from there.
    Prefix {
        starts: AhoCorasick,
        before: Before,
        rx: Regex,
    },
    /// Runs as one pattern, which takes in the character on either side that Python only looks at.
    /// gate: strings of which one has to be there. led: whether the pattern takes in one in front.
    Whole {
        gate: &'static [&'static str],
        led: bool,
        rx: Regex,
    },
}

/// Python's pattern with its own \s, \d and \w spelled out.
fn spelled_out(pattern: &str) -> String {
    let (space, digit, word) = (SPACE_CLASS, decimal_class(), word_class());
    let mut out = String::new();
    let (mut chars, mut in_class) = (pattern.chars(), false);
    while let Some(c) = chars.next() {
        if c != '\\' {
            in_class = match c {
                '[' => true,
                ']' => false,
                _ => in_class,
            };
            out.push(c);
            continue;
        }
        let e = chars.next().unwrap_or('\\');
        let class: &str = match e {
            's' => space,
            'd' => &digit,
            'w' => &word,
            _ => {
                out.push('\\');
                out.push(e);
                continue;
            }
        };
        if in_class {
            out.push_str(class);
        } else {
            out.push('[');
            out.push_str(class);
            out.push(']');
        }
    }
    out
}

fn build(pattern: &str) -> Regex {
    Regex::builder()
        .configure(Regex::config().nfa_size_limit(Some(64 << 20)).hybrid_cache_capacity(8 << 20))
        .build(pattern)
        .unwrap_or_else(|e| panic!("a rule doesn't compile, so nothing may be cleaned: {e}"))
}

fn whole(gate: &'static [&'static str], before: &str, core: &str, after: &str) -> Engine {
    Engine::Whole { gate, led: !before.is_empty(), rx: build(&spelled_out(&format!("{before}({core}){after}"))) }
}

fn prefix(starts: &[&str], before: Before, core: &str) -> Engine {
    prefix_then(starts, before, core, "")
}

fn prefix_then(starts: &[&str], before: Before, core: &str, after: &str) -> Engine {
    let starts = AhoCorasick::new(starts).unwrap_or_else(|e| panic!("a rule doesn't compile: {e}"));
    Engine::Prefix { starts, before, rx: build(&spelled_out(&format!("({core}){after}"))) }
}

fn engine(r: &Rule) -> Engine {
    let p = r.pattern;
    let bare = p.strip_prefix(r"\b").unwrap_or(p);
    match r.id {
        "private_key" => Engine::PrivateKey {
            begin: build(r"-----BEGIN [A-Z ]*PRIVATE KEY(?: BLOCK)?-----"),
            end: build(r"-----END [A-Z ]*PRIVATE KEY(?: BLOCK)?-----"),
        },
        "aws_access_key" => {
            prefix_then(&["AKIA", "ASIA"], Before::NotWord, r"(?:AKIA|ASIA)[0-9A-Z]{16}", r"(?:[^\w]|\z)")
        }
        "anthropic_key" => prefix(&["sk-ant-"], Before::NotWord, bare),
        "openai_key" => prefix(&["sk-"], Before::NotWord, bare),
        "github_token" => prefix(&["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"], Before::NotWord, bare),
        "gitlab_token" => prefix(&["glpat-"], Before::NotWord, bare),
        "slack_token" => prefix(&["xox"], Before::NotWord, bare),
        "slack_webhook" => prefix(&["https://hooks.slack.com/services/"], Before::Any, bare),
        "google_api_key" => prefix(&["AIza"], Before::NotWord, bare),
        "stripe_key" => prefix(&["sk_live_", "sk_test_", "rk_live_", "rk_test_"], Before::NotWord, bare),
        "hf_token" => prefix(&["hf_"], Before::NotWord, bare),
        "npm_token" => prefix(&["npm_"], Before::NotWord, bare),
        "jwt" => prefix(&["eyJ"], Before::NotTokenChar, p.strip_prefix(r"(?<![A-Za-z0-9_\-])").unwrap_or(p)),
        "bearer" => prefix(&["Bearer", "bearer"], Before::Any, p),
        "url_password" => whole(&["://"], r"(?:\A|[^\w])", bare, ""),
        "cookie" => prefix(&["Set-Cookie:", "Set-cookie:", "set-Cookie:", "set-cookie:"], Before::Any, p),
        "url_signature" => prefix(&["?", "&"], Before::Any, p),
        "meta_token" => prefix(&["<meta"], Before::Any, p),
        "home_user" => whole(&["/Users/", "/home/", "Users\\"], "", p, ""),
        // \b before a dot or a dash asks for a letter in front of it, and before a letter for none.
        "email" => Engine::Whole { gate: &["@"], led: true, rx: build(&spelled_out(EMAIL)) },
        "phone" => whole(
            &[],
            r"(?:\A|[^\w.\-/])",
            r"(?:\+\d{1,3}[ .\-]?)?\(?\d{3}\)?[ .\-]\d{3}[ .\-]\d{4}",
            r"(?:[^\w.\-/]|\z)",
        ),
        "ssn" => whole(&["-"], r"(?:\A|[^\w\-])", r"\d{3}-\d{2}-\d{4}", r"(?:[^\w\-]|\z)"),
        "card" => whole(&[], r"(?:\A|[^\w\-.])", r"(?:\d[ \-]?){12,18}\d", r"(?:[^\w\-.]|\.(?:[^\d]|\z)|\z)"),
        "ipv4" => whole(&["."], r"(?:\A|[^\w.])", r"(?:\d{1,3}\.){3}\d{1,3}", r"(?:[^\w.]|\z)"),
        _ => whole(&[], "", p, ""),
    }
}

const EMAIL: &str = r"(?:(?:\A|[^\w])([A-Za-z0-9_][A-Za-z0-9._%+\-]{0,63}@[A-Za-z0-9.\-]{1,190}\.[A-Za-z]{2,24})|[\w]([.%+\-][A-Za-z0-9._%+\-]{0,63}@[A-Za-z0-9.\-]{1,190}\.[A-Za-z]{2,24}))(?:[^\w]|\z)";

impl Engine {
    /// Every match, as (where the value starts, where it ends), in order and without overlaps.
    fn each(&self, text: &str, group: Option<u8>, mut take: impl FnMut(usize, usize)) {
        let mut at = 0;
        match self {
            Engine::PrivateKey { begin, end } => {
                while let Some(b) = begin.find(Input::new(text).range(at..)) {
                    if let Some(e) = private_key_end(text, b.end(), end) {
                        take(b.start(), e);
                        at = e;
                    } else {
                        at = b.start() + 1;
                    }
                }
            }
            Engine::Prefix { starts, before, rx } => {
                let mut caps = rx.create_captures();
                while let Some(m) = starts.find(aho_corasick::Input::new(text).range(at..)) {
                    let s = m.start();
                    at = s + 1;
                    let ok = text[..s].chars().next_back().is_none_or(|c| match before {
                        Before::Any => true,
                        Before::NotWord => !is_word(c),
                        Before::NotTokenChar => !(c.is_ascii_alphanumeric() || c == '_' || c == '-'),
                    });
                    if !ok {
                        continue;
                    }
                    rx.captures(Input::new(text).range(s..).anchored(Anchored::Yes), &mut caps);
                    let Some(whole) = caps.get_group(1) else { continue };
                    let v = if group.is_some() { caps.get_group(2) } else { None }.unwrap_or(whole);
                    take(v.start, v.end);
                    at = whole.end;
                }
            }
            Engine::Whole { gate, led, rx } => {
                let there = |g: &&str| memchr::memmem::find(text.as_bytes(), g.as_bytes()).is_some();
                if !gate.is_empty() && !gate.iter().any(there) {
                    return;
                }
                let mut caps = rx.create_captures();
                loop {
                    // One character back: what stands in front of a match may be the end of the last one.
                    let back = if *led { text[..at].chars().next_back().map_or(0, char::len_utf8) } else { 0 };
                    rx.captures(Input::new(text).range(at - back..), &mut caps);
                    let (one, two) = (caps.get_group(1), caps.get_group(2));
                    let Some(whole) = one.or(two) else { return };
                    let v = if group.is_some() { two } else { None }.unwrap_or(whole);
                    take(v.start, v.end);
                    at = whole.end;
                }
            }
        }
    }
}

/// Where a private key ends, given where its BEGIN line does: at its END line, or, for one that was cut
/// off, after as much of its body as there is.
fn private_key_end(text: &str, from: usize, end: &Regex) -> Option<usize> {
    let next = memchr::memmem::find(&text.as_bytes()[from..], b"-----BEGIN").map(|i| from + i);
    // An END line's own dashes may be the start of the next BEGIN.
    let stop = next.map_or(text.len(), |n| n + 5);
    if let Some(m) = end.find(Input::new(text).range(from..stop))
        && next.is_none_or(|n| m.start() < n)
    {
        return Some(m.end());
    }
    let (mut at, mut rows) = (from, 0);
    while rows < 400 {
        let Some(e) = key_row(&text[at..]) else { break };
        at += e;
        rows += 1;
    }
    (rows > 0).then_some(at)
}

fn body(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')
}

/// [^A-Za-z0-9+/=\-]{1,12}(?:\d{1,6}[^A-Za-z0-9+/=]{1,3})?[A-Za-z0-9+/=]{16,} from the start of text,
/// trying what Python would in the order it would.
fn key_row(text: &str) -> Option<usize> {
    let run = |s: &str, most: usize, test: &dyn Fn(char) -> bool| -> Vec<usize> {
        // where the run can stop, longest first
        let mut ends: Vec<usize> =
            s.char_indices().take(most).take_while(|&(_, c)| test(c)).map(|(i, c)| i + c.len_utf8()).collect();
        ends.reverse();
        ends
    };
    let packed = |s: &str| -> Option<usize> {
        let n = s.bytes().take_while(|&b| body(b as char)).count();
        (n >= 16).then_some(n)
    };
    for a in run(text, 12, &|c| !body(c) && c != '-') {
        let rest = &text[a..];
        for d in run(rest, 6, &unicode::is_decimal) {
            for c in run(&rest[d..], 3, &|c| !body(c)) {
                if let Some(n) = packed(&rest[d + c..]) {
                    return Some(a + d + c + n);
                }
            }
        }
        if let Some(n) = packed(rest) {
            return Some(a + n);
        }
    }
    None
}

static ENGINES: [LazyLock<Engine>; 25] = {
    macro_rules! at { ($($i:literal)*) => { [$(LazyLock::new(|| engine(&RULES[$i]))),*] } }
    at!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24)
};

/// One thing a rule matched. The places are bytes.
#[derive(Clone, Copy, Debug)]
pub struct Hit<'t> {
    pub start: usize,
    pub end: usize,
    pub value: &'t str,
    pub rule: &'static Rule,
}

/// Every rule match, after its check, rule by rule. secrets_only leaves out the personal kind.
#[must_use]
pub fn find(text: &str, secrets_only: bool) -> Vec<Hit<'_>> {
    let mut out = Vec::new();
    for (rule, engine) in RULES.iter().zip(&ENGINES) {
        if secrets_only && rule.kind != Kind::Secret {
            continue;
        }
        if !worth_running(rule, text) {
            continue;
        }
        engine.each(text, rule.group, |start, end| {
            let value = &text[start..end];
            if !is_placeholder(value) && rule.check.is_none_or(|c| c.passes(value)) {
                out.push(Hit { start, end, value, rule });
            }
        });
    }
    out
}

/// A cheap look before a rule's pattern is compiled or run: false only when it can't match.
fn worth_running(rule: &Rule, text: &str) -> bool {
    let digits = |n: usize| text.len() >= n && text.chars().filter(|&c| unicode::is_decimal(c)).take(n).count() == n;
    match rule.id {
        "private_key" => memchr::memmem::find(text.as_bytes(), b"-----BEGIN").is_some(),
        "phone" => digits(10),
        "ssn" => digits(9),
        "card" => digits(13),
        "ipv4" => digits(4),
        _ => true,
    }
}

/// Whether the whole of a string is a placeholder, like [EMAIL_2].
#[must_use]
pub fn is_placeholder(s: &str) -> bool {
    s.starts_with('[') && placeholder_at(s) == Some(s.len())
}

/// How long the placeholder that text starts with is: \[[A-Z_]+_\d+\]
fn placeholder_at(s: &str) -> Option<usize> {
    let inner = s.strip_prefix('[')?;
    let name = inner.bytes().take_while(|&b| b.is_ascii_uppercase() || b == b'_').count();
    if name < 2 || !inner[..name].ends_with('_') {
        return None;
    }
    let rest = &inner[name..];
    let digits: usize = rest.chars().take_while(|&c| unicode::is_decimal(c)).map(char::len_utf8).sum();
    (digits > 0 && rest[digits..].starts_with(']')).then_some(1 + name + digits + 1)
}

/// PLACEHOLDER.search
#[must_use]
pub fn has_placeholder(s: &str) -> bool {
    memchr::memchr_iter(b'[', s.as_bytes()).any(|i| placeholder_at(&s[i..]).is_some())
}

/// Every placeholder in a text, as (its label, its number).
pub fn placeholders(s: &str) -> impl Iterator<Item = (&str, usize)> {
    memchr::memchr_iter(b'[', s.as_bytes()).filter_map(|i| {
        let whole = &s[i + 1..i + placeholder_at(&s[i..])? - 1];
        let (label, n) = whole.rsplit_once('_')?;
        let n = n
            .chars()
            .filter_map(unicode::decimal_value)
            .fold(0, |n: usize, d| n.saturating_mul(10).saturating_add(d as usize));
        (!label.is_empty() && !label.starts_with('_')).then_some((label, n))
    })
}

/// PLACEHOLDER.sub("", s)
#[must_use]
pub fn without_placeholders(s: &str) -> String {
    let (mut out, mut at) = (String::with_capacity(s.len()), 0);
    while let Some(i) = s[at..].find('[').map(|i| at + i) {
        if let Some(n) = placeholder_at(&s[i..]) {
            out.push_str(&s[at..i]);
            at = i + n;
        } else {
            out.push_str(&s[at..=i]);
            at = i + 1;
        }
    }
    out + &s[at..]
}

/// Whether a placeholder was cut in two: \[[A-Z][A-Z_]*\d*$|^[A-Z_]*_\d+\]
#[must_use]
pub fn has_half_placeholder(s: &str) -> bool {
    let cut_end = |s: &str| {
        s.rfind('[').is_some_and(|i| {
            let rest = &s[i + 1..];
            let name = rest.bytes().take_while(|&b| b.is_ascii_uppercase() || b == b'_').count();
            name > 0 && !rest.starts_with('_') && rest[name..].chars().all(unicode::is_decimal)
        })
    };
    if cut_end(s) || s.strip_suffix('\n').is_some_and(cut_end) {
        return true;
    }
    let name = s.bytes().take_while(|&b| b.is_ascii_uppercase() || b == b'_').count();
    let rest = &s[name..];
    let digits: usize = rest.chars().take_while(|&c| unicode::is_decimal(c)).map(char::len_utf8).sum();
    s[..name].ends_with('_') && digits > 0 && rest[digits..].starts_with(']')
}
