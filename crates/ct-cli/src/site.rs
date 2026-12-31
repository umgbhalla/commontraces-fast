//! Talking to the site: logging this machine in, and sending, publishing and deleting traces.

use std::io::IsTerminal;
use std::time::{Duration, Instant};

use ct_core::json::{Map, Style, Value, dumps, loads, utf8_or_question_marks};
use ct_core::{convert, dict, trace};

use crate::config::{Config, DEFAULT_SITE};
use crate::env::Env;
use crate::listing::now;
use crate::out::{Done, Stop};
use crate::say;

/// Until when an answer is waited for. A file on its way has longer.
const SENDING: Duration = Duration::from_secs(3600);
/// The most that is read of an answer.
const MOST: u64 = 32 << 20;

fn agent(url: &str, wait: Duration) -> ureq::Agent {
    // a site on this machine isn't asked through a proxy
    let host = url.split_once("://").map_or(url, |u| u.1);
    let here = ["127.0.0.1", "localhost", "[::1]"]
        .iter()
        .any(|h| host.strip_prefix(h).is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/'])));
    ureq::Agent::config_builder()
        .proxy(if here { None } else { ureq::Proxy::try_from_env() })
        .timeout_connect(Some(wait.min(Duration::from_secs(60))))
        .timeout_send_body(Some(SENDING))
        .timeout_recv_response(Some(wait))
        .timeout_recv_body(Some(wait))
        .http_status_as_error(false)
        .user_agent(concat!("ct/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// The site couldn't be asked, or didn't answer.
fn unheard(site: &str, e: &ureq::Error) -> Stop {
    let message = match e {
        ureq::Error::Timeout(ureq::Timeout::RecvResponse | ureq::Timeout::RecvBody) | ureq::Error::Protocol(_) => {
            format!("{site} didn't answer: {e}")
        }
        _ => format!("couldn't reach {site}: {e}"),
    };
    Stop::Site { status: 0, message }
}

/// Ask the site. What it refuses comes back in its own words.
fn call(site: &str, get: bool, path: &str, body: Option<Map>, token: Option<&str>, wait: u64) -> Done<Value> {
    let url = format!("{site}{path}");
    let agent = agent(&url, Duration::from_secs(wait));
    let bearer = token.map(|t| format!("Bearer {t}"));
    let said = if get {
        let mut ask = agent.get(&url).header("Accept", "application/json");
        if let Some(b) = &bearer {
            ask = ask.header("Authorization", b);
        }
        ask.call()
    } else {
        let mut ask = agent.post(&url).header("Accept", "application/json").header("Content-Type", "application/json");
        if let Some(b) = &bearer {
            ask = ask.header("Authorization", b);
        }
        ask.send(dumps(&body.unwrap_or_default().into(), Style::ASCII).as_bytes())
    };
    let mut said = said.map_err(|e| unheard(site, &e))?;
    let (status, good) = (said.status(), said.status().is_success());
    let text = said.body_mut().with_config().limit(MOST).read_to_string();
    let answer = text.as_deref().ok().map(|t| if t.is_empty() { "{}" } else { t }).and_then(|t| loads(t).ok());
    match answer {
        Some(v @ Value::Dict(_)) if good => Ok(v),
        _ if good => {
            let why = text.err().map_or("what it said isn't JSON".to_owned(), |e| e.to_string());
            Err(Stop::Site { status: 0, message: format!("{site} didn't answer: {why}") })
        }
        answer => {
            let why = answer.as_ref().map(|a| a.at("error")).filter(|e| e.truthy()).map(Value::py_str);
            let message = why.unwrap_or_else(|| status.canonical_reason().unwrap_or("the site refused").to_owned());
            Err(Stop::Site { status: status.as_u16(), message })
        }
    }
}

/// Ask the site for something.
pub fn get(site: &str, path: &str, token: &str) -> Done<Value> {
    call(site, true, path, None, Some(token), 60)
}

/// ct's settings, with the Python cli's login copied into them if ct has none.
#[must_use]
pub fn config(env: &Env) -> Config {
    let mut cfg = Config::load(env);
    cfg.adopt_login(env);
    cfg
}

/// The site to use. A login that was started and isn't approved yet names it, so the command after
/// "login --json --site ..." finishes that login without --site.
#[must_use]
pub fn site_of(env: &Env, said: Option<&str>) -> String {
    let cfg = config(env);
    let given = said.filter(|s| !s.is_empty()).or_else(|| env.var("COMMONTRACES_SITE"));
    let known = [cfg.get("pending").at("site"), cfg.get("site")];
    let known = known.into_iter().filter_map(Value::as_str).find(|s| !s.is_empty());
    given.or(known).unwrap_or(DEFAULT_SITE).trim_end_matches('/').to_owned()
}

/// This machine's login for a site, or the one it was told to use.
pub fn token_of(env: &Env, site: &str, said: Option<&str>) -> Done<Option<String>> {
    if let Some(t) = said.filter(|s| !s.is_empty()).or_else(|| env.var("COMMONTRACES_TOKEN")) {
        return Ok(Some(t.to_owned()));
    }
    let cfg = config(env);
    let for_site = cfg.get("site").as_str().unwrap_or(DEFAULT_SITE).trim_end_matches('/');
    match cfg.token() {
        Some(t) if for_site == site => Ok(Some(t.to_owned())),
        _ => finish_login(env, site),
    }
}

fn words(v: &Value, key: &str) -> Done<String> {
    let odd = || Stop::Site { status: 0, message: format!("the site's answer has no {key}") };
    v.at(key).as_str().map(str::to_owned).ok_or_else(odd)
}

/// A login that has been started.
pub struct Started {
    pub url: String,
    pub code: String,
    pub expires: i64,
    every: f64,
}

/// Ask the site for a login code. It is kept, so that a later command can finish the login once it is approved.
pub fn start_login(env: &Env, site: &str) -> Done<Started> {
    #[cfg(unix)]
    let host = rustix::system::uname().nodename().to_string_lossy().into_owned();
    #[cfg(not(unix))]
    let host = env.var("COMPUTERNAME").unwrap_or_default().to_owned();
    let host: String = host.chars().filter(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '-')).take(40).collect();
    let host = if host.is_empty() { "this computer" } else { &host };
    let mut cfg = Config::load(env);
    if let Some(why) = cfg.broken {
        return Err(format!("{why}, so a login couldn't be kept.").into());
    }
    let d = call(site, false, "/api/device", Some(dict! { "label" => format!("ct on {host}") }), None, 60)?;
    let (url, code) = (format!("{site}{}", words(&d, "verification_path_complete")?), words(&d, "user_code")?);
    let expires = d.at("expires_in").as_i64().unwrap_or(900);
    cfg.set(
        "pending",
        dict! {
            "site" => site, "device_code" => words(&d, "device_code")?, "expires" => now() + expires as f64,
            "url" => url.as_str(), "user_code" => code.as_str(),
        },
    );
    cfg.save(env)?;
    Ok(Started { url, code, expires, every: d.at("interval").as_f64().unwrap_or(2.0) })
}

/// The login that was started for a site and waits to be approved: its link and its code.
#[must_use]
pub fn pending(env: &Env, site: &str) -> Option<(String, String)> {
    let cfg = Config::load(env);
    let p = cfg.get("pending");
    p.at("site").is(site).then(|| (p.at("url").py_str(), p.at("user_code").py_str()))
}

/// If a login was started here and has been approved since, keep its token.
fn finish_login(env: &Env, site: &str) -> Done<Option<String>> {
    let mut cfg = Config::load(env);
    let p = cfg.get("pending").clone();
    if !p.at("site").is(site) {
        return Ok(None);
    }
    let mut got = None;
    if now() < p.at("expires").as_f64().unwrap_or(0.0) {
        let ask = dict! { "device_code" => p.at("device_code").clone() };
        match call(site, false, "/api/device/token", Some(ask), None, 15) {
            Ok(v) => got = Some((words(&v, "token")?, v.at("name").clone())),
            Err(Stop::Site { status: 403 | 410, .. }) => {}
            // still waiting, or the site can't be reached right now
            Err(_) => return Ok(None),
        }
    }
    cfg.remove("pending");
    let token = got.map(|(token, name)| {
        cfg.set("site", site);
        cfg.set("token", token.as_str());
        cfg.set("name", name);
        cfg.remove("logged_out");
        token
    });
    cfg.save(env)?;
    Ok(token)
}

fn open_browser(env: &Env, url: &str) {
    if env.var("SSH_CONNECTION").is_some() || env.var("SSH_TTY").is_some() {
        return;
    }
    let (with, args): (_, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else if env.var("DISPLAY").is_some() || env.var("WAYLAND_DISPLAY").is_some() {
        ("xdg-open", &[])
    } else {
        return;
    };
    let quiet = std::process::Stdio::null;
    let _ = std::process::Command::new(with).args(args).arg(url).stdin(quiet()).stdout(quiet()).stderr(quiet()).spawn();
}

/// Log in with the person at the keyboard. Returns the token.
pub fn login(env: &Env, site: &str) -> Done<String> {
    let d = start_login(env, site)?;
    say!("To log in, open this link on any device and approve the code {}:", d.code);
    say!("\n  {}\n", d.url);
    open_browser(env, &d.url);
    say!("Waiting for you to approve it... (Ctrl-C to stop)");
    let long = Duration::from_secs(u64::try_from(d.expires).unwrap_or(900));
    let began = Instant::now();
    while began.elapsed() < long {
        std::thread::sleep(Duration::from_secs_f64(d.every.clamp(0.2, 60.0)));
        if let Some(token) = finish_login(env, site)? {
            say!("Logged in to {site} as {}.", Config::load(env).get("name").py_str());
            return Ok(token);
        }
        if pending(env, site).is_none() {
            let message = "the login was cancelled on the site, or the code expired".into();
            return Err(Stop::Site { status: 403, message });
        }
    }
    Err(Stop::Site { status: 410, message: "the code expired; run `ct login` again".into() })
}

/// A login to send with. At the keyboard one is made if there is none. ask is false for a script or an agent.
pub fn need_token(env: &Env, site: &str, said: Option<&str>, ask: bool) -> Done<String> {
    if let Some(t) = token_of(env, site, said)? {
        return Ok(t);
    }
    if !ask {
        return Err("not logged in; run `ct login`".into());
    }
    if !std::io::stdin().is_terminal() {
        return Err("Not logged in. Run `ct login` first.".into());
    }
    say!("You're not logged in yet.");
    login(env, site)
}

/// The id in what someone typed: a trace's id, or its link. Ids are ten letters and digits. Traces from before that
/// had a number, which still works.
#[must_use]
pub fn trace_id(said: &str) -> Option<Value> {
    let s = ct_core::unicode::strip(said);
    let s = s.rfind("/item/").map_or(s, |i| &s[i + 6..]);
    let s = s.split(['?', '#']).next().unwrap_or(s);
    let s = s.strip_suffix('/').unwrap_or(s);
    let s = s.strip_suffix(".jsonl").unwrap_or(s);
    if s.is_empty() || s.len() > 40 || !s.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let number = s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<i64>().ok()).flatten();
    Some(number.map_or_else(|| s.into(), Value::Int))
}

/// What a draft is saved with.
pub struct Draft<'a> {
    pub content: &'a str,
    pub title: &'a str,
    pub notes: &'a str,
    pub outcome: &'a str,
    /// It is to be published without the account on it.
    pub anonymous: bool,
    /// Nobody chose this session: ct auto did.
    pub auto: bool,
}

/// Before the second try of an upload, and before the third.
const WAITS: [u64; 2] = [3, 10];

/// Save a private draft. Where the site has a bucket the file goes straight there. When the site or the bucket can't
/// be reached or fails, it is tried twice more from the start. What the site refuses isn't tried again. Returns the
/// draft's id and the link to it.
pub fn save_draft(site: &str, token: &str, d: &Draft) -> Done<(Value, String)> {
    let content = utf8_or_question_marks(d.content);
    let mut meta = dict! { "title" => d.title, "notes" => d.notes, "outcome" => d.outcome, "kind" => "trace" };
    let mut ask = dict! { "bytes" => content.len() };
    if d.auto {
        meta.insert("auto".into(), true.into());
        ask.insert("auto".into(), true.into());
    }
    if d.anonymous {
        meta.insert("anonymous".into(), true.into());
    }
    // so the site can say "already here" before the file is sent
    if let Ok(s) = convert::detect_and_convert(&content, true)
        && let Ok(sha) = trace::msgs_sha(&s.msgs)
    {
        ask.insert("sha".into(), sha.into());
    }
    let mut asked = false; // an earlier try got as far as asking the site to save it
    let mut waits = WAITS.iter();
    loop {
        let mut saving = false;
        let mut once = || {
            let up = match call(site, false, "/api/upload", Some(ask.clone()), Some(token), 60) {
                Err(Stop::Site { status: 404, .. }) => None,
                up => Some(up?),
            };
            let mut all = meta.clone();
            match &up {
                Some(up) => {
                    send_file(up, content.as_bytes())?;
                    all.insert("key".into(), up.at("key").clone());
                }
                None => drop(all.insert("content".into(), (*content).into())),
            }
            saving = true;
            let res = call(site, false, "/api/draft", Some(all), Some(token), 300)?;
            Ok((res.at("id").clone(), format!("{site}{}", words(&res, "review_url")?)))
        };
        let (status, message) = match once() {
            Err(Stop::Site { status, message }) => (status, message),
            done => return done,
        };
        // The site had saved it and only its answer was lost: the next try hears that it's there.
        if asked
            && status == 409
            && message.contains("already uploaded this one: ")
            && let Some(id) = message.rsplit_once("/item/").and_then(|m| trace_id(m.1))
        {
            let url = format!("{site}/item/{}", id.py_str());
            return Ok((id, url));
        }
        let Some(wait) = waits.next().filter(|_| status == 0 || status >= 500) else {
            return Err(Stop::Site { status, message });
        };
        asked |= saving;
        eprintln!("The upload didn't go through ({message}). Trying again in {wait} seconds.");
        std::thread::sleep(Duration::from_secs(*wait));
    }
}

/// Send the file to the address in the bucket that the site gave for it. The login isn't sent there.
fn send_file(up: &Value, data: &[u8]) -> Done<()> {
    let failed = |why: String| Stop::Site { status: 0, message: format!("the upload to storage failed: {why}") };
    let url = words(up, "url")?;
    let mut put = agent(&url, Duration::from_secs(300)).put(&url);
    for (k, v) in up.at("headers").as_dict().into_iter().flatten() {
        put = put.header(k.as_str(), v.py_str());
    }
    let said = put.send(data).map_err(|e| failed(e.to_string()))?;
    if said.status().is_success() { Ok(()) } else { Err(failed(said.status().to_string())) }
}

/// Make a draft public. Returns its link, and whether it went up without the account on it: that is so when it was
/// uploaded to be, too.
pub fn publish(site: &str, token: &str, id: &Value, anonymous: bool) -> Done<(String, bool)> {
    let mut body = dict! { "confirm" => "public" };
    if anonymous {
        body.insert("anonymous".into(), true.into());
    }
    // the site may read the draft once more before it lets it out, which takes a while
    let res = call(site, false, &format!("/api/item/{}/publish", id.py_str()), Some(body), Some(token), 150)?;
    Ok((format!("{site}{}", words(&res, "url")?), res.at("anonymous").truthy()))
}

/// Delete a trace. Returns what it was: "draft" or "published".
pub fn delete(site: &str, token: &str, id: &Value) -> Done<Value> {
    let res = call(site, false, &format!("/api/item/{}/delete", id.py_str()), Some(Map::new()), Some(token), 60)?;
    Ok(res.at("was").clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_links() {
        for (said, id) in [
            (" k7mq2x9d4f ", Some("k7mq2x9d4f")),
            ("https://x.org/item/k7mq2x9d4f.jsonl", Some("k7mq2x9d4f")),
            ("https://x.org/item/k7mq2x9d4f/?a=/b#c", Some("k7mq2x9d4f")),
            ("0012", Some("12")),
            ("../me", None),
            ("", None),
            ("https://x.org/user/k7", None),
        ] {
            assert_eq!(trace_id(said).map(|v| v.py_str()).as_deref(), id, "{said}");
        }
    }
}
