//! "ct mcp" speaks the Model Context Protocol over stdio, so that an agent can find, clean, review and upload sessions
//! for its user. Only the protocol is on stdout.

use std::io::{BufRead, Write};

use ct_core::dict;
use ct_core::json::{Map, Style, Value, dumps, loads, str_repr};
use ct_core::trace::DRAFT_DAYS;

use crate::args::Narrow;
use crate::config::{Choice, Config};
use crate::env::Env;
use crate::folders::{folder_allowed, folder_arg};
use crate::guard::safely;
use crate::listing::{Want, by_folder, sessions};
use crate::out::{Progress, Stop};
use crate::prepare::prepare;
use crate::upload::{How, upload_one, uploaded};
use crate::{VERSION, site};

const TOOLS: &str = include_str!("mcp_tools.json");

const ABOUT: &str = "Helps the user share their coding-agent sessions on commontraces, a public dataset. The workflow: \
    show the user where their sessions are (list_sessions with by_folder) and which ones you'd share, ask if that's what \
    they want, and wait for their answer. Then prepare each session they agreed to (prepare_session runs the rules and \
    the privacy model on this machine), read each prepared file, and upload it as a private draft if nothing private is \
    left in it. Never publish without the user's explicit go-ahead.";

/// Why a call gave nothing.
enum Not {
    /// No such tool, or an argument it can't do without isn't there.
    Asked(String),
    Did(Stop),
}

impl<T: Into<Stop>> From<T> for Not {
    fn from(why: T) -> Not {
        Not::Did(why.into())
    }
}

/// What was asked of a tool.
struct Args<'a>(&'a Value);

impl Args<'_> {
    fn on(&self, key: &str) -> bool {
        self.0.at(key).truthy()
    }

    fn text(&self, key: &str) -> Option<String> {
        Some(self.0.at(key)).filter(|v| v.truthy()).map(Value::py_str)
    }

    fn must(&self, key: &str) -> Result<String, Not> {
        let v = self.0.as_dict().and_then(|d| d.get(key));
        v.map(Value::py_str).ok_or_else(|| Not::Asked(str_repr(key)))
    }

    fn list(&self, key: &str) -> Vec<String> {
        self.0.at(key).as_list().unwrap_or_default().iter().map(Value::py_str).collect()
    }

    fn limit(&self, usual: usize) -> Result<usize, Not> {
        let v = self.0.at("limit");
        if !v.truthy() {
            return Ok(usual);
        }
        let n = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).or_else(|| v.as_str()?.trim().parse().ok());
        Ok(usize::try_from(n.ok_or("limit isn't a number")?).unwrap_or(0))
    }
}

fn shown(v: impl Into<Value>) -> String {
    dumps(&v.into(), Style::ASCII.indented(1))
}

fn list(env: &Env, a: &Args) -> Result<String, Not> {
    let narrow = Narrow {
        folder: a.text("folder").into_iter().collect(),
        since: a.text("since"),
        until: a.text("until"),
        agent: a.text("agent").into_iter().collect(),
    };
    let mut want = Want::of(env, &narrow)?;
    (want.include_sub, want.all_folders, want.measured) = (a.on("include_subagents"), a.on("all_folders"), true);
    let mut quiet = Progress::new(false);
    if a.on("by_folder") {
        return Ok(shown(by_folder(&sessions(env, &want, &mut quiet), a.limit(40)?)));
    }
    want.limit = Some(a.limit(if want.narrows() { 100 } else { 20 })?);
    let rows: Vec<Value> = sessions(env, &want, &mut quiet).iter().map(|r| r.json().into()).collect();
    if rows.is_empty() {
        return Ok("No sessions found (check the folders tool for include/exclude).".into());
    }
    Ok(shown(rows))
}

fn folders(env: &Env, a: &Args) -> Result<String, Not> {
    let mut cfg = Config::load(env);
    let gone: Vec<String> = a.list("remove").iter().map(|f| folder_arg(env, f)).collect();
    if ["include", "exclude", "remove"].iter().any(|k| a.on(k)) {
        for key in ["include", "exclude"] {
            let mut have = cfg.strings(key);
            for f in a.list(key).iter().map(|f| folder_arg(env, f)) {
                if !have.contains(&f) {
                    have.push(f);
                }
            }
            have.retain(|f| !gone.contains(f));
            cfg.set(key, have);
        }
        cfg.save(env)?;
    }
    let choice = Choice::load(env, &cfg);
    if let Some(why) = choice.broken {
        return Err(format!("{why}, so which folders are excluded isn't known").into());
    }
    let mut out = dict! { "include" => choice.include.clone(), "exclude" => choice.exclude.clone() };
    let kept: Vec<String> =
        gone.into_iter().filter(|f| choice.include.contains(f) || choice.exclude.contains(f)).collect();
    if !kept.is_empty() {
        out.insert("set_in_commontraces_and_changed_there".into(), kept.into());
    }
    Ok(dumps(&out.into(), Style::ASCII))
}

fn prepared(env: &Env, a: &Args) -> Result<String, Not> {
    let use_model = if let Value::Bool(b) = a.0.at("use_model") { Some(*b) } else { None };
    let p = prepare(env, &a.must("session")?, use_model, true, None, true, &mut |_| {})?;
    let choice = Choice::load(env, &Config::load(env));
    let mut d = p.json(); // the original values stay out of an agent's context
    d.insert("folder_allowed".into(), folder_allowed(env, p.folder.as_deref(), &choice).into());
    d.insert(
        "next".into(),
        "Read the whole file at path, and fix anything private the rules missed by editing the file. If the user has \
         agreed to publish this session, call upload_draft and then publish_draft. If they haven't, tell them what you \
         found and ask first."
            .into(),
    );
    Ok(shown(d))
}

fn send(env: &Env, a: &Args, site: String, token: String) -> Result<String, Not> {
    let path = a.must("path")?;
    if !path.ends_with(".cleaned.jsonl") {
        return Ok("Upload the .cleaned.jsonl file that prepare_session wrote, after reading it.".into());
    }
    let said = a.text("outcome");
    let outcome = ["worked", "partly", "failed"].into_iter().find(|o| Some(*o) == said.as_deref()).unwrap_or("unsure");
    let how = How {
        site,
        token,
        title: Some(a.must("title")?),
        notes: a.text("notes").unwrap_or_default(),
        outcome,
        yes: true,
        force: a.on("force"),
        images: true,
        anonymous: a.on("anonymous"),
        ..How::default()
    };
    let r = upload_one(env, &path, &how, &mut |_| {}, &mut |_| {})?;
    let of = |k: &str| r.get(k).map(Value::py_str).unwrap_or_default();
    if !uploaded(&r) {
        let why = of("stopped").replace("use --force to upload anyway", "call again with force to upload anyway");
        return Ok(format!("Not uploaded: {why}"));
    }
    let anon = if how.anonymous { " It's set to be published anonymously." } else { "" };
    Ok(format!(
        "Saved as private draft {}. Publish it with publish_draft if the user agreed to that. If not, they can read it and \
         publish it at {}. A draft that isn't published is deleted after {DRAFT_DAYS} days.{anon}",
        of("id"),
        of("review_url")
    ))
}

fn call(env: &Env, name: &str, a: &Args) -> Result<String, Not> {
    match name {
        "list_sessions" => return list(env, a),
        "folders" => return folders(env, a),
        "prepare_session" => return prepared(env, a),
        "login" | "account" | "upload_draft" | "publish_draft" => {}
        _ => return Err(Not::Asked(str_repr(name))),
    }
    let site = site::site_of(env, None);
    let token = site::token_of(env, &site, None)?;
    if name == "login" {
        if token.is_some() {
            return Ok("This machine is already logged in. Use the account tool to see as whom.".into());
        }
        let d = site::start_login(env, &site)?;
        return Ok(format!(
            "Ask the user to open {} in any browser and approve the code {}. It lasts 15 minutes. Once they have, call \
             the account tool: the login completes by itself.",
            d.url, d.code
        ));
    }
    let Some(token) = token else {
        return Ok(match site::pending(env, &site).filter(|_| name == "account") {
            Some((url, code)) => format!("Not logged in yet: waiting for the user to approve {code} at {url}"),
            None if name == "account" => "Not logged in. Use the login tool.".into(),
            None => "Not logged in. Use the login tool first.".into(),
        });
    };
    match name {
        "account" => {
            let me = site::get(&site, "/api/me", &token)?;
            let mut me = me.as_dict().cloned().unwrap_or_default();
            me.insert("site".into(), site.into());
            Ok(shown(me))
        }
        "upload_draft" => send(env, a, site, token),
        _ => {
            let said = a.must("id")?;
            let id = site::trace_id(&said).ok_or("publish_draft takes a draft's id, or its link")?;
            let (url, anonymous) = site::publish(&site, &token, &id, a.on("anonymous"))?;
            Ok(if anonymous {
                format!(
                    "Published anonymously: {url}. It's no longer tied to the user's account, so they can't delete it."
                )
            } else {
                format!("Published: {url}")
            })
        }
    }
}

fn refused(id: &Value, code: i64, message: &str) -> Map {
    dict! { "jsonrpc" => "2.0", "id" => id.clone(), "error" => dict! { "code" => code, "message" => message } }
}

/// The answer to one line, if it wants one.
fn answer(env: &Env, line: &str) -> Option<Map> {
    let Ok(ask) = loads(line) else { return Some(refused(&Value::Null, -32700, "parse error")) };
    if ask.as_dict().is_none() {
        return Some(refused(&Value::Null, -32600, "not a request"));
    }
    let id = ask.at("id");
    if *id == Value::Null {
        return None; // a notification
    }
    let params = ask.at("params");
    let method = ask.at("method").py_str();
    let said = match method.as_str() {
        "initialize" => {
            let version = params.at("protocolVersion").as_str().unwrap_or("2025-06-18");
            dict! {
                "protocolVersion" => version, "capabilities" => dict! { "tools" => Map::new() },
                "serverInfo" => dict! { "name" => "ct", "version" => VERSION }, "instructions" => ABOUT,
            }
        }
        "tools/list" => dict! { "tools" => loads(TOOLS).unwrap_or(Value::Null) },
        "tools/call" => {
            let text = |t: String| vec![Value::from(dict! { "type" => "text", "text" => t })];
            let name = params.at("name").as_str().unwrap_or("");
            let did = safely(|| call(env, name, &Args(params.at("arguments"))));
            match did.unwrap_or_else(|bug| Err(Not::Did(bug.into()))) {
                Ok(t) => dict! { "content" => text(t) },
                Err(Not::Did(why)) => dict! { "content" => text(format!("Error: {why}")), "isError" => true },
                Err(Not::Asked(what)) => {
                    return Some(refused(id, -32602, &format!("unknown tool or missing argument {what}")));
                }
            }
        }
        "ping" => Map::new(),
        _ => return Some(refused(id, -32601, &format!("no method {method}"))),
    };
    Some(dict! { "jsonrpc" => "2.0", "id" => id.clone(), "result" => said })
}

pub fn serve(env: &Env) -> u8 {
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().split(b'\n').map_while(Result::ok) {
        let line = String::from_utf8_lossy(&line);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(a) = answer(env, &line) {
            let text = dumps(&a.into(), Style::ASCII) + "\n";
            if out.write_all(text.as_bytes()).and_then(|()| out.flush()).is_err() {
                break;
            }
        }
    }
    0
}
