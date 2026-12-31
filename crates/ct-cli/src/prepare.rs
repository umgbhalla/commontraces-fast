//! Cleaning from the command line: a session becomes a file to read and edit, with its pictures and a note of what was
//! done beside it. That file, as it is then, is what an upload sends.

use std::path::Path;

use ct_core::json::{Map, Style, Value, dumps, loads};
use ct_core::redact::{Redactor, Replaced, scan_secrets, unsafe_value};
use ct_core::rules::Kind;
use ct_core::{convert, dict, pictures, trace, unicode};

use crate::env::{Env, only_yours, write_private};
use crate::folders::absolute;
use crate::listing::{Cache, resolve};
use crate::out::{Done, Stop, plain};
use crate::prep::{Pass, prep};
use crate::sources::session_folder;
use crate::{gitleaks, model};

/// A session cleaned into a file.
#[derive(Debug)]
pub struct Prepared {
    pub path: String,
    /// The session it is from.
    pub source: String,
    pub harness: String,
    /// How many places each kind of value was taken out of.
    pub replaced: Map,
    pub secret_lines: Vec<usize>,
    pub model: Option<model::Report>,
    /// The line of the cleaned file that each thing the model wasn't sure of is on first.
    lines: Vec<Option<usize>>,
    pub gitleaks: Option<Value>,
    /// Why gitleaks couldn't read it. Then it may not leave this machine.
    pub unchecked: Option<String>,
    pub cleaned_by: Option<String>,
    pub review: Option<String>,
    pub messages: usize,
    pub bytes: usize,
    pub text_bytes: usize,
    pub title: String,
    pub folder: Option<String>,
    pub images: usize,
    pub image_dir: Option<String>,
    pub left_out: usize,
    pub turns: usize,
    pub not_a_session: Option<&'static str>,
    /// What an upload sends.
    pub text: String,
    /// The values that were taken out. Only for the person at the keyboard.
    pub redacted: Vec<Replaced>,
}

impl Prepared {
    fn model_json(&self) -> Option<Map> {
        let mut d = self.model.as_ref()?.json();
        if let Some(Value::List(unsure)) = d.get_mut("unsure") {
            for (u, line) in unsure.iter_mut().filter_map(Value::as_dict_mut).zip(&self.lines) {
                u.insert("line".into(), (*line).into());
            }
        }
        Some(d)
    }

    /// For a script or an agent: the values that were taken out stay out of it.
    #[must_use]
    pub fn json(&self) -> Map {
        dict! {
            "path" => self.path.as_str(), "source" => self.source.as_str(), "harness" => self.harness.as_str(),
            "replaced" => self.replaced.clone(), "secret_lines" => self.secret_lines.clone(),
            "model" => self.model_json(), "gitleaks" => self.gitleaks.clone().unwrap_or(Value::Null),
            "cleaned_by" => self.cleaned_by.clone(), "review" => self.review.clone(), "messages" => self.messages,
            "bytes" => self.bytes, "text_bytes" => self.text_bytes, "suggested_title" => self.title.as_str(),
            "folder" => self.folder.clone(), "images" => self.images, "image_dir" => self.image_dir.clone(),
            "left_out" => self.left_out, "turns" => self.turns, "tokens" => self.text_bytes / 4,
            "not_a_session" => self.not_a_session,
        }
    }
}

/// What the pass with gitleaks did, as the review file and --json have it.
#[must_use]
pub fn gitleaks_json(p: &Pass) -> Value {
    let head = |ran: bool| dict! { "name" => "gitleaks", "version" => ct_gitleaks::VERSION, "ran" => ran };
    match p {
        Pass::Ran(r) => {
            let mut d = head(true);
            let rules: Vec<&str> = r.rules.iter().map(String::as_str).collect();
            d.extend(dict! { "replaced" => r.replaced, "left" => r.left.clone(), "rules" => rules });
            d.into()
        }
        Pass::Off => {
            let mut d = head(false);
            d.insert("why".into(), "it's turned off (COMMONTRACES_GITLEAKS)".into());
            d.into()
        }
        Pass::Failed(why) => {
            let mut d = head(false);
            d.insert("why".into(), why.as_str().into());
            d.into()
        }
    }
}

const CLEANED: &str = ".cleaned.jsonl";

fn beside(cleaned: &str, what: &str) -> String {
    cleaned.strip_suffix(CLEANED).unwrap_or(cleaned).to_owned() + what
}

/// What a session's cleaned file is called when nobody says.
#[must_use]
pub fn default_name(path: &str) -> String {
    let at = Path::new(path);
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let base = if name(at) == "store.db" {
        at.parent().map(name).unwrap_or_default() // Cursor's cli: the chat's folder names it
    } else if let Some((_, id)) = path.rsplit_once('#') {
        id.to_owned()
    } else {
        at.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    };
    let safe = |c: char| if unicode::is_word(c) || c == '.' || c == '-' { c } else { '_' };
    base.replace(".cleaned", "").chars().map(safe).take(40).collect()
}

fn lost(path: &str, e: &std::io::Error) -> Stop {
    Stop::Said(format!("{path} couldn't be written ({e})"))
}

/// Take a cleaned trace's pictures out into files beside it. Deleting one of them leaves that picture out of the
/// upload. Returns the text that goes in the file, and the folder when there are pictures.
fn pictures_out(text: &str, cleaned: &str) -> Done<(Option<String>, Option<String>)> {
    let folder = beside(cleaned, ".images");
    if let Ok(old) = std::fs::read_dir(&folder) {
        for f in old.flatten().filter(|f| f.file_name().to_str().is_some_and(pictures::is_picture_file)) {
            std::fs::remove_file(f.path()).map_err(|e| lost(&folder, &e))?;
        }
    }
    let Some((bare, files)) = pictures::to_files(text).map_err(|e| e.to_string())? else {
        let _ = std::fs::remove_dir(&folder); // when it is empty
        return Ok((None, None));
    };
    std::fs::create_dir_all(&folder).map_err(|e| lost(&folder, &e))?;
    only_yours(Path::new(&folder), 0o700);
    for f in files {
        write_private(&Path::new(&folder).join(&f.name), &f.bytes).map_err(|e| lost(&folder, &e))?;
    }
    Ok((Some(bare), Some(folder)))
}

/// The reverse: a picture whose file is gone is left out, and the rest are numbered again.
fn pictures_in(text: String, cleaned: &str) -> Done<String> {
    let folder = beside(cleaned, ".images");
    let read = |name: &str| {
        let ours = pictures::is_picture_file(name); // whatever the cleaned file says
        ours.then(|| std::fs::read(Path::new(&folder).join(name)).ok()).flatten()
    };
    Ok(pictures::from_files(&text, read).map_err(|e| e.to_string())?.unwrap_or(text))
}

/// A cleaned file, strictly: what isn't UTF-8 in it is an error.
fn read_cleaned(path: &str) -> Done<String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{path} couldn't be read ({e})"))?;
    let text = String::from_utf8(bytes).map_err(|_| format!("{path} isn't UTF-8 text any more"))?;
    Ok(if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text })
}

fn review_of(cleaned: &str) -> Option<Value> {
    loads(&std::fs::read_to_string(beside(cleaned, ".review.json")).ok()?).ok()
}

/// How a person says what to take out.
fn quoted(path: &str) -> String {
    if path.contains([' ', '\'', '"', '$', '\\']) { format!("'{}'", path.replace('\'', r"'\''")) } else { path.into() }
}

/// Beside a cleaned file, what the cleaning did and what it wasn't sure of, for a person or their agent to check. It
/// holds nothing that isn't in the cleaned file: a value that was taken out is named only by its placeholder.
fn write_review(p: &Prepared) -> Done<String> {
    let mut model = p.model_json().unwrap_or_default();
    let unsure = model.shift_remove("unsure").unwrap_or_else(|| Value::List(vec![]));
    let replaced = |x: &Replaced| {
        Value::from(dict! { "placeholder" => x.placeholder.as_str(), "kind" => x.kind.name(), "times" => x.times })
    };
    let file = quoted(&p.path);
    let next = vec![
        format!("Read {file}. Look hardest at what people typed and at tool output from databases, logs and mail."),
        "Check each entry under unsure: the model tagged it and left it in.".into(),
        format!("ct redact {file} \"text to take out\"   (every place it appears)"),
        "Delete a picture's file to leave that picture out.".into(),
        format!("ct upload {file} --title \"...\" --yes   (a private draft; nothing is public until it's published)"),
    ];
    let d = dict! {
        "about" => "What cleaning did to one session, for you or your agent to check before it is uploaded. Values that \
                    were taken out appear only as their placeholders.",
        "session" => p.source.as_str(), "cleaned" => p.path.as_str(), "pictures" => p.image_dir.clone(),
        "model" => model, "gitleaks" => p.gitleaks.clone().unwrap_or(Value::Null),
        "replaced" => p.redacted.iter().map(replaced).collect::<Vec<Value>>(), "unsure" => unsure,
        "secret_lines" => p.secret_lines.clone(), "next" => next,
    };
    let dest = beside(&p.path, ".review.json");
    let text = dumps(&d.into(), Style::PLAIN.indented(1));
    write_private(Path::new(&dest), text.as_bytes()).map_err(|e| lost(&dest, &e))?;
    Ok(dest)
}

/// Clean one session and write it to a file. A .cleaned.jsonl file is taken as it is, so edits to it are kept.
pub fn prepare(
    env: &Env,
    target: &str,
    use_model: Option<bool>,
    include_sub: bool,
    out: Option<&str>,
    images: bool,
    say: &mut dyn FnMut(&str),
) -> Done<Prepared> {
    let path = resolve(env, target, include_sub)?;
    let mut cache = Cache::load(env);
    let mut p = Prepared {
        path: path.clone(),
        source: path.clone(),
        harness: "cleaned file".into(),
        replaced: Map::new(),
        secret_lines: vec![],
        model: None,
        lines: vec![],
        gitleaks: None,
        unchecked: None,
        cleaned_by: None,
        review: None,
        messages: 0,
        bytes: 0,
        text_bytes: 0,
        title: String::new(),
        folder: None,
        images: 0,
        image_dir: None,
        left_out: 0,
        turns: 0,
        not_a_session: None,
        text: String::new(),
        redacted: vec![],
    };
    let mut on_disk = None;
    let mut left: Vec<usize> = vec![];
    if path.ends_with(CLEANED) && Path::new(&path).exists() {
        p.text = pictures_in(read_cleaned(&path)?, &path)?;
        p.image_dir = Some(beside(&path, ".images")).filter(|d| Path::new(d).is_dir());
        // It was cleaned when it was made, and what was changed since is kept. gitleaks reads it again.
        let by = review_of(&path);
        p.cleaned_by = by
            .as_ref()
            .map(|r| r.at("model"))
            .filter(|m| m.at("ran").truthy())
            .and_then(|m| m.at("name").as_str().map(str::to_owned));
        // The folder it came from still counts after an edit: an excluded one stays excluded.
        if let Some((source, folder)) = cache.made_from(&absolute(env, &path)) {
            (p.source, p.folder) = (source, folder);
        }
        let looked = gitleaks::ready(env, say).and_then(|g| {
            let Some(g) = g else { return Ok(vec![]) };
            Ok(g.hits(&p.text).map_err(|e| e.to_string())?.iter().map(|h| h.line).collect())
        });
        match looked {
            Ok(rows) => left = rows,
            Err(why) => {
                p.gitleaks = Some(gitleaks_json(&Pass::Failed(why.clone())));
                p.unchecked = Some(why);
            }
        }
    } else {
        if !Path::new(crate::sqlite::split_ref(&path).0).exists() {
            return Err(format!("There's no file {path}.").into());
        }
        let c = prep(env, &path, images, use_model, say).map_err(|why| format!("{path}: {why}"))?;
        p.harness = c.harness;
        p.folder = session_folder(&path);
        for f in &c.red.findings {
            let n = p.replaced.entry(f.label.to_lowercase()).or_insert(Value::Int(0));
            *n = Value::Int(n.as_i64().unwrap_or(0) + 1);
        }
        p.redacted = c.red.replaced().cloned().collect();
        p.cleaned_by = c.model.ran.is_ok().then(|| c.model.name.clone());
        p.gitleaks = Some(gitleaks_json(&c.gitleaks));
        if let Pass::Failed(why) = c.gitleaks {
            p.unchecked = Some(why);
        }
        p.model = Some(c.model);
        p.path = match out {
            Some(o) => o.to_owned(),
            None => {
                let dir = env.make_cache_dir().map_err(|e| lost(&env.cache_dir().to_string_lossy(), &e))?;
                dir.join(default_name(&path) + CLEANED).to_string_lossy().into_owned()
            }
        };
        let bare = if p.path.ends_with(CLEANED) {
            let (bare, dir) = pictures_out(&c.text, &p.path)?;
            p.image_dir = dir;
            bare
        } else {
            None
        };
        left = c.left;
        p.text = c.text;
        let text = bare.unwrap_or_else(|| p.text.clone());
        let bytes = ct_core::json::utf8_or_question_marks(&text);
        write_private(Path::new(&p.path), bytes.as_bytes()).map_err(|e| lost(&p.path, &e))?;
        only_yours(Path::new(&p.path), 0o600);
        cache.set_made(absolute(env, &p.path), &path, p.folder.as_deref());
        on_disk = Some(text);
    }
    left.extend(scan_secrets(&p.text).map_err(|e| e.to_string())?.iter().map(|l| l.line));
    left.sort_unstable();
    left.dedup();
    p.secret_lines = left;
    cache.save(env);

    let rows = convert::lines(&p.text, false).map_err(|e| e.to_string())?.unwrap_or_default();
    let msgs: Vec<Map> = rows.into_iter().filter_map(|r| r.at("message").as_dict().cloned()).collect();
    let first = unicode::one_line(trace::first_said(&msgs));
    let title = unicode::strip(&first);
    p.title = title.to_owned();
    if unicode::len(title) > 80 {
        let cut = unicode::head(title, 80); // at a word, not through one
        p.title = cut.rsplit_once(' ').map_or(cut, |c| c.0).trim_end_matches([' ', ',', ';', ':', '.', '-']).to_owned();
    }
    p.messages = msgs.len();
    p.bytes = p.text.len();
    p.text_bytes = p.bytes - pictures::picture_bytes(&msgs);
    p.images = pictures::attachments(&msgs).count();
    p.left_out = msgs.iter().map(|m| pictures::left_out(convert::content(m))).sum();
    p.turns = trace::turns(&msgs);
    p.not_a_session = trace::not_a_session(&trace::session_text(&msgs));
    if p.images == 0 {
        p.image_dir = None;
    }
    if p.path.ends_with(CLEANED) {
        let there = beside(&p.path, ".review.json");
        p.review = match on_disk {
            Some(text) => {
                if let Some(Ok(r)) = p.model.as_ref().map(|m| &m.ran) {
                    let line = |of: &str| text.split('\n').position(|l| l.contains(of)).map(|n| n + 1);
                    p.lines = r.unsure.iter().map(|u| line(&u.text)).collect();
                }
                Some(write_review(&p)?)
            }
            None => Path::new(&there).exists().then_some(there),
        };
    }
    Ok(p)
}

/// One line for each value that was replaced: the placeholder, then what it stood for. A key is cut short: enough to
/// tell which one it is, without the whole key on screen.
#[must_use]
pub fn replaced_lines(items: &[Replaced]) -> Vec<String> {
    let wide = items.iter().map(|x| unicode::len(&x.placeholder)).max().unwrap_or(0);
    let tail = |v: &str, n: usize| v.chars().skip(unicode::len(v).saturating_sub(n)).collect::<String>();
    let one = |x: &Replaced| {
        let v = plain(&unicode::one_line(&x.value));
        let len = unicode::len(&v);
        let shown = match x.kind {
            Kind::Secret if len > 16 => format!("{}…{}", unicode::head(&v, 6), tail(&v, 4)),
            Kind::Secret => format!("{}…", unicode::head(&v, 3)),
            Kind::Pii if len > 70 => format!("{}…", unicode::head(&v, 67)),
            Kind::Pii => v,
        };
        let times = if x.times > 1 { format!("  ({} times)", x.times) } else { String::new() };
        format!("{:wide$}  {shown}{times}", x.placeholder)
    };
    items.iter().map(one).collect()
}

/// What became of one value that was to be taken out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taken {
    Places(usize),
    /// It was left alone, and why.
    Not(&'static str),
}

/// Replace strings everywhere in a cleaned file, the way the cleaning itself does: whole words, inside tool arguments
/// too, with placeholders numbered on from the ones already there.
pub fn redact_file(path: &str, values: &[String], label: &str) -> Done<Vec<(String, Taken)>> {
    let mut text = read_cleaned(path)?;
    let mut red = Redactor::continuing(&text);
    let mut done: Vec<(String, Taken)> = vec![];
    for v in values {
        let v = unicode::strip(v).to_owned();
        let taken = if let Some(why) = unsafe_value(&v) {
            Taken::Not(why)
        } else {
            let new =
                red.apply_values(&text, &[(v.clone(), label.to_owned())], "review", true).map_err(|e| e.to_string())?;
            match new {
                None => Taken::Places(0),
                Some(new) => {
                    text = new;
                    Taken::Places(red.replaced().find(|r| r.value == v).map_or(0, |r| r.times))
                }
            }
        };
        match done.iter_mut().find(|d| d.0 == v) {
            Some(d) => d.1 = taken,
            None => done.push((v, taken)),
        }
    }
    write_private(Path::new(path), text.as_bytes()).map_err(|e| lost(path, &e))?;
    only_yours(Path::new(path), 0o600);
    Ok(done)
}
