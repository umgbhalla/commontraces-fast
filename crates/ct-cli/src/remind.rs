//! One line when an agent starts, if there are finished sessions to share. An agent runs "ct hook --agent NAME" when it
//! starts. That has to be quick, says at most one line a day, and never an error. It is off until "ct remind on".

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use ct_core::json::{self, Map, Style, Value, dumps, loads};
use ct_core::{dict, unicode};
use regex::Regex;

use crate::auto;
use crate::config::{Choice, Config};
use crate::env::{Env, write_private};
use crate::folders::{absolute, folder_allowed};
use crate::listing::{Cache, Info, info, now};
use crate::out::{Done, line};
use crate::say;
use crate::sources::{age, agent_matches, discover};

/// A session that changed more recently than this may still be going.
pub const QUIET: f64 = 3600.0;
const DAY: f64 = 86400.0;
/// Older sessions aren't news.
const WINDOW: f64 = 14.0 * DAY;
/// Things the person asked for in it: fewer isn't worth a line.
const TURNS: usize = 3;
/// Days until the next line: one step further each time a line is ignored.
const WAIT: [f64; 4] = [1.0, 3.0, 7.0, 30.0];
/// In the hook: how long the whole look may take, and the largest file it starts to read.
const HERE: (Duration, u64) = (Duration::from_millis(300), 1 << 20);
/// After the hook has answered.
const AFTER: (Duration, u64) = (Duration::from_secs(20), 32 << 20);
const AGAIN: f64 = 15.0 * 60.0;
/// How long what is known about a session is kept.
const KEEP: f64 = 90.0 * DAY;

/// The agents that run something when they start.
const AGENTS: [(&str, &str); 3] = [("claude-code", "Claude Code"), ("codex", "Codex"), ("antigravity", "Antigravity")];

/// What was found in a session that was looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    /// It is in a folder that isn't shared from, and wasn't read.
    Elsewhere,
    /// It hasn't been read: it is too big to be read unasked, or reading it never ended.
    Unread,
    Worth(bool),
}

#[derive(Clone, Debug)]
struct Look {
    stamp: String,
    folder: Option<String>,
    found: Found,
}

/// What the reminder remembers.
#[derive(Clone, Debug, Default)]
pub struct State {
    /// When the next line may show, and when the last one did.
    pub next: f64,
    said: f64,
    /// How many lines went unanswered.
    ignored: i64,
    /// The sessions it has mentioned, and those that were uploaded, with when.
    told: BTreeMap<String, f64>,
    uploaded: BTreeMap<String, f64>,
    seen: BTreeMap<String, Look>,
    /// The sessions a hook had no time to read, with their sizes.
    cold: Vec<(String, u64)>,
    pub auto: auto::State,
}

pub(crate) fn times(v: &Value) -> BTreeMap<String, f64> {
    v.as_dict().into_iter().flatten().filter_map(|(k, t)| Some((k.clone(), t.as_f64()?))).collect()
}

pub(crate) fn times_json(all: &BTreeMap<String, f64>) -> Map {
    all.iter().map(|(k, t)| (k.clone(), Value::from(*t))).collect()
}

fn state_file(env: &Env) -> PathBuf {
    env.cache_dir().join("remind.json")
}

impl State {
    pub fn load(env: &Env) -> State {
        let v = std::fs::read_to_string(state_file(env)).ok().and_then(|t| loads(&t).ok()).unwrap_or(Value::Null);
        let n = |k: &str| v.at(k).as_f64().unwrap_or(0.0);
        let look = |v: &Value| Look {
            stamp: v.at("stamp").py_str(),
            folder: v.at("folder").as_str().map(str::to_owned),
            found: match v.at("ok") {
                Value::Bool(b) => Found::Worth(*b),
                _ if v.at("elsewhere").truthy() => Found::Elsewhere,
                _ => Found::Unread,
            },
        };
        let cold = v.at("cold").as_list().unwrap_or_default().iter();
        State {
            next: n("next"),
            said: n("said"),
            ignored: v.at("ignored").as_i64().unwrap_or(0).max(0),
            told: times(v.at("told")),
            uploaded: times(v.at("uploaded")),
            seen: v.at("seen").as_dict().into_iter().flatten().map(|(k, v)| (k.clone(), look(v))).collect(),
            cold: cold
                .filter_map(|c| {
                    let [p, n] = c.as_list()? else { return None };
                    Some((p.as_str()?.to_owned(), u64::try_from(n.as_i64()?).ok()?))
                })
                .collect(),
            auto: auto::State::read(v.at("auto")),
        }
    }

    pub fn save(&self, env: &Env) {
        let look = |l: &Look| {
            let mut d = dict! { "stamp" => l.stamp.as_str(), "folder" => l.folder.clone() };
            match l.found {
                Found::Elsewhere => d.insert("elsewhere".into(), true.into()),
                Found::Unread => d.insert("ok".into(), Value::Null),
                Found::Worth(b) => d.insert("ok".into(), b.into()),
            };
            Value::from(d)
        };
        let cold = |c: &(String, u64)| Value::from(vec![Value::from(c.0.as_str()), Value::from(c.1 as usize)]);
        let d = dict! {
            "next" => self.next, "said" => self.said, "ignored" => self.ignored, "told" => times_json(&self.told),
            "uploaded" => times_json(&self.uploaded),
            "seen" => self.seen.iter().map(|(k, l)| (k.clone(), look(l))).collect::<Map>(),
            "cold" => self.cold.iter().map(cold).collect::<Vec<Value>>(), "auto" => self.auto.write(),
        };
        let _ = env
            .make_cache_dir()
            .and_then(|_| write_private(&state_file(env), dumps(&d.into(), Style::ASCII).as_bytes()));
    }
}

/// So that two agents starting at the same moment don't both speak. None when another run holds it and wait is false.
/// It is let go when the file is closed.
pub(crate) fn lock(env: &Env, name: &str, wait: bool) -> Option<File> {
    let dir = env.make_cache_dir().ok()?;
    let f = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(name)).ok()?;
    if wait {
        f.lock().ok()?
    } else {
        f.try_lock().ok()?
    }
    Some(f)
}

/// Change what is remembered, as it is now: a hook may have run in the meantime.
pub(crate) fn change<T>(env: &Env, how: impl FnOnce(&mut State) -> T) -> Option<T> {
    let _lock = lock(env, "remind.lock", true)?;
    let mut st = State::load(env);
    let out = how(&mut st);
    st.save(env);
    Some(out)
}

/// After an upload: that session isn't brought up again, and the lines go back to at most one a day.
pub fn uploaded(env: &Env, source: &str) {
    let in_database = source.contains('#') && !Path::new(source).exists();
    let key = if in_database { source.to_owned() } else { absolute(env, source) };
    change(env, |st| {
        st.uploaded.insert(key, now());
        st.ignored = 0;
        if st.said > 0.0 {
            st.next = st.next.min(st.said + WAIT[0] * DAY);
        }
    });
}

/// Long enough to be worth a line, and small enough for the site to take.
fn fits(i: &Info) -> bool {
    let enough = i.seen.as_ref().is_some_and(|s| s.turns >= TURNS && s.cleaned_bytes.is_some_and(|n| n > 0));
    enough && !i.too_big()
}

/// Look at one session. Without open it isn't read, only noted as unread.
fn look(env: &Env, path: &str, choice: &Choice, open: bool, cache: &Cache) -> Look {
    let known = info(path, false, cache);
    let found = if !folder_allowed(env, known.folder.as_deref(), choice) {
        Found::Elsewhere
    } else if open {
        Found::Worth(fits(&info(path, true, cache)))
    } else {
        Found::Unread
    };
    Look { stamp: known.stamp, folder: known.folder, found }
}

#[must_use]
pub fn words(n: usize) -> String {
    let (what, them) =
        if n == 1 { ("1 finished session".into(), "it") } else { (format!("{n} finished sessions"), "them") };
    format!("ct: you have {what} to share. Run `ct` to see {them}, or `ct remind off` to stop these notes.")
}

/// What a look came to.
#[derive(Debug, Default, PartialEq, Eq)]
struct Outcome {
    /// What to show, or "".
    line: String,
    /// Some sessions are left to be read.
    cold: bool,
    /// Sessions are queued, and the uploader may start.
    go: bool,
}

fn look_round(env: &Env, now: f64) -> Outcome {
    let Some(_lock) = lock(env, "remind.lock", false) else { return Outcome::default() };
    let began = Instant::now();
    let mut st = State::load(env);
    let cfg = Config::load(env);
    let choice = Choice::load(env, &cfg);
    if now < st.next || choice.broken.is_some() {
        return Outcome::default();
    }
    let on = cfg.get("auto").truthy();
    let cache = Cache::load(env);
    let (mut worth, mut cold, mut live) = (vec![], vec![], HashSet::new());
    for s in discover(env, false, false).sessions {
        if s.modified < now - WINDOW {
            break; // newest first
        }
        live.insert(s.path.clone());
        let p = &s.path;
        if s.modified > now - QUIET || st.uploaded.contains_key(p) || (st.told.contains_key(p) && !on) {
            continue;
        }
        let known = info(p, false, &cache);
        let ok = if known.seen.is_some() {
            fits(&known) // a list has read it
        } else {
            let mine = st.seen.get(p);
            let again = mine.is_none_or(|m| {
                m.stamp != known.stamp
                    || (m.found == Found::Elsewhere && folder_allowed(env, m.folder.as_deref(), &choice))
            });
            if again {
                if s.size > HERE.1 || began.elapsed() > HERE.0 {
                    cold.push((p.clone(), s.size));
                    continue;
                }
                // Noted as unread first. If reading it never ends and the agent stops this hook, the note stays, and
                // it isn't tried at every start.
                st.seen.insert(p.clone(), look(env, p, &choice, false, &cache));
                st.save(env);
                st.seen.insert(p.clone(), look(env, p, &choice, true, &cache));
            }
            st.seen.get(p).is_some_and(|m| m.found == Found::Worth(true))
        };
        if ok && folder_allowed(env, known.folder.as_deref(), &choice) {
            worth.push(s.path);
        }
    }
    st.seen.retain(|p, _| live.contains(p));
    for old in [&mut st.told, &mut st.uploaded, &mut st.auto.tried] {
        old.retain(|_, t| now - *t <= KEEP);
    }
    let mut out = Outcome { cold: !cold.is_empty(), ..Outcome::default() };
    st.cold = cold;
    if on {
        // Nobody is asked: they are queued for the uploader, and the line says what it did.
        (out.line, out.go) = st.auto.queue(env, worth, now);
        if !out.cold {
            st.next = now + AGAIN;
        }
    } else if worth.is_empty() {
        if !out.cold {
            st.next = now + AGAIN; // nothing to say and nothing left to read
        }
    } else if !out.cold {
        // when more are about to be read it waits for them, and says it all in one line
        let n = usize::try_from(st.ignored).unwrap_or(0);
        st.told.extend(worth.iter().map(|p| (p.clone(), now)));
        (st.said, st.ignored, st.next) = (now, st.ignored + 1, now + WAIT[n.min(WAIT.len() - 1)] * DAY);
        out.line = words(worth.len());
    }
    st.save(env);
    out
}

/// The line as an agent's hook wants it: shown to the person, and kept out of what the model reads. Antigravity takes
/// JSON and nothing else, even to say nothing.
fn shaped(line: &str, agent: Option<&str>) -> String {
    let v = match agent {
        Some("antigravity") if line.is_empty() => Value::from(Map::new()),
        Some("antigravity") => {
            let said = dict! { "systemMessage" => "", "metadata" => dict! { "user_markdown" => line } };
            dict! { "injectSteps" => vec![Value::from(dict! { "systemMessage" => said })] }.into()
        }
        Some("claude-code" | "codex") if !line.is_empty() => dict! { "systemMessage" => line }.into(),
        _ => return line.to_owned(),
    };
    dumps(&v, Style::ASCII)
}

/// Start ct as a process of its own: it outlives this one and holds none of its output, so whoever waits for this one
/// isn't kept waiting.
pub(crate) fn spawn(args: &[&str]) -> bool {
    let Ok(me) = std::env::current_exe() else { return false };
    let mut c = Command::new(me);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    on_its_own(&mut c);
    c.spawn().is_ok()
}

/// In a group of its own, which isn't stopped with this one.
pub(crate) fn on_its_own(c: &mut Command) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(c, 0);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(c, 0x0000_0008 | 0x0000_0200);
}

/// This runs inside someone's agent: it says a line or nothing, never an error.
pub fn hook(env: &Env, agent: Option<&str>) -> u8 {
    std::panic::set_hook(Box::new(|_| {}));
    let found = std::panic::catch_unwind(|| look_round(env, now())).unwrap_or_default();
    let out = shaped(&found.line, agent);
    if found.go {
        spawn(&["auto", "run"]);
    }
    if found.cold {
        spawn(&["hook", "--later"]);
    }
    if !out.is_empty() {
        line(&out);
    }
    0
}

/// Read the sessions the hook had no time for, so that the next line can count them.
pub fn catch_up(env: &Env) -> u8 {
    let Some(_busy) = lock(env, "remind.busy", false) else { return 0 };
    std::thread::spawn(|| {
        std::thread::sleep(AFTER.0 * 3);
        std::process::exit(0); // whatever happens, it doesn't stay around
    });
    out_of_the_way();
    let choice = Choice::load(env, &Config::load(env));
    let cache = Cache::load(env);
    let began = Instant::now();
    for (p, size) in State::load(env).cold {
        if began.elapsed() > AFTER.0 {
            break;
        }
        let note = |open: bool| {
            let found = look(env, &p, &choice, open, &cache);
            change(env, |st| {
                st.seen.insert(p.clone(), found);
                st.cold.retain(|c| c.0 != p);
            });
        };
        note(false);
        if size <= AFTER.1 {
            note(true);
        }
    }
    0
}

/// Nobody waits for this process.
pub(crate) fn out_of_the_way() {
    #[cfg(unix)]
    let _ = rustix::process::nice(10);
}

// ---------------------------------------------------------------------------------------------------------------------
// Turning it on: ct's own entry in each agent's hooks. Nothing else in those files is touched.
// ---------------------------------------------------------------------------------------------------------------------

/// Quoted for a shell, if it has to be.
fn quoted(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c);
    if !s.is_empty() && s.chars().all(safe) { s.to_owned() } else { format!("'{}'", s.replace('\'', "'\"'\"'")) }
}

/// Where ct is. The one on PATH is named if it is this one: a link there still works after an update.
fn me(env: &Env) -> Done<String> {
    let me = std::env::current_exe().map_err(|e| format!("where ct is couldn't be found out ({e})"))?;
    let real = me.canonicalize().unwrap_or_else(|_| me.clone());
    let named = std::env::split_paths(env.var("PATH").unwrap_or_default())
        .map(|d| d.join(if cfg!(windows) { "ct.exe" } else { "ct" }))
        .find(|p| p.is_absolute() && p.canonicalize().is_ok_and(|p| p == real));
    Ok(named.unwrap_or(me).to_string_lossy().into_owned())
}

/// What the hook runs. The full path, since a hook doesn't always get a login shell's PATH. If ct is removed later, it
/// does nothing instead of failing.
fn command(env: &Env, agent: &str) -> Done<String> {
    let me = me(env)?;
    if cfg!(windows) {
        return Ok(format!("\"{me}\" hook --agent {agent}"));
    }
    let me = quoted(&me);
    Ok(format!("[ ! -e {me} ] || {me} hook --agent {agent}"))
}

/// Whether a command is ct's hook. The Python cli's says " remind --for ", and is never touched.
fn ours(command: &str) -> bool {
    static OURS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:^|[/\\\s'"])ct(?:\.exe)?['"]* hook --agent [a-z-]+"#).unwrap_or_else(|e| panic!("{e}"))
    });
    OURS.is_match(command)
}

fn ours_in(h: &Value) -> bool {
    h.at("command").as_str().is_some_and(ours)
}

/// The file an agent keeps its hooks in, and whether that agent is on this machine.
fn place(env: &Env, agent: &str) -> (PathBuf, bool) {
    let home = Path::new(&env.home);
    let dir = |var: &str, name: &str| env.var(var).map_or_else(|| home.join(name), PathBuf::from);
    match agent {
        "claude-code" => {
            let d = dir("CLAUDE_CONFIG_DIR", ".claude");
            (d.join("settings.json"), d.is_dir())
        }
        "codex" => {
            let d = dir("CODEX_HOME", ".codex");
            (d.join("hooks.json"), d.is_dir())
        }
        _ => {
            let g = home.join(".gemini"); // Antigravity kept Gemini's folder
            let there = ["config", "antigravity", "antigravity-cli"].iter().any(|x| g.join(x).is_dir());
            (g.join("config/hooks.json"), there)
        }
    }
}

const KEY: &str = "SessionStart";
const ODD: &str = "its hooks aren't laid out the way ct knows";

/// Claude Code and Codex keep the same: {"hooks": {"SessionStart": [group, ...]}}, each group {"matcher", "hooks":
/// [{"type", "command", "timeout"}]}.
fn groups(doc: &Map) -> Result<&[Value], &'static str> {
    match doc.get("hooks") {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Dict(h)) => match h.get(KEY) {
            None | Some(Value::Null) => Ok(&[]),
            Some(Value::List(g)) => Ok(g),
            Some(_) => Err(ODD),
        },
        Some(_) => Err(ODD),
    }
}

/// Put ct's hook into an agent's settings, or take it out when there is no command, and touch nothing else. Returns
/// whether anything changed, and whether hooks that came after it have moved up a place, which matters to Codex.
fn put(agent: &str, doc: &mut Map, command: Option<&str>) -> Result<(bool, bool), &'static str> {
    let hook = command.map(|c| dict! { "type" => "command", "command" => c, "timeout" => 5_i64 });
    if agent == "antigravity" {
        let Some(hook) = hook else { return Ok((doc.shift_remove("ct").is_some(), false)) };
        let new = Value::from(dict! { KEY => vec![Value::from(hook)] });
        if doc.get("ct") == Some(&new) {
            return Ok((false, false));
        }
        doc.insert("ct".into(), new);
        return Ok((true, false));
    }
    let mut all = groups(doc)?.to_vec();
    let hooks_of = |g: &mut Value| match g.as_dict_mut().and_then(|g| g.get_mut("hooks")) {
        Some(Value::List(h)) => Some(std::mem::take(h)),
        _ => None,
    };
    let (mut changed, mut moved, mut there) = (false, false, false);
    let mut i = 0;
    while i < all.len() {
        let Some(mut hooks) = hooks_of(&mut all[i]) else {
            i += 1;
            continue;
        };
        let before = hooks.len();
        if let Some(c) = command {
            // there already: it keeps its place, and is pointed at this ct
            for h in hooks.iter_mut().filter(|h| ours_in(h)) {
                there = true;
                if !h.at("command").is(c)
                    && let Some(h) = h.as_dict_mut()
                {
                    h.insert("command".into(), c.into());
                    changed = true;
                }
            }
        } else {
            hooks.retain(|h| !ours_in(h));
        }
        let (took, empty) = (hooks.len() < before, hooks.is_empty());
        if let Some(g) = all[i].as_dict_mut() {
            g.insert("hooks".into(), hooks.into());
        }
        changed |= took;
        if took && empty {
            moved |= i + 1 < all.len();
            all.remove(i);
        } else {
            i += 1;
        }
    }
    if let Some(hook) = hook.filter(|_| !there) {
        // At the end. Codex remembers which hooks are trusted by their position, so a new one mustn't move the others.
        all.push(dict! { "matcher" => "startup", "hooks" => vec![Value::from(hook)] }.into());
        changed = true;
    }
    if !changed {
        return Ok((false, false));
    }
    if !doc.get("hooks").is_some_and(|h| h.as_dict().is_some()) {
        doc.insert("hooks".into(), Map::new().into());
    }
    if let Some(hooks) = doc.get_mut("hooks").and_then(Value::as_dict_mut) {
        if all.is_empty() {
            hooks.shift_remove(KEY); // no empty shells are left behind
        } else {
            hooks.insert(KEY.into(), all.into());
        }
        if hooks.is_empty() {
            doc.shift_remove("hooks");
        }
    }
    Ok((true, moved))
}

fn is_on(agent: &str, doc: &Map) -> bool {
    if agent == "antigravity" {
        return doc.get("ct").is_some_and(|v| v.as_dict().is_some());
    }
    let one = |g: &Value| g.at("hooks").as_list().is_some_and(|h| h.iter().any(ours_in));
    groups(doc).is_ok_and(|all| all.iter().any(one))
}

/// Codex also takes hooks in config.toml, and complains when it finds them in both files. Whether config.toml has any,
/// and whether ct's is among them. It is only read.
fn in_toml(hooks: &Path) -> (bool, bool) {
    static ANY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^[ \t]*\[\[?[ \t]*hooks[ \t]*[.\]]").unwrap_or_else(|e| panic!("{e}")));
    let Ok(text) = std::fs::read_to_string(hooks.with_file_name("config.toml")) else { return (false, false) };
    (ANY.is_match(&text), text.lines().any(|l| ours(l) && l.contains(" hook --agent codex")))
}

/// An agent's settings: None when there are none yet.
fn settings(path: &Path) -> Result<Option<Map>, String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
        Ok(t) => match loads(&t) {
            Ok(Value::Dict(d)) => Ok(Some(d)),
            Ok(_) => Err("it isn't a JSON object".into()),
            Err(e) => Err(e.to_string()),
        },
    }
}

fn keep(path: &Path, doc: &Map) -> Result<(), String> {
    let text = dumps(&Value::Dict(doc.clone()), Style::PLAIN.indented(2)) + "\n";
    if json::utf8_or_question_marks(&text) != text {
        return Err("it has text in it that can't be written back".into());
    }
    write_private(path, text.as_bytes()).map_err(|e| e.to_string())
}

/// The agents whose hook ct's is.
#[must_use]
pub fn agents_on(env: &Env) -> Vec<&'static str> {
    let on = |agent: &str| {
        let (path, here) = place(env, agent);
        here && (settings(&path).ok().flatten().is_some_and(|d| is_on(agent, &d))
            || (agent == "codex" && in_toml(&path).1))
    };
    AGENTS.iter().map(|a| a.0).filter(|a| on(a)).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    On,
    Off,
    Status,
}

/// ct remind on, off and status. tail is the closing paragraph, which ct auto has its own for.
pub fn setup(env: &Env, action: Action, names: &[String], tail: bool) -> Done<u8> {
    let mut want: Vec<(&str, &str)> = vec![];
    for n in names {
        let agy = |a: &str| a == "antigravity" && unicode::strip(n).eq_ignore_ascii_case("agy");
        let hit: Vec<_> = AGENTS.into_iter().filter(|a| agent_matches(a.0, n) || agy(a.0)).collect();
        if hit.is_empty() {
            let all = AGENTS.map(|a| a.0).join(", ");
            return Err(format!("There's no reminder for {n}. It works in: {all}.").into());
        }
        want.extend(hit.into_iter().filter(|a| !want.contains(a)).collect::<Vec<_>>());
    }
    let named = !want.is_empty();
    let mut did = 0;
    for (agent, name) in if named { want } else { AGENTS.to_vec() } {
        let (path, here) = place(env, agent);
        if !here {
            if named || action == Action::Status {
                say!("{name}: not on this machine");
            }
            continue;
        }
        let shown = env.short(&path.to_string_lossy()).into_owned();
        let doc = match settings(&path) {
            Ok(d) => d,
            Err(why) => {
                say!("{name}: left alone, because {shown} couldn't be read ({why})");
                continue;
            }
        };
        let (toml, ours_there) = if agent == "codex" { in_toml(&path) } else { (false, false) };
        let on = doc.as_ref().is_some_and(|d| is_on(agent, d));
        if action == Action::Status {
            let is = if on {
                "on"
            } else if ours_there {
                "on (in config.toml)"
            } else {
                "off"
            };
            say!("{name}: {is}");
            did += 1;
            continue;
        }
        let turning_on = action == Action::On;
        if ours_there && !on {
            let (what, then) = if turning_on {
                ("already on", ".")
            } else {
                ("left alone", ": take the lines with `ct hook` out there.")
            };
            say!("{name}: {what}. The hook is in config.toml, which ct doesn't edit{then}");
            did += 1;
            continue;
        }
        let run = if turning_on { Some(command(env, agent)?) } else { None };
        if let Some(run) = run.as_ref().filter(|_| doc.is_none() && toml) {
            // a hooks.json next to hooks in config.toml makes Codex warn at every start
            let run = dumps(&run.as_str().into(), Style::ASCII);
            say!(
                "{name}: your hooks are in config.toml, which ct doesn't edit. Add this there to turn it on:\n\n\
                 [[hooks.SessionStart]]\nmatcher = \"startup\"\n\n[[hooks.SessionStart.hooks]]\ntype = \"command\"\n\
                 command = {run}\ntimeout = 5\n"
            );
            continue;
        }
        let made = doc.is_none();
        let mut doc = doc.unwrap_or_default();
        let done = put(agent, &mut doc, run.as_deref()).map_err(str::to_owned).and_then(|(changed, moved)| {
            if changed && !turning_on && doc.is_empty() && agent != "claude-code" {
                std::fs::remove_file(&path).map_err(|e| e.to_string())?; // it held nothing but ct's hook
            } else if changed {
                keep(&path, &doc)?;
            }
            Ok((changed, moved))
        });
        let (changed, moved) = match done {
            Ok(d) => d,
            Err(why) => {
                say!("{name}: left alone, because {shown} couldn't be changed ({why})");
                continue;
            }
        };
        did += 1;
        let codex = agent == "codex";
        if turning_on {
            let trust = ". Codex will ask you once to trust the new hook, the next time it starts.";
            let new = if made { ", a new file" } else { "" };
            let is = if changed { "on" } else { "already on" };
            say!("{name}: {is} ({shown}{new}){}", if codex && changed { trust } else { "" });
        } else {
            let trust = ". Codex may ask you again to trust the hooks that came after it.";
            let is = if changed { "off" } else { "already off" };
            say!("{name}: {is}{}", if codex && moved { trust } else { "" });
        }
    }
    if action == Action::Status {
        let (st, now) = (State::load(env), now());
        if st.said > 0.0 {
            let ago = match age(now, st.said).as_str() {
                "now" => "just now".to_owned(),
                ago => format!("{ago} ago"),
            };
            let wait = st.next - now;
            let when = if wait > 60.0 { format!("in {}", age(now, now - wait)) } else { "at any time".into() };
            say!("The last line was {ago}. The next one can come {when}, if there's something new to share.");
        }
        say!("There's no reminder for opencode or pi yet.");
        return Ok(0);
    }
    if did == 0 {
        say!("Nothing was changed.");
        return Ok(1);
    }
    if action == Action::On && tail {
        say!(
            "\nFrom now on, when you start a session you may see one line saying that finished sessions look safe to \
             share. It shows at most once a day, and less often when you don't act on it. Nothing is uploaded until you \
             do that yourself. `ct remind off` takes it out again."
        );
    }
    Ok(0)
}
