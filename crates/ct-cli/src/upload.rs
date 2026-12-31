//! Sending cleaned sessions to the site as private drafts, and making drafts public.

use std::path::Path;

use ct_core::json::{Map, Style, Value, dumps};
use ct_core::redact::scan_secrets;
use ct_core::trace::{DRAFT_DAYS, thanks};
use ct_core::{dict, pictures, unicode};

use crate::config::{Choice, Config};
use crate::env::Env;
use crate::folders::{folder_allowed, folder_matches};
use crate::listing::{Cache, Row, info, resolve, short};
use crate::out::{Done, Progress, Stop, ask, at_keyboard, plain};
use crate::prepare::{Prepared, prepare};
use crate::site::{self, Draft, save_draft};
use crate::sources::discover;
use crate::{gitleaks, model, remind, say, sqlite};

/// How sessions are sent.
#[derive(Clone, Debug, Default)]
pub struct How {
    pub site: String,
    pub token: String,
    pub title: Option<String>,
    pub notes: String,
    pub outcome: &'static str,
    pub yes: bool,
    /// Also from a folder that isn't shared from.
    pub force: bool,
    /// As for model::step.
    pub model: Option<bool>,
    pub images: bool,
    pub include_sub: bool,
    /// Whether a person can be asked.
    pub interactive: bool,
    pub anonymous: bool,
    /// Nobody chose this session.
    pub auto: bool,
    /// Make each public right after.
    pub publish: bool,
}

/// Why a cleaned session isn't uploaded as it stands, and whether that may pass by itself.
fn refusal(env: &Env, p: &Prepared, how: &How) -> Option<(String, bool)> {
    let choice = Choice::load(env, &Config::load(env));
    if let Some(why) = &choice.broken {
        return Some((format!("{why}, and it may exclude folders. Fix it, and upload again"), true));
    }
    if !p.secret_lines.is_empty() {
        let lines = Value::from(p.secret_lines.clone()).py_str();
        let why = format!(
            "lines {lines} of {} still look like secrets to the rules or to gitleaks; edit the file and upload it again",
            p.path
        );
        return Some((why, false));
    }
    if let Some(why) = &p.unchecked {
        let why = format!("gitleaks couldn't look for secrets in it ({why}), so it isn't uploaded");
        return Some((why, true));
    }
    // Nobody looks at these before they are sent, so a pass that should have run has to have run.
    if how.auto
        && let Some(Err(why)) = p.model.as_ref().map(|m| &m.ran)
        && model::ready(env)
    {
        return Some((format!("the privacy model didn't run ({why})"), false));
    }
    if p.text_bytes > pictures::MAX_TEXT || p.bytes > pictures::MAX_UPLOAD {
        let (is, most) = (p.text_bytes as f64 / 1e6, pictures::MAX_TEXT >> 20);
        return Some((
            format!("it's {is:.0} MB of text after cleaning, and the site takes traces up to {most} MB"),
            false,
        ));
    }
    if let Some(why) = p.not_a_session {
        return Some((format!("this doesn't read like an agent session: {why}"), false));
    }
    let folder = p.folder.as_deref().filter(|f| !f.is_empty())?;
    if folder_allowed(env, Some(folder), &choice) || how.force {
        return None;
    }
    let excluded = choice.exclude.iter().any(|x| folder_matches(env, folder, x));
    let why = if excluded { "is excluded by" } else { "isn't one of the folders you included in" };
    let folder = short(env, Some(folder));
    Some((format!("{folder} {why} your folder settings (use --force to upload anyway)"), false))
}

/// A title and notes are read by everybody too. Why these can't be sent, if they can't.
fn words_with_secrets(env: &Env, title: &str, notes: &str) -> Option<String> {
    let found = |text: &str| {
        if unicode::strip(text).is_empty() {
            return Ok(false);
        }
        if !scan_secrets(text).map_err(|e| e.to_string())?.is_empty() {
            return Ok(true);
        }
        let Some(g) = gitleaks::ready(env, &mut |_| {})? else { return Ok(false) };
        let row = dumps(&dict! { "content" => text }.into(), Style::PLAIN);
        g.hits(&row).map(|h| !h.is_empty()).map_err(|e| e.to_string())
    };
    for (what, text) in [("title", title), ("notes", notes)] {
        match found(text) {
            Ok(false) => {}
            Ok(true) => return Some(format!("the {what} looks like it has a secret in it. Write it without")),
            Err(why) => return Some(format!("the {what} couldn't be looked through for secrets ({why})")),
        }
    }
    None
}

/// Whether something came of it. The rest of what is in a result is as the Python's --json has it.
#[must_use]
pub fn uploaded(r: &Map) -> bool {
    r.get("uploaded").is_some_and(Value::truthy)
}

fn text<'a>(r: &'a Map, key: &str) -> Option<&'a str> {
    r.get(key).and_then(Value::as_str)
}

fn s(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Clean and upload one session as a private draft, and with how.publish make it public right after. tell hears what
/// was done, progress what takes long.
pub fn upload_one(
    env: &Env,
    target: &str,
    how: &How,
    tell: &mut dyn FnMut(&str),
    progress: &mut dyn FnMut(&str),
) -> Done<Map> {
    if how.interactive && how.model.is_none() {
        offer_model(env)?;
    }
    let p = prepare(env, target, how.model, how.include_sub, None, how.images, progress)?;
    progress("");
    let mut res = dict! {
        "path" => p.path.as_str(), "source" => p.source.as_str(), "harness" => p.harness.as_str(),
        "replaced" => p.replaced.clone(), "folder" => p.folder.clone(), "uploaded" => false, "images" => p.images,
        "image_dir" => p.image_dir.clone(),
    };
    let mut kinds: Vec<(&String, i64)> = p.replaced.iter().map(|(k, n)| (k, n.as_i64().unwrap_or(0))).collect();
    kinds.sort();
    let kinds: Vec<String> = kinds.into_iter().map(|(k, n)| format!("{k} {n}")).collect();
    let kinds = if kinds.is_empty() { "nothing".into() } else { kinds.join(", ") };
    tell(&format!("Cleaned {} messages ({}). Replaced: {kinds}", p.messages, plain(&p.harness)));
    tell(&format!("The cleaned copy is at {}", p.path));
    res.insert("model".into(), p.cleaned_by.clone().into());
    match p.model.as_ref().map(|m| &m.ran) {
        Some(Ok(r)) => {
            res.insert("unsure".into(), r.unsure.len().into());
            let look = if r.unsure.is_empty() {
                String::new()
            } else {
                let at = p.review.as_deref().unwrap_or_default();
                format!(" It tagged {} it wasn't sure of and left them in: see \"unsure\" in {at}", r.unsure.len())
            };
            tell(&format!("The privacy model replaced {} more value{}.{look}", r.replaced, s(r.replaced)));
        }
        Some(Err(why)) => {
            res.insert("model_skipped".into(), why.as_str().into());
            tell(&format!("The privacy model didn't run ({why}), so names may still be in it."));
        }
        None => {}
    }
    if let Some(g) = p.gitleaks.as_ref().filter(|g| !g.at("ran").truthy()) {
        let why = g.at("why").py_str();
        res.insert("gitleaks_skipped".into(), why.as_str().into());
        tell(&format!("gitleaks didn't run ({why})."));
    }
    if let Some(r) = &p.review {
        res.insert("review".into(), r.as_str().into());
    }
    if p.images > 0 {
        let left = if p.left_out > 0 { format!(" ({} more left out)", p.left_out) } else { String::new() };
        let dir = p.image_dir.as_deref().unwrap_or("None");
        let look = "Look at each one. Delete a file to leave that picture out, or pass --no-images.";
        tell(&format!("Its {} picture{}: {dir}{left}. {look}", p.images, s(p.images)));
    }
    let stop = |mut res: Map, why: &str| {
        res.insert("stopped".into(), why.into());
        Ok(res)
    };
    if let Some((why, later)) = refusal(env, &p, how) {
        if later && how.auto {
            return Err(Stop::Site { status: 0, message: why });
        }
        return stop(res, &why);
    }
    if !how.interactive && !how.yes {
        let what = if how.publish { " and publish it" } else { " as a private draft" };
        return stop(res, &format!("read the file, then run again with --yes to upload it{what}"));
    }
    let title = match how.title.as_deref().filter(|t| !t.is_empty()) {
        Some(t) => t.to_owned(),
        None if how.interactive => {
            Some(ask(&format!("Title [{}]: ", plain(&p.title)))).filter(|t| !t.is_empty()).unwrap_or(p.title)
        }
        None => p.title,
    };
    let title = unicode::strip(&title);
    if unicode::len(title) < 4 {
        return stop(res, "give it a title of a few words with --title");
    }
    let title = unicode::head(title, 120);
    if let Some(why) = words_with_secrets(env, title, &how.notes) {
        return stop(res, &why);
    }
    let draft = Draft {
        content: &p.text,
        title,
        notes: &how.notes,
        outcome: how.outcome,
        anonymous: how.anonymous,
        auto: how.auto,
    };
    let (id, link) = save_draft(&how.site, &how.token, &draft)?;
    remind::uploaded(env, &p.source);
    res.insert("uploaded".into(), true.into());
    res.extend(dict! {
        "id" => id.clone(), "review_url" => link.as_str(), "title" => title, "anonymous" => how.anonymous,
        "turns" => p.turns, "tokens" => p.text_bytes / 4,
    });
    if how.publish {
        // the draft is there either way: a publish that fails leaves it for the person
        match site::publish(&how.site, &how.token, &id, how.anonymous) {
            Ok((url, _)) => res.extend(dict! { "published" => true, "url" => url }),
            Err(why) => drop(res.insert("not_published".into(), why.to_string().into())),
        }
    }
    record(env, &res);
    let gone = "It went up anonymously: it isn't tied to your account, and you can't delete it.";
    if let Some(url) = text(&res, "url") {
        tell(&format!("Published: {url}"));
        if how.anonymous {
            tell(gone);
        }
        return Ok(res);
    }
    tell(&format!("Saved as private draft {}: {link}", id.py_str()));
    if let Some(why) = text(&res, "not_published") {
        tell(&format!("It wasn't published: {why}"));
    }
    if how.anonymous {
        tell(
            "It's set to be published anonymously: once it's public it isn't tied to your account, and you can't \
             delete it.",
        );
    }
    Ok(res)
}

/// Keep a line on this machine for each upload, so that what has left it can always be seen (ct log).
fn record(env: &Env, r: &Map) {
    use std::io::Write;
    let of = |k: &str| r.get(k).cloned().unwrap_or(Value::Null);
    let line = dict! {
        "time" => crate::listing::now() as i64, "session" => of("source"), "draft" => of("id"),
        "url" => of("review_url"), "title" => of("title"), "published" => of("url"), "replaced" => of("replaced"),
        "model" => of("model"), "pictures" => of("images"), "anonymous" => of("anonymous").truthy(),
    };
    let dir = env.config_dir();
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let line = dumps(&line.into(), Style::ASCII) + "\n";
    let kept = std::fs::create_dir_all(&dir)
        .and_then(|()| options.open(dir.join("uploads.jsonl")))
        .and_then(|mut f| f.write_all(line.as_bytes()));
    if let Err(e) = kept {
        eprintln!("The upload couldn't be noted for `ct log` ({e}).");
    }
}

/// Once, at the keyboard, before the first upload: put the privacy model in, unless the person chose to go without
/// (ct model skip). A model of the torch kind is gigabytes, so that one is asked about.
fn offer_model(env: &Env) -> Done<()> {
    let mut cfg = Config::load(env);
    if model::ready(env) || cfg.get("model_asked").truthy() || !at_keyboard() {
        return Ok(());
    }
    cfg.set("model_asked", true);
    cfg.save(env)?;
    let name = model::chosen(env);
    let Ok(plan) = model::plan(env, &name) else { return Ok(()) };
    let size = model::size(&plan);
    if plan.kind == model::Kind::Torch {
        say!(
            "The rules catch keys, emails and phone numbers. A privacy model can also read each session,\n\
             on this machine, and replace the names and addresses it finds.\n\
             It's a one-time download of about {size} ({name} and the libraries it runs on).\n\
             It's slow without a graphics card."
        );
        let said = ask("Install it now? [Y/n] ").to_lowercase();
        if !said.is_empty() && !said.starts_with('y') {
            say!("Skipped. `ct model install` adds it later.");
            return Ok(());
        }
    } else {
        say!(
            "Installing the privacy model (one time, about {size} on disk).\n\
             It runs on this machine and replaces names and addresses, which the pattern rules miss."
        );
    }
    if !model::install(env, &mut |what| say!("{what}")) {
        say!(
            "Continuing with the pattern rules only, which miss names and addresses.\n\
             To add the model later: ct model install"
        );
    }
    Ok(())
}

/// "a, b and c"
#[must_use]
pub fn and(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [all @ .., last] => format!("{} and {last}", all.join(", ")),
    }
}

/// At the keyboard, once drafts are saved: offer to publish them now. Only a typed yes publishes.
pub fn ask_to_publish(how: &How, results: &mut [Map]) {
    let drafts: Vec<&mut Map> = results.iter_mut().filter(|r| uploaded(r) && text(r, "url").is_none()).collect();
    if drafts.is_empty() {
        return;
    }
    let (all, one) = (drafts.len(), drafts.len() == 1);
    let anon = drafts.iter().filter(|r| r.get("anonymous").is_some_and(Value::truthy)).count();
    let these = if one { "it".into() } else { format!("these {all}") };
    let become_ = if one { "It becomes" } else { "They become" };
    let mut q =
        format!("Publish {these} now? {become_} public domain, and copies people download can't be pulled back. ");
    if anon > 0 {
        let go = if one {
            "It goes".into()
        } else if anon == all {
            "They go".into()
        } else {
            format!("{anon} of them go{}", if anon == 1 { "es" } else { "" })
        };
        let them = if anon == 1 { "it" } else { "them" };
        q += &format!("{go} up anonymously, so you can't delete {them} later. ");
    }
    let keep = if one { "it as a private draft" } else { "them as private drafts" };
    if ask(&format!("{q}Type yes to publish, or press enter to keep {keep}: ")).to_lowercase() != "yes" {
        return;
    }
    for r in drafts {
        let id = r.get("id").cloned().unwrap_or(Value::Null);
        match site::publish(&how.site, &how.token, &id, r.get("anonymous").is_some_and(Value::truthy)) {
            Ok((url, _)) => {
                say!("Published: {url}");
                r.extend(dict! { "published" => true, "url" => url });
            }
            Err(why) => {
                r.insert("not_published".into(), why.to_string().into());
                say!("Not published: draft {}: {why}", id.py_str());
                if matches!(why, Stop::Site { status: 429, .. }) {
                    break; // the rest would get the same answer
                }
            }
        }
    }
}

/// What to say once uploads are done: thanks, what is public now, and what is still a draft.
#[must_use]
pub fn after_words(results: &[Map]) -> String {
    let done: Vec<&Map> = results.iter().filter(|r| uploaded(r)).collect();
    if done.is_empty() {
        return String::new();
    }
    let n = |r: &Map, k: &str| r.get(k).and_then(Value::as_i64).and_then(|n| u64::try_from(n).ok()).unwrap_or(0);
    let shared: Vec<(u64, u64)> = done.iter().map(|r| (n(r, "turns"), n(r, "tokens"))).collect();
    let mut out = vec![thanks(&shared)];
    let id = |r: &&&Map| r.get("id").map(Value::py_str).unwrap_or_default();
    let drafts: Vec<String> = done.iter().filter(|r| text(r, "url").is_none()).map(|r| id(&r)).collect();
    let public = done.len() - drafts.len();
    if public > 0 && !drafts.is_empty() {
        out.push(format!("{public} {} public now.", if public == 1 { "is" } else { "are" }));
    }
    if !drafts.is_empty() {
        let one = drafts.len() == 1;
        let lead = match (public, one) {
            (0, true) => "It is a private draft for now".into(),
            (0, false) => "They are private drafts for now".into(),
            (_, true) => "1 is still a private draft".into(),
            (_, false) => format!("{} are still private drafts", drafts.len()),
        };
        let from = if one { "it from its link" } else { "them from their links" };
        let more = if drafts.len() > 3 { " ..." } else { "" };
        let ids = drafts[..drafts.len().min(3)].join(" ");
        out.push(format!(
            "{lead}. Publish {from}, or with `ct publish {ids}{more}`. A draft that isn't published is deleted after \
             {DRAFT_DAYS} days."
        ));
    }
    out.join("\n")
}

/// "3-8" is sessions 3 to 8 of the list, unless a file is called that.
pub fn expand_targets(targets: &[String]) -> Done<Vec<String>> {
    let mut out = vec![];
    for t in targets {
        let number = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<u64>().ok()).flatten();
        let range = t.split_once('-').and_then(|(a, b)| Some((number(a)?, number(b)?)));
        match range.filter(|_| !Path::new(t).exists()) {
            None => out.push(t.clone()),
            Some((a, b)) if a > b => {
                return Err(format!("{t} isn't a range: put the smaller number first, like {b}-{a}.").into());
            }
            Some((a, b)) if b - a >= 100_000 => return Err(format!("{t} is more sessions than there can be.").into()),
            Some((a, b)) => out.extend((a..=b).map(|n| n.to_string())),
        }
    }
    Ok(out)
}

/// List rows for sessions someone named, so that several can be shown before they are uploaded.
pub fn rows_for(env: &Env, targets: &[String], include_sub: bool) -> Done<Vec<Row>> {
    let cache = Cache::load(env);
    let known = discover(env, true, false).sessions;
    let mut rows = vec![];
    for t in targets {
        let path = resolve(env, t, include_sub)?;
        let known = known.iter().find(|s| s.path == path);
        let (harness, modified, bytes) = match known {
            Some(s) => (s.harness, s.modified, s.size),
            None => {
                let on_disk = std::fs::metadata(sqlite::split_ref(&path).0);
                let m = on_disk.map_err(|_| format!("There's no file {path}."))?;
                let at = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
                ("file", at.map_or(0.0, |t| t.as_secs_f64()), m.len())
            }
        };
        let info = info(&path, true, &cache);
        rows.push(Row { n: t.parse().ok(), harness, path, bytes, info, modified });
    }
    Ok(rows)
}

fn name(r: &Row) -> String {
    let file = || Path::new(&r.path).file_name().map_or_else(|| r.path.clone(), |n| n.to_string_lossy().into_owned());
    r.n.map_or_else(|| plain(&file()), |n| n.to_string())
}

/// Upload several sessions as private drafts, and with how.publish make each public right after. At the keyboard it
/// shows them and asks once, and offers to publish the drafts once they are saved. Returns one result for each.
pub fn upload_batch(env: &Env, rows: &[Row], how: &How, tell: &mut dyn FnMut(&str)) -> Done<Vec<Map>> {
    let asks = how.interactive && !how.yes;
    if how.interactive && how.model.is_none() {
        offer_model(env)?;
    }
    let most = pictures::MAX_TEXT >> 20;
    let not = |r: &Row, why: &str| dict! { "source" => r.path.as_str(), "uploaded" => false, "stopped" => why };
    let too_big = format!("it's over {most} MB of text once cleaned, which is more than the site takes");
    let skip = |r: &Row| r.info.too_big().then_some(too_big.as_str());
    if how.interactive {
        rows.iter().for_each(|r| r.print(env));
        say!("");
        let big: Vec<String> = rows.iter().filter(|r| r.info.too_big()).map(name).collect();
        if !big.is_empty() {
            say!("Leaving out {}: over {most} MB of text once cleaned.", and(&big));
        }
        let todo = rows.len() - big.len();
        if todo == 0 {
            say!("Nothing left to upload.");
            return Ok(rows.iter().map(|r| not(r, &too_big)).collect());
        }
        if asks {
            let what = if todo == 1 {
                "this one as a private draft".into()
            } else {
                format!("these {todo} as private drafts")
            };
            let anon = if how.anonymous { ", set to be published anonymously" } else { "" };
            let said = ask(&format!("Upload {what}{anon}? [Y/n] ")).to_lowercase();
            if !["", "y", "yes"].contains(&said.as_str()) {
                say!("Nothing uploaded.");
                return Ok(rows.iter().map(|r| not(r, skip(r).unwrap_or("you said no"))).collect());
            }
        }
    }
    let each = How { yes: how.yes || how.interactive, include_sub: true, interactive: false, ..how.clone() };
    let mut progress = Progress::new(how.interactive);
    let (mut results, mut full, mut untried) = (vec![], None::<String>, 0);
    for r in rows {
        if let Some(why) = skip(r) {
            results.push(not(r, why));
            continue;
        }
        if let Some(why) = &full {
            untried += 1;
            results.push(not(r, &format!("not tried: {why}")));
            continue;
        }
        let name = name(r);
        let done = upload_one(env, &r.path, &each, &mut |_| {}, &mut |what| {
            progress.show(&if what.is_empty() { format!("{name}: uploading") } else { format!("{name}: {what}") });
        });
        progress.clear();
        let res = done.unwrap_or_else(|why| {
            let mut res = not(r, &why.to_string());
            if let Stop::Site { status, message } = why {
                res.insert("status".into(), i64::from(status).into());
                if status == 429 {
                    full = Some(message); // the site's hourly limit: the rest would only get the same answer
                }
            }
            res
        });
        let title = plain(unicode::head(text(&res, "title").unwrap_or_default(), 50));
        let line = if let Some(url) = text(&res, "url") {
            format!("published  {url}  {title}")
        } else if uploaded(&res) {
            let why = text(&res, "not_published").map(|w| format!("  (not published: {w})")).unwrap_or_default();
            let id = res.get("id").map(Value::py_str).unwrap_or_default();
            format!("draft {id}  {}  {title}{why}", text(&res, "review_url").unwrap_or_default())
        } else {
            format!("not uploaded: {}", text(&res, "stopped").unwrap_or_default())
        };
        tell(&format!("{name:>4}  {line}"));
        results.push(res);
    }
    if full.is_some() {
        tell(&format!(
            "\nThe site stopped taking uploads for now, with {untried} still to go. Run the same command again later: it \
             skips what's already there."
        ));
    }
    if asks {
        ask_to_publish(how, &mut results);
    }
    if results.iter().any(uploaded) {
        tell(&format!("\n{}", after_words(&results)));
    }
    Ok(results)
}
