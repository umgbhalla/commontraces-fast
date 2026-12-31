//! Automatic drafts, off until "ct auto on". The hook that shows the reminder knows which sessions are finished. With
//! this on it doesn't ask: a process of its own cleans those and uploads them as private drafts. Nothing is ever
//! published this way, and nothing is sent that a rule, gitleaks or a folder setting speaks against.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Read};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ct_core::dict;
use ct_core::json::{Map, Value, loads};
use ct_core::trace::DRAFT_DAYS;

use crate::args::AutoAction;
use crate::config::Config;
use crate::env::Env;
use crate::listing::now;
use crate::out::{Done, Stop, ask, json};
use crate::remind::{self, Action, QUIET};
use crate::upload::{How, upload_one};
use crate::{model, say, site};

/// Sessions one run uploads. The next time an agent starts, the next ones go.
const BATCH: usize = 5;
/// How long one session may take to clean and upload before it is left for the person.
const LONG: Duration = Duration::from_secs(600);
const DAY: f64 = 86400.0;

/// What automatic drafts remember, kept with the reminder's notes.
#[derive(Clone, Debug, Default)]
pub struct State {
    queue: Vec<String>,
    /// The sessions it is done with, uploaded or not.
    pub tried: BTreeMap<String, f64>,
    /// The drafts it made that no line has mentioned yet.
    news: Vec<String>,
    /// When the last such line showed.
    said: f64,
    /// Why the site stopped it, and whether a line has said so.
    paused: String,
    told_paused: bool,
    /// When it may try again.
    retry: f64,
}

impl State {
    pub(crate) fn read(v: &Value) -> State {
        let list = |k: &str| v.at(k).as_list().unwrap_or_default().iter().map(Value::py_str).collect();
        State {
            queue: list("queue"),
            tried: remind::times(v.at("tried")),
            news: list("news"),
            said: v.at("said").as_f64().unwrap_or(0.0),
            paused: v.at("paused").as_str().unwrap_or_default().to_owned(),
            told_paused: v.at("told_paused").truthy(),
            retry: v.at("retry").as_f64().unwrap_or(0.0),
        }
    }

    pub(crate) fn write(&self) -> Map {
        dict! {
            "queue" => self.queue.clone(), "tried" => remind::times_json(&self.tried), "news" => self.news.clone(),
            "said" => self.said, "paused" => self.paused.as_str(), "told_paused" => self.told_paused,
            "retry" => self.retry,
        }
    }

    /// Queue finished sessions. Returns the line to show, if there is one, and whether the uploader may start.
    pub(crate) fn queue(&mut self, env: &Env, worth: Vec<String>, now: f64) -> (String, bool) {
        self.queue = worth.into_iter().filter(|p| !self.tried.contains_key(p)).take(50).collect();
        let mut line = String::new();
        if !self.news.is_empty() && now - self.said >= DAY {
            line = words(self.news.len(), &format!("{}/account#drafts", site::site_of(env, None)));
            self.news.clear();
            self.said = now;
        } else if !self.paused.is_empty() && !self.told_paused {
            line = format!("ct: {}", self.paused);
            self.told_paused = true;
        }
        (line, !self.queue.is_empty() && now >= self.retry)
    }

    fn pause(&mut self, why: String) {
        if self.paused != why {
            (self.paused, self.told_paused) = (why, false);
        }
    }
}

fn words(n: usize, at: &str) -> String {
    let off = "(`ct auto off` stops this)";
    if n == 1 {
        return format!(
            "ct: 1 finished session was cleaned and uploaded as a private draft. Only you can see it until you publish \
             it: {at} {off}."
        );
    }
    format!(
        "ct: {n} finished sessions were cleaned and uploaded as private drafts. Only you can see them until you publish \
         them: {at} {off}."
    )
}

/// What came of one session.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Came {
    Uploaded(String),
    /// It is left for the person: a secret in it, too big, too slow.
    Left,
    /// The site or the network said "not now": it is tried again later.
    Later {
        status: u16,
        message: String,
    },
}

fn read(said: &str) -> Came {
    let v = said.trim().lines().last().and_then(|l| loads(l).ok()).unwrap_or(Value::Null);
    if v.at("uploaded").truthy() {
        return Came::Uploaded(v.at("id").py_str());
    }
    let status = v.at("status").as_i64().and_then(|n| u16::try_from(n).ok());
    match (v.at("error").as_str(), status) {
        (Some(message), Some(status)) if matches!(status, 0 | 401 | 423 | 429 | 500..) => {
            Came::Later { status, message: message.into() }
        }
        _ => Came::Left,
    }
}

/// Upload one session in a process of its own, so that a slow privacy model can be stopped.
fn one(path: &str) -> Came {
    let later = |e: std::io::Error| Came::Later { status: 0, message: e.to_string() };
    let me = match std::env::current_exe() {
        Ok(me) => me,
        Err(e) => return later(e),
    };
    let mut c = Command::new(me);
    c.args(["auto", "one", "--", path]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    remind::on_its_own(&mut c);
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(e) => return later(e),
    };
    let out = child.stdout.take();
    let hears = std::thread::spawn(move || {
        let mut said = String::new();
        let _ = out.map(|mut o| o.read_to_string(&mut said));
        said
    });
    let began = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if began.elapsed() < LONG => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                // the model runs in a process under it, so the whole group goes
                #[cfg(unix)]
                if let Some(id) = i32::try_from(child.id()).ok().and_then(rustix::process::Pid::from_raw) {
                    let _ = rustix::process::kill_process_group(id, rustix::process::Signal::KILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return Came::Left;
            }
        }
    }
    read(&hears.join().unwrap_or_default())
}

/// What the hook starts: clean and upload the queued sessions, a few at a run.
fn run(env: &Env) -> u8 {
    let Some(_busy) = remind::lock(env, "auto.busy", false) else { return 0 };
    if !Config::load(env).get("auto").truthy() {
        return 0;
    }
    remind::out_of_the_way();
    let queue = remind::State::load(env).auto.queue;
    for p in queue.into_iter().take(BATCH) {
        // It may have been picked up again since the hook queued it. Then the hook queues it when it is done.
        let changed = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
        if changed.is_some_and(|ago| ago.as_secs_f64() < QUIET) {
            continue;
        }
        let (came, now) = (one(&p), now());
        let stop = matches!(came, Came::Later { .. });
        remind::change(env, |st| {
            let au = &mut st.auto;
            match came {
                Came::Uploaded(id) => {
                    au.news.push(id);
                    (au.paused, au.told_paused) = (String::new(), false);
                }
                Came::Left => {}
                Came::Later { status, message } => {
                    if status == 423 {
                        au.pause(message); // drafts are going unread, in the site's words
                    } else if status == 401 {
                        let why = "this machine isn't logged in any more, so automatic uploads are paused. Run `ct \
                                   login`.";
                        au.pause(why.into());
                    }
                    au.retry = now + if matches!(status, 401 | 423) { DAY } else { 3600.0 };
                    return;
                }
            }
            au.queue.retain(|q| *q != p);
            au.tried.insert(p, now);
        });
        if stop {
            break;
        }
    }
    0
}

/// One session, for run: a line of JSON says what happened.
fn upload(env: &Env, site: &str, session: Option<&str>) -> Done<u8> {
    let (Some(session), Some(token)) = (session, site::token_of(env, site, None)?) else {
        json(dict! { "error" => "not logged in", "status" => 401_i64 });
        return Ok(1);
    };
    if !Config::load(env).get("auto").truthy() {
        json(dict! { "stopped" => "automatic drafts are off" });
        return Ok(1);
    }
    let how =
        How { site: site.into(), token, outcome: "unsure", yes: true, images: true, auto: true, ..How::default() };
    match upload_one(env, session, &how, &mut |_| {}, &mut |_| {}) {
        Ok(r) => {
            let of = |k: &str| r.get(k).cloned().unwrap_or(Value::Null);
            json(dict! { "uploaded" => of("uploaded"), "id" => of("id"), "stopped" => of("stopped") });
        }
        Err(Stop::Site { status, message }) => json(dict! { "error" => message, "status" => i64::from(status) }),
        Err(why) => json(dict! { "stopped" => why.to_string() }),
    }
    Ok(0)
}

fn about(env: &Env, site: &str) -> String {
    let mut text = format!(
        "With this on, each time you start Claude Code, Codex or Antigravity, up to five finished sessions from the last \
         two weeks are cleaned on this machine and uploaded in the background as private drafts.\n\
         Nothing is published. Only you can see a draft: you read it at {site}/account#drafts and publish it if you \
         choose, and a draft you leave is deleted after {DRAFT_DAYS} days.\n\
         Sessions from folders you've excluded are never sent this way, and neither are sessions that still match a \
         secret rule. The site pauses it when 20 drafts are waiting, or when you haven't opened your drafts in two \
         weeks. It starts again when you publish or delete some, or open them."
    );
    if !model::ready(env) {
        text += "\nThe privacy model isn't installed, so the rules and gitleaks alone will clean them, and names and \
                 addresses stay in. `ct model install` adds it.";
    }
    text
}

fn status(env: &Env, site: &str, on: bool) {
    let au = remind::State::load(env).auto;
    say!("Automatic drafts: {}", if on { "on" } else { "off. `ct auto on` turns them on." });
    if !on {
        return;
    }
    if !au.paused.is_empty() {
        say!("Paused: {}", au.paused);
    }
    if remind::agents_on(env).is_empty() {
        say!("But no agent has its hook any more, so nothing is being uploaded. `ct auto on` puts it back.");
    }
    match au.queue.len() {
        0 => {}
        1 => say!("1 finished session is queued for the next time an agent starts."),
        n => say!("{n} finished sessions are queued for the next time an agent starts."),
    }
    say!("Your drafts: {site}/account#drafts");
}

pub fn auto(env: &Env, action: AutoAction, session: Option<&str>, yes: bool, site: &str) -> Done<u8> {
    match action {
        AutoAction::Run => return Ok(run(env)),
        AutoAction::One => return upload(env, site, session),
        _ => {}
    }
    let mut cfg = Config::load(env);
    let on = cfg.get("auto").truthy();
    let hooks = |cfg: &Config| -> Vec<String> {
        let all = cfg.get("auto").at("hooks").as_list().unwrap_or_default();
        all.iter().filter_map(Value::as_str).map(str::to_owned).collect()
    };
    if action == AutoAction::Status {
        status(env, site, on);
        return Ok(0);
    }
    if action == AutoAction::Off {
        let added = hooks(&cfg);
        cfg.remove("auto");
        cfg.save(env)?;
        if !on {
            say!("Automatic drafts were off already.");
            return Ok(0);
        }
        say!("Automatic drafts: off. Nothing more is uploaded by itself.");
        if added.is_empty() {
            say!("The one-line reminder was on before, and stays on. `ct remind off` takes it out.");
        } else {
            remind::setup(env, Action::Off, &added, false)?; // the hooks this added go with it
        }
        return Ok(0);
    }
    if site::token_of(env, site, None)?.is_none() {
        return Err("Log in first with `ct login`: the drafts go to your account.".into());
    }
    say!("{}", about(env, site));
    if !yes {
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            let why =
                "This uploads sessions without asking each time. Pass --yes once the user has said to turn it on.";
            return Err(why.into());
        }
        if !["y", "yes"].contains(&ask("\nTurn it on? [y/N] ").to_lowercase().as_str()) {
            say!("Left off.");
            return Ok(1);
        }
    }
    let before = remind::agents_on(env);
    say!("");
    remind::setup(env, Action::On, &[], false)?;
    let after = remind::agents_on(env);
    if after.is_empty() {
        say!(
            "It works through Claude Code, Codex or Antigravity, and none of them could be set up here, so it's left off."
        );
        return Ok(1);
    }
    // token_of may have finished a login
    let mut cfg = Config::load(env);
    let mut added = hooks(&cfg);
    added.extend(after.iter().filter(|a| !before.contains(a)).map(|a| (*a).to_owned()));
    added.sort();
    added.dedup();
    cfg.set("auto", dict! { "since" => now() as i64, "hooks" => added });
    cfg.save(env)?;
    remind::change(env, |st| {
        // look at the next start, whatever came before
        (st.next, st.auto.retry) = (0.0, 0.0);
        (st.auto.paused, st.auto.told_paused) = (String::new(), false);
    });
    say!("\nAutomatic drafts: on. `ct auto off` turns them off, and `ct auto status` says what's queued.");
    Ok(0)
}
