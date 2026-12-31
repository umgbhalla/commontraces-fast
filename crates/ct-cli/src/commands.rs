//! Each command, after the command line has been read.

use std::io::IsTerminal;

use ct_core::json::{Map, Value, loads};
use ct_core::{dict, unicode};

use crate::args::{Cli, Command, GitleaksAction, ModelAction, ModelFlags};
use crate::config::{Choice, Config};
use crate::env::Env;
use crate::folders::{folder_allowed, folder_arg};
use crate::listing::{self, Cache, resolve, short};
use crate::out::{Done, Progress, Stop, json, json_lines, plain};
use crate::prep::{Pass, prep};
use crate::prepare::{Taken, gitleaks_json, prepare, redact_file, replaced_lines};
use crate::{gitleaks, model, say, viewer};

/// Run a command. Returns the code to leave with.
pub fn run(env: &Env, cli: Cli) -> Done<u8> {
    let Some(command) = cli.command else {
        if std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
            return tui(env);
        }
        let _ = <Cli as clap::CommandFactory>::command().print_help();
        return Ok(0);
    };
    match command {
        Command::Tui => tui(env),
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
            let mut cfg = Config::load(env);
            cfg.log_out();
            cfg.save(env)?;
            say!("Logged out of ct on this machine. You can also remove it from your page on the site.");
            Ok(0)
        }
        Command::Login { .. }
        | Command::Whoami { .. }
        | Command::Upload(_)
        | Command::Publish { .. }
        | Command::Delete { .. }
        | Command::Remind { .. }
        | Command::Hook { .. }
        | Command::Auto { .. }
        | Command::Update { .. }
        | Command::Mcp => Err("This command isn't in ct yet. Nothing was done.".into()),
    }
}

fn tui(env: &Env) -> Done<u8> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err("The list needs a terminal, and this isn't one. `ct list` prints it.".into());
    }
    viewer::run(env).map_err(|e| format!("ct: {e}"))?;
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
