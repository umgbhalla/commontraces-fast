//! Each command, after the command line has been read.

use std::io::IsTerminal;

use ct_core::json::{Map, Value, loads};
use ct_core::{dict, trace, unicode};

use crate::args::{Cli, Command, GitleaksAction, ModelAction, ModelFlags, Switch, UploadArgs};
use crate::config::{Choice, Config};
use crate::env::Env;
use crate::folders::{folder_allowed, folder_arg};
use crate::listing::{self, Cache, resolve, short};
use crate::out::{Done, Progress, Stop, ask, json, json_lines, plain};
use crate::prep::{Pass, prep};
use crate::prepare::{Taken, gitleaks_json, prepare, redact_file, replaced_lines};
use crate::remind::Action;
use crate::upload::{
    How, after_words, and, ask_to_publish, expand_targets, rows_for, upload_batch, upload_one, uploaded,
};
use crate::{VERSION, auto, gitleaks, mcp, model, remind, say, site, ui, viewer};

/// Run a command. Returns the code to leave with.
pub fn run(env: &Env, cli: Cli) -> Done<u8> {
    let said = cli.site.as_deref();
    let Some(command) = cli.command else {
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            return tui(env);
        }
        let _ = <Cli as clap::CommandFactory>::command().print_help();
        return Ok(0);
    };
    match command {
        Command::Tui => tui(env),
        Command::Doctor { all, json } => ui::doctor::doctor(env, all, json),
        Command::Show { id, width, open } => ui::doctor::show(env, &id, width, open),
        Command::Bench => {
            viewer::bench::run(env);
            Ok(0)
        }
        Command::List(a) => listing::list(env, &a),
        Command::Check { target, json } => check(env, &target, json),
        Command::Prep { target, model, all, out, no_images, json } => {
            prep_one(env, &target, &model, all, out.as_deref(), !no_images, json)
        }
        Command::Folders { reset, json } => folders(env, reset, json),
        Command::Include { folders, remove } => choose(env, "include", &folders, remove),
        Command::Exclude { folders, remove } => choose(env, "exclude", &folders, remove),
        Command::Redact { file, text, label, json } => redact(&file, &text, &label, json),
        Command::Model { action, name, json } => model_command(env, action, name.as_deref(), json),
        Command::Gitleaks { action, json } => gitleaks_command(env, action, json),
        Command::Log { n, json } => log(env, n, json),
        Command::Logout => {
            let mut cfg = site::config(env); // so that the site is still known
            cfg.log_out();
            cfg.save(env)?;
            say!("Logged out of ct on this machine. You can also remove it from your page on the site.");
            Ok(0)
        }
        Command::Login { json } => login(env, &site::site_of(env, said), json),
        Command::Whoami { json } => whoami(env, &site::site_of(env, said), json),
        Command::Upload(a) => upload(env, &site::site_of(env, said), &a),
        Command::Publish { id, anonymous, yes, token, json } => {
            let how = Ask { site: site::site_of(env, said), token, yes, as_json: json };
            publish(env, &how, &id, anonymous)
        }
        Command::Delete { id, yes, token, json } => {
            let how = Ask { site: site::site_of(env, said), token, yes, as_json: json };
            delete(env, &how, &id)
        }
        Command::Remind { action, agents } => {
            let action = match action {
                Some(Switch::On) => Action::On,
                Some(Switch::Off) => Action::Off,
                Some(Switch::Status) | None => Action::Status,
            };
            remind::setup(env, action, &agents, true)
        }
        Command::Hook { later: true, .. } => Ok(remind::catch_up(env)),
        Command::Hook { agent, .. } => Ok(remind::hook(env, agent.as_deref())),
        Command::Auto { action, session, yes } => {
            auto::auto(env, action, session.as_deref(), yes, &site::site_of(env, said))
        }
        Command::Update { action, quiet, json } => update(action, quiet, json),
        Command::Mcp => Ok(mcp::serve(env)),
    }
}

fn tui(env: &Env) -> Done<u8> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err("The list needs a terminal, and this isn't one. `ct list` prints it.".into());
    }
    // the one before reads every agent's sessions, and stays until this one does
    let old = env.var("CT_VIEWER") == Some("old");
    if old { viewer::run(env) } else { ui::run(env) }.map_err(|e| format!("ct: {e}"))?;
    Ok(0)
}

/// Clean, saying on stderr what takes long.
fn telling(progress: &mut Progress) -> impl FnMut(&str) + '_ {
    |what: &str| progress.show(what)
}

/// "[EMAIL_12]" is an "email".
fn kind_of(placeholder: &str) -> String {
    let name = placeholder.trim_matches(['[', ']']);
    name.rsplit_once('_').map_or(name, |n| n.0).to_lowercase()
}

fn check(env: &Env, target: &str, as_json: bool) -> Done<u8> {
    let path = resolve(env, target, false)?;
    let info = listing::info(&path, true, &Cache::load(env));
    let allowed = folder_allowed(env, info.folder.as_deref(), &Choice::load(env, &Config::load(env)));
    let mut progress = Progress::new(!as_json);
    let made = prep(env, &path, true, Some(false), &mut telling(&mut progress));
    progress.clear();
    let c = made.map_err(|why| format!("{path}: {why}"))?;
    let red: Vec<_> = c.red.replaced().cloned().collect();
    let failed = matches!(c.gitleaks, Pass::Failed(_));
    if as_json {
        // counts only: the values themselves stay out of an agent's context
        let mut replaced = Map::new();
        for x in &red {
            let n = replaced.entry(kind_of(&x.placeholder)).or_insert(Value::Int(0));
            *n = Value::Int(n.as_i64().unwrap_or(0) + x.times as i64);
        }
        let first = info.seen.map(|s| s.first).unwrap_or_default();
        let mut d = dict! {
            "path" => path, "folder" => info.folder, "allowed" => allowed, "first" => first, "replaced" => replaced,
        };
        if failed {
            d.insert("gitleaks".into(), gitleaks_json(&c.gitleaks));
        }
        json_lines(d);
        return Ok(0);
    }
    say!("{}", plain(&path));
    let excluded = if allowed { "" } else { " (excluded)" };
    say!("folder: {}{excluded}", plain(&short(env, info.folder.as_deref())));
    say!("replaced with placeholders before it's uploaded:{}", if red.is_empty() { " nothing" } else { "" });
    replaced_lines(&red).iter().for_each(|l| say!("  {l}"));
    if let Pass::Failed(why) = c.gitleaks {
        say!("gitleaks didn't run, so there may be more: {why}");
    }
    Ok(0)
}

fn prep_one(
    env: &Env,
    target: &str,
    flags: &ModelFlags,
    all: bool,
    out: Option<&str>,
    images: bool,
    as_json: bool,
) -> Done<u8> {
    let mut progress = Progress::new(!as_json);
    let made = prepare(env, target, flags.want(), all, out, images, &mut telling(&mut progress));
    progress.clear();
    let p = made?;
    if as_json {
        json_lines(p.json());
        return Ok(0);
    }
    say!("{}: wrote {}", p.harness, p.path);
    let mut kinds: Vec<_> = p.replaced.iter().map(|(k, n)| format!("{k} {}", n.as_i64().unwrap_or(0))).collect();
    kinds.sort();
    say!("replaced: {}", if kinds.is_empty() { "nothing".into() } else { kinds.join(", ") });
    replaced_lines(&p.redacted).iter().for_each(|l| say!("  {l}"));
    if !p.secret_lines.is_empty() {
        let lines: Vec<_> = p.secret_lines.iter().map(ToString::to_string).collect();
        say!("still looks like a secret on lines: [{}]", lines.join(", "));
    }
    if let Some(m) = &p.model {
        match &m.ran {
            Ok(r) => {
                let (n, left) = (r.replaced, r.unsure.len());
                say!("privacy model ({}): replaced {n}, left in {left} it wasn't sure of", m.name);
            }
            Err(why) => say!("privacy model: didn't run ({why})"),
        }
    }
    if let Some(g) = &p.gitleaks {
        if g.at("ran").truthy() {
            say!("gitleaks {}: replaced {}", ct_gitleaks::VERSION, g.at("replaced").as_i64().unwrap_or(0));
        } else {
            say!("gitleaks: didn't run ({})", g.at("why").as_str().unwrap_or_default());
        }
    }
    if let Some(dir) = &p.image_dir {
        say!("pictures: {} in {dir}", p.images);
    }
    if let Some(review) = &p.review {
        say!("what to check: {review}");
    }
    say!("Read it before you upload it: ct upload {}", p.path);
    Ok(0)
}

fn redact(file: &str, values: &[String], label: &str, as_json: bool) -> Done<u8> {
    if !file.ends_with(".cleaned.jsonl") || !std::path::Path::new(file).exists() {
        return Err("`redact` works on a cleaned file: run `ct prep <session>` first.".into());
    }
    let label: String = label.to_uppercase().chars().filter(|c| c.is_ascii_uppercase() || *c == '_').collect();
    let done = redact_file(file, values, if label.is_empty() { "PRIVATE" } else { &label })?;
    if as_json {
        let value = |t: &Taken| match t {
            Taken::Places(n) => Value::from(*n),
            Taken::Not(why) => (*why).into(),
        };
        let replaced: Map = done.iter().map(|(v, t)| (v.clone(), value(t))).collect();
        json_lines(dict! { "path" => file, "replaced" => replaced });
        return Ok(0);
    }
    for (v, t) in &done {
        let what = match t {
            Taken::Places(0) => "not found as a whole word".into(),
            Taken::Places(n) => format!("replaced in {n} place{}", if *n == 1 { "" } else { "s" }),
            Taken::Not(why) => format!("left alone: {why}. Edit the file by hand for this one"),
        };
        say!("{}: {what}", plain(v));
    }
    Ok(0)
}

fn choose(env: &Env, which: &str, named: &[String], remove: bool) -> Done<u8> {
    let mut cfg = Config::load(env);
    let mut have = cfg.strings(which);
    let named: Vec<String> = named.iter().map(|f| folder_arg(env, f)).collect();
    for f in &named {
        if remove {
            have.retain(|x| x != f);
        } else if !have.contains(f) {
            have.push(f.clone());
        }
    }
    cfg.set(which, have);
    cfg.save(env)?;
    folders(env, false, false)
}

fn folders(env: &Env, reset: bool, as_json: bool) -> Done<u8> {
    let mut cfg = Config::load(env);
    if reset {
        cfg.remove("include");
        cfg.remove("exclude");
        cfg.save(env)?;
    }
    let choice = Choice::load(env, &cfg);
    if let Some(why) = &choice.broken {
        return Err(
            format!("{why}, so which folders are excluded isn't known. Nothing is uploaded until it's fixed.").into()
        );
    }
    if as_json {
        json(dict! { "include" => choice.include, "exclude" => choice.exclude });
        return Ok(0);
    }
    let all = |l: &[String], none: &str| if l.is_empty() { none.to_owned() } else { l.join(", ") };
    say!("include: {}", all(&choice.include, "every folder"));
    say!("exclude: {}", all(&choice.exclude, "nothing"));
    if !choice.include.is_empty() {
        say!("Sessions whose folder isn't known (Gemini, Cursor) are hidden while an include is set.");
    }
    let own = [cfg.strings("include"), cfg.strings("exclude")].concat();
    let theirs: Vec<String> =
        choice.include.iter().chain(&choice.exclude).filter(|f| !own.contains(f)).cloned().collect();
    if !theirs.is_empty() {
        say!("Set in commontraces, and changed there: {}", theirs.join(", "));
    }
    Ok(0)
}

fn model_command(env: &Env, action: ModelAction, name: Option<&str>, as_json: bool) -> Done<u8> {
    match action {
        ModelAction::Status => {}
        ModelAction::Use => {
            let which = "say which: `ct model use <hugging face repo or folder>`, or `default`";
            let name = name.map(unicode::strip).filter(|n| !n.is_empty()).ok_or(which)?;
            let mut cfg = Config::load(env);
            cfg.remove("model");
            if name != "default" {
                cfg.set("model", name);
            }
            cfg.save(env)?;
        }
        // with --json, what it says as it goes is on stderr, and the answer alone on stdout
        ModelAction::Install => {
            let mut why = String::new();
            let mut hear = |what: &str| {
                if as_json {
                    eprintln!("{what}")
                } else {
                    say!("{what}")
                }
                why = what.to_owned();
            };
            if !model::install(env, &mut hear) {
                return if as_json { Err(why.into()) } else { Err(Stop::Code(1)) };
            }
        }
        ModelAction::Skip => {
            let mut cfg = Config::load(env);
            cfg.set("model_asked", true);
            cfg.save(env)?;
        }
        ModelAction::Remove => model::remove(env)?,
    }
    let chosen = model::chosen(env);
    let plan = model::plan(env, &chosen);
    let at = plan.as_ref().ok().and_then(|p| model::installed(env, p)).map(|_| model::folder(env));
    let at = at.map(|p| p.to_string_lossy().into_owned());
    if as_json {
        let p = plan.as_ref().ok();
        json(dict! {
            "model" => chosen, "installed" => at.is_some(), "where" => at, "kind" => p.map(|p| p.kind.name()),
            "download" => p.map(model::size), "cutoff" => model::cutoff(env)?, "error" => plan.as_ref().err().cloned(),
        });
        return Ok(0);
    }
    let about = plan.as_ref().map_or(String::new(), |p| {
        let kind = if p.kind == model::Kind::Onnx { "ONNX" } else { "torch" };
        format!(" ({kind}, about {} to install)", model::size(p))
    });
    say!("model: {chosen}{about}");
    if let Err(why) = &plan {
        say!("{}", model::capital(why));
    }
    match at {
        Some(at) => say!("installed: {at}"),
        None => say!(
            "not installed. `ct model install` adds it; until then sessions are cleaned with the rules and gitleaks, \
             which miss names."
        ),
    }
    say!("It runs on this machine. Sessions are never sent anywhere to be cleaned.");
    Ok(0)
}

fn gitleaks_command(env: &Env, action: GitleaksAction, as_json: bool) -> Done<u8> {
    let kept = gitleaks::kept(env);
    let mut trouble = None;
    match action {
        GitleaksAction::Status => {}
        GitleaksAction::Install if kept.is_file() => {}
        GitleaksAction::Install => trouble = gitleaks::fetch(env).err(),
        GitleaksAction::Remove => {
            if let Some(dir) = kept.parent()
                && dir.exists()
            {
                std::fs::remove_dir_all(dir).map_err(|e| format!("{} couldn't be removed ({e})", dir.display()))?;
            }
        }
    }
    let (at, off) = gitleaks::here(env);
    let at = at.map(|p| p.to_string_lossy().into_owned());
    let version = ct_gitleaks::VERSION;
    if as_json {
        json(dict! {
            "gitleaks" => version, "installed" => at.is_some(), "where" => at, "off" => off, "error" => trouble.clone(),
        });
    } else {
        let status = match at {
            Some(at) => at,
            None if off => "turned off (COMMONTRACES_GITLEAKS)".into(),
            None => "not on this machine yet. ct fetches it (8 MB) the first time it cleans a session, or now with \
                     `ct gitleaks install`."
                .into(),
        };
        say!("gitleaks {version}: {status}");
        if let Some(why) = &trouble {
            say!("It couldn't be installed: {why}");
        }
        say!("It looks for secrets after ct's own rules. It runs on this machine and makes no requests.");
    }
    Ok(u8::from(trouble.is_some()))
}

fn log(env: &Env, n: i64, as_json: bool) -> Done<u8> {
    let path = env.config_dir().join("uploads.jsonl");
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let rows: Result<Vec<Value>, _> = text.lines().filter(|l| !l.trim().is_empty()).map(loads).collect();
    let rows = rows.map_err(|e| format!("{} can't be read ({e})", path.display()))?;
    // as a slice from -n: 0 is all of them
    let skip = match usize::try_from(n) {
        Ok(0) => 0,
        Ok(n) => rows.len().saturating_sub(n),
        Err(_) => usize::try_from(n.unsigned_abs()).unwrap_or(usize::MAX),
    };
    let rows: Vec<Value> = rows.into_iter().skip(skip).collect();
    if as_json {
        json_lines(rows);
        return Ok(0);
    }
    for x in &rows {
        let at = jiff::Timestamp::from_second(x.at("time").as_i64().unwrap_or(0)).unwrap_or_default();
        let at = at.to_zoned(jiff::tz::TimeZone::system()).strftime("%Y-%m-%d %H:%M").to_string();
        say!("{at}  {}  {}", plain(&x.at("url").py_str()), plain(&x.at("title").py_str()));
    }
    if rows.is_empty() {
        say!("Nothing uploaded from this machine with ct yet.");
    }
    Ok(0)
}

fn login(env: &Env, site: &str, as_json: bool) -> Done<u8> {
    if as_json {
        // for agents: start, hand back the link, and let a later command pick the login up
        let d = site::start_login(env, site)?;
        json(dict! {
            "url" => d.url, "code" => d.code, "expires_in" => d.expires,
            "next" => "Show the user the url and code. When they've approved it, `ct whoami --json` says logged_in.",
        });
        return Ok(0);
    }
    site::login(env, site)?;
    say!("Next: `ct` to pick sessions to share.");
    Ok(0)
}

fn whoami(env: &Env, site: &str, as_json: bool) -> Done<u8> {
    let Some(token) = site::token_of(env, site, None)? else {
        let waits = site::pending(env, site);
        if as_json {
            let mut d = dict! { "logged_in" => false, "site" => site };
            if let Some((url, code)) = waits {
                d.insert("waiting_for_approval".into(), dict! { "url" => url, "code" => code }.into());
            }
            json(d);
        } else if let Some((url, code)) = waits {
            say!("Not logged in to {site} yet: waiting for you to approve the code {code} at {url}");
        } else {
            say!("Not logged in to {site}. Run `ct login`.");
        }
        return Ok(1);
    };
    let me = site::get(site, "/api/me", &token)?;
    if as_json {
        let mut d = dict! { "logged_in" => true, "site" => site };
        d.extend(me.as_dict().cloned().unwrap_or_default());
        json(d);
        return Ok(0);
    }
    let n = |k: &str| me.at(k).as_i64().and_then(|n| u64::try_from(n).ok()).unwrap_or(0);
    let drafts = me.at("drafts").as_list().map_or(0, <[Value]>::len);
    say!("{} on {site}: {} published, {drafts} draft(s)", plain(&me.at("name").py_str()), n("traces"));
    let turns = n("turns");
    if turns > 0 {
        let (turns, s, tokens) = (trace::commas(turns), if turns == 1 { "" } else { "s" }, trace::how_big(n("tokens")));
        say!("Under your account: {turns} turn{s} and about {tokens} tokens.");
    }
    Ok(0)
}

/// How a command that changes something on the site was asked for.
struct Ask {
    site: String,
    token: Option<String>,
    yes: bool,
    as_json: bool,
}

impl Ask {
    fn token(&self, env: &Env) -> Done<String> {
        site::need_token(env, &self.site, self.token.as_deref(), !self.as_json)
    }

    fn ids(&self, command: &str, what: &str, said: &[String]) -> Done<Vec<Value>> {
        let odd = || format!("`{command}` takes {what} id or its link, like {}/item/k7mq2x9d4f.", self.site);
        said.iter().map(|x| site::trace_id(x).ok_or_else(|| odd().into())).collect()
    }

    /// The drafts on the site.
    fn drafts(&self, token: &str) -> Done<Vec<Value>> {
        Ok(site::get(&self.site, "/api/me", token)?.at("drafts").as_list().unwrap_or_default().to_vec())
    }
}

/// What was done with each trace: an object for one, a list for several.
fn told(mut all: Vec<Map>, asked: usize) {
    json(if asked > 1 { all.into() } else { all.pop().map_or(Value::Null, Value::from) });
}

fn publish(env: &Env, how: &Ask, said: &[String], anonymous: bool) -> Done<u8> {
    if said.iter().any(|x| std::path::Path::new(x).exists()) {
        return Err("To upload a file, use `ct upload <file>`. `publish` takes a draft's id.".into());
    }
    let ids = how.ids("publish", "a draft's", said)?;
    let token = how.token(env)?;
    let one = ids.len() == 1;
    let names = |ids: &[&Value]| and(&ids.iter().map(|i| i.py_str()).collect::<Vec<_>>());
    if !how.yes {
        if how.as_json {
            return Err("publishing makes the trace public for good; pass --yes once the user has said to".into());
        }
        let drafts = how.drafts(&token)?;
        let marked = |id: &Value| drafts.iter().any(|d| d.at("id") == id && d.at("anonymous").truthy());
        let all: Vec<&Value> = ids.iter().collect();
        let anon: Vec<&Value> = ids.iter().filter(|i| anonymous || marked(i)).collect();
        let what = format!("draft{} {}", if one { "" } else { "s" }, names(&all));
        let them = if one { "it" } else { "them" };
        let mut q = format!("Make {what} public? Anyone can download {them}, and that can't be undone. ");
        if !anon.is_empty() {
            let which = if one {
                "It goes".into()
            } else if anon.len() == ids.len() {
                "They go".into()
            } else {
                format!("{} will go", names(&anon))
            };
            let them = if anon.len() == 1 { "it" } else { "them" };
            q += &format!("{which} up anonymously: not tied to your account, so you can't delete {them} later. ");
        }
        if ask(&format!("{q}Type yes to publish: ")).to_lowercase() != "yes" {
            say!("Not published.");
            return Ok(1);
        }
    }
    let mut out: Vec<Map> = vec![];
    let mut done = 0;
    for id in &ids {
        match site::publish(&how.site, &token, id, anonymous) {
            Ok((url, anonymous)) => {
                done += 1;
                if !how.as_json {
                    say!("Published{}: {url}", if anonymous { " anonymously" } else { "" });
                }
                let mut d = dict! { "id" => id.clone(), "published" => true, "url" => url, "anonymous" => anonymous };
                if one {
                    d.shift_remove("id");
                }
                out.push(d);
            }
            Err(why) if one => return Err(why),
            Err(why) => {
                if !how.as_json {
                    say!("Not published: draft {}: {why}", id.py_str());
                }
                out.push(dict! { "id" => id.clone(), "published" => false, "error" => why.to_string() });
                if matches!(why, Stop::Site { status: 429, .. }) {
                    break; // the daily limit: the rest would get the same answer
                }
            }
        }
    }
    if how.as_json {
        told(out, ids.len());
    }
    Ok(u8::from(done < ids.len()))
}

fn delete(env: &Env, how: &Ask, said: &[String]) -> Done<u8> {
    let ids = how.ids("delete", "a trace's", said)?;
    let token = how.token(env)?;
    let one = ids.len() == 1;
    if !how.yes {
        if how.as_json {
            return Err("deleting can't be undone; pass --yes once the user has said to".into());
        }
        let drafts = how.drafts(&token).unwrap_or_default();
        let (names, s) = (and(&ids.iter().map(Value::py_str).collect::<Vec<_>>()), if one { "" } else { "s" });
        // a draft was never public, so there's nothing out there to warn about
        let q = if ids.iter().all(|i| drafts.iter().any(|d| d.at("id") == i)) {
            format!("Delete draft{s} {names}? Type yes: ")
        } else {
            format!("Delete trace{s} {names} from the site? Copies people have downloaded stay out there. Type yes: ")
        };
        if ask(&q).to_lowercase() != "yes" {
            say!("Not deleted.");
            return Ok(1);
        }
    }
    let mut out: Vec<Map> = vec![];
    let mut done = 0;
    for id in &ids {
        match site::delete(&how.site, &token, id) {
            Ok(was) => {
                done += 1;
                if !how.as_json {
                    say!("Deleted {} {}.", if was.is("draft") { "draft" } else { "trace" }, id.py_str());
                }
                out.push(dict! { "id" => id.clone(), "deleted" => true, "was" => was });
            }
            Err(why) if one => return Err(why),
            Err(why) => {
                if !how.as_json {
                    say!("Not deleted: trace {}: {why}", id.py_str());
                }
                out.push(dict! { "id" => id.clone(), "deleted" => false, "error" => why.to_string() });
            }
        }
    }
    if how.as_json {
        told(out, ids.len());
    }
    Ok(u8::from(done < ids.len()))
}

fn upload(env: &Env, site: &str, a: &UploadArgs) -> Done<u8> {
    let interactive = !a.json && std::io::stdin().is_terminal();
    let token = match (interactive, a.token.as_deref()) {
        (false, said) => site::token_of(env, site, said)?.ok_or("not logged in; run `ct login`")?,
        (true, said) => site::need_token(env, site, said, true)?,
    };
    let want = listing::Want::of(env, &a.narrow)?;
    let targets = expand_targets(&a.targets)?;
    if want.narrows() && !targets.is_empty() {
        return Err("Name the sessions, or choose them with --folder, --since, --until and --agent. Not both.".into());
    }
    if targets.is_empty() && !want.narrows() {
        if !interactive {
            let why = "say which sessions: ct upload <numbers from `list`, or files>, or --since 7d";
            return Err(why.into());
        }
        return tui(env);
    }
    let how = How {
        site: site.into(),
        token,
        title: a.title.clone(),
        notes: a.notes.clone(),
        outcome: a.outcome.name(),
        yes: a.yes,
        force: a.force,
        model: a.model.want(),
        images: !a.no_images,
        include_sub: a.all,
        interactive,
        anonymous: a.anonymous,
        auto: false,
        // At the keyboard, publishing is asked about once the drafts are saved, so --publish alone changes nothing
        // there. With --yes too, or from a script or an agent, it publishes.
        publish: a.publish && (a.yes || !interactive),
    };
    let mut tell = |what: &str| {
        if !a.json {
            say!("{what}");
        }
    };
    if want.narrows() || targets.len() > 1 {
        let rows = if want.narrows() {
            let want = listing::Want { include_sub: a.all, ..want };
            listing::sessions(env, &want, &mut Progress::new(!a.json))
        } else {
            rows_for(env, &targets, a.all)?
        };
        if rows.is_empty() {
            say!("{}", if a.json { "[]" } else { "No sessions match." });
            return Ok(1);
        }
        let results = upload_batch(env, &rows, &how, &mut tell)?;
        let good = |r: &Map| {
            (uploaded(r) && !r.contains_key("not_published")) || r.get("status").and_then(Value::as_i64) == Some(409)
        };
        let code = u8::from(!results.iter().all(good));
        if a.json {
            json_lines(results);
        }
        return Ok(code);
    }
    let target = &targets[0];
    let mut progress = Progress::new(interactive);
    let done = upload_one(env, target, &how, &mut tell, &mut |what| {
        if what.is_empty() { progress.clear() } else { progress.show(what) }
    });
    drop(progress);
    let mut r = [done.unwrap_or_else(|why| {
        dict! { "source" => target.as_str(), "uploaded" => false, "stopped" => why.to_string() }
    })];
    if let Some(why) = r[0].get("stopped").and_then(Value::as_str) {
        tell(&format!("Not uploaded: {why}"));
    }
    if interactive && !a.yes {
        ask_to_publish(&how, &mut r);
    }
    let [r] = r;
    let code = u8::from(!uploaded(&r) || r.contains_key("not_published"));
    if a.json {
        json_lines(r);
    } else if uploaded(&r) {
        say!("{}", after_words(&[r]));
    }
    Ok(code)
}

/// ct is never replaced behind anyone's back, and not by the Python cli that the site serves either.
fn update(action: Option<Switch>, quiet: bool, as_json: bool) -> Done<u8> {
    let why = "ct doesn't update itself. Install a newer one the way you installed this one";
    match action {
        Some(Switch::On) => return Err(format!("{why}.").into()),
        Some(Switch::Off) => say!("ct never updates itself, so there's nothing to turn off."),
        Some(Switch::Status) => say!("ct {VERSION}. {why}."),
        None if as_json => {
            json(dict! { "from" => VERSION, "to" => VERSION, "updated" => false, "why" => why });
            return Ok(1);
        }
        None if quiet => return Ok(1),
        None => {
            say!("Not updated: {why}.");
            return Ok(1);
        }
    }
    Ok(0)
}
