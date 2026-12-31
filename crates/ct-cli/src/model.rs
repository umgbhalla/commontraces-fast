//! The privacy model: it reads a session after the rules and gitleaks, for names, addresses and the like. It runs on
//! this machine, in a Python of its own in ct's cache folder, which only `ct model install` or the first upload puts there.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use ct_core::dict;
use ct_core::json::{Map, Style, Value, dumps, loads};
use ct_core::model::{Tag, Unsure, model_findings};
use ct_core::redact::{Redactor, text_fields};

use crate::config::Config;
use crate::env::{Env, write_private};

pub const DEFAULT_MODEL: &str = "jonathanli/commontraces-redactor";
const WORKER: &str = include_str!("model_worker.py");
/// The most of what it wasn't sure of that is kept.
const MOST_UNSURE: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Onnx,
    Torch,
}

impl Kind {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Kind::Onnx => "onnx",
            Kind::Torch => "torch",
        }
    }
}

/// How a model is run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub kind: Kind,
    /// Its ONNX file.
    file: Option<String>,
    /// What there is to download.
    bytes: u64,
    /// The one commit that is fetched.
    revision: Option<&'static str>,
}

/// The models whose files are known, so nothing has to be looked up. Ours is fetched at one commit of its repository:
/// what runs here is the version that was tested, and a change to the repository can't swap it for another.
fn known(name: &str) -> Option<Plan> {
    match name {
        DEFAULT_MODEL | "jonathanli/pii-trace-redactor-l6" => Some(Plan {
            kind: Kind::Onnx,
            file: Some("model.small.onnx".into()),
            bytes: 94_780_617,
            revision: Some("b3b3e72a429c14e78947e14bd5f6d1314a08b7a6"),
        }),
        "openai/privacy-filter" => Some(Plan { kind: Kind::Torch, file: None, bytes: 2_669_000_000, revision: None }),
        _ => None,
    }
}

/// The model that is chosen: a Hugging Face repo or a folder.
#[must_use]
pub fn chosen(env: &Env) -> String {
    let set = env.var("COMMONTRACES_PII_MODEL").map(str::to_owned);
    let kept = || Config::load(env).get("model").as_str().filter(|m| !m.is_empty()).map(str::to_owned);
    set.or_else(kept).unwrap_or_else(|| DEFAULT_MODEL.into())
}

/// A repo's files and their sizes. A private one needs your login there.
fn hub_files(env: &Env, name: &str) -> Result<Vec<(String, u64)>, String> {
    let token = env.var("HF_TOKEN").or(env.var("HUGGING_FACE_HUB_TOKEN")).map(str::to_owned).or_else(|| {
        let cache = env.var("XDG_CACHE_HOME").map_or_else(|| Path::new(&env.home).join(".cache"), PathBuf::from);
        let home = env.var("HF_HOME").map_or_else(|| cache.join("huggingface"), PathBuf::from);
        let at = env.var("HF_TOKEN_PATH").map_or_else(|| home.join("token"), PathBuf::from);
        std::fs::read_to_string(at).ok().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty())
    });
    let get = || -> Result<String, ureq::Error> {
        let agent: ureq::Agent =
            ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).build().into();
        let mut ask = agent.get(format!("https://huggingface.co/api/models/{}?blobs=true", quoted(name)));
        if let Some(t) = token {
            ask = ask.header("Authorization", format!("Bearer {t}"));
        }
        ask.call()?.body_mut().read_to_string()
    };
    let said = get().map_err(|e| {
        format!(
            "couldn't look up {name} on Hugging Face ({e}). A private repo needs your login there: `hf auth login`, or \
             set HF_TOKEN"
        )
    })?;
    let said = loads(&said).map_err(|e| format!("couldn't look up {name} on Hugging Face ({e})"))?;
    let one = |f: &Value| Some((f.at("rfilename").as_str()?.to_owned(), f.at("size").as_i64().unwrap_or(0) as u64));
    Ok(said.at("siblings").as_list().unwrap_or_default().iter().filter_map(one).collect())
}

/// urllib.parse.quote
fn quoted(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/_.-~".contains(&b) {
            out.push(b.into());
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// How a model is run. A repo with an ONNX file and no torch weights is read with onnxruntime, any other with torch.
/// What was looked up is kept.
pub fn plan(env: &Env, name: &str) -> Result<Plan, String> {
    if let Some(p) = known(name) {
        return Ok(p);
    }
    let kept = env.cache_dir().join("models.json");
    let mut seen = match std::fs::read_to_string(&kept).ok().and_then(|t| loads(&t).ok()) {
        Some(Value::Dict(d)) => d,
        _ => Map::new(),
    };
    let local = Path::new(name).is_dir();
    if let Some(p) = seen.get(name).filter(|_| !local) {
        let kind = if p.at("kind").is("onnx") { Kind::Onnx } else { Kind::Torch };
        let bytes = p.at("bytes").as_i64().unwrap_or(0) as u64;
        return Ok(Plan { kind, file: p.at("file").as_str().map(str::to_owned), bytes, revision: None });
    }
    let files = if local {
        let all = std::fs::read_dir(name).map_err(|e| format!("couldn't read {name}: {e}"))?;
        let one =
            |e: std::fs::DirEntry| Some((e.file_name().into_string().ok()?, std::fs::metadata(e.path()).ok()?.len()));
        all.flatten().filter_map(one).collect()
    } else {
        hub_files(env, name)?
    };
    let of = |f: &str| files.iter().find(|x| x.0 == f);
    let mut others: Vec<_> = files.iter().filter(|f| f.0.ends_with(".onnx") && !f.0.contains('/')).collect();
    others.sort();
    let onnx = ["model.int8.onnx", "model_quantized.onnx", "model.onnx"].into_iter().find_map(of);
    let onnx = onnx.or(others.first().copied());
    let weights = ["model.safetensors", "pytorch_model.bin"].into_iter().find_map(of);
    let made = match (onnx, weights, of("tokenizer.json")) {
        (Some(o), None, Some(t)) => {
            Plan { kind: Kind::Onnx, file: Some(o.0.clone()), bytes: o.1 + t.1, revision: None }
        }
        _ => Plan { kind: Kind::Torch, file: None, bytes: weights.map_or(0, |w| w.1), revision: None },
    };
    if !local {
        let row = dict! { "kind" => made.kind.name(), "file" => made.file.clone(), "bytes" => made.bytes as usize };
        seen.insert(name.into(), row.into());
        let text = dumps(&seen.into(), Style::ASCII);
        let _ = env.make_cache_dir().and_then(|_| write_private(&kept, text.as_bytes()));
    }
    Ok(made)
}

/// Roughly what an install downloads, in words.
#[must_use]
pub fn size(p: &Plan) -> String {
    let total = (p.bytes + if p.kind == Kind::Torch { 1_100_000_000 } else { 170_000_000 }) as f64;
    if total >= 1.5e9 {
        format!("{} GB", (total / 1e9).round_ties_even())
    } else {
        format!("{} MB", ((total / 1e8).round_ties_even() * 100.0).max(100.0))
    }
}

/// The score from which a tag is replaced. openai/privacy-filter flags a lot of harmless text, so it has to be surer.
pub fn cutoff(env: &Env) -> Result<f64, String> {
    if let Some(set) = env.var("COMMONTRACES_PII_CUTOFF") {
        return set.trim().parse().map_err(|_| format!("COMMONTRACES_PII_CUTOFF isn't a number: {set}"));
    }
    Ok(if plan(env, &chosen(env)).is_ok_and(|p| p.kind == Kind::Onnx) { 0.5 } else { 0.85 })
}

/// The model's own Python.
#[must_use]
pub fn folder(env: &Env) -> PathBuf {
    env.cache_dir().join("model-env")
}

fn python(env: &Env) -> PathBuf {
    folder(env).join(if cfg!(windows) { "Scripts/python.exe" } else { "bin/python" })
}

/// Its Python, when what is installed there can run a model of this kind.
#[must_use]
pub fn installed(env: &Env, p: &Plan) -> Option<PathBuf> {
    let kinds = std::fs::read_to_string(folder(env).join("kinds")).ok()?;
    kinds.split_whitespace().any(|k| k == p.kind.name()).then(|| python(env)).filter(|p| p.exists())
}

/// Whether the chosen model can run now.
#[must_use]
pub fn ready(env: &Env) -> bool {
    plan(env, &chosen(env)).is_ok_and(|p| installed(env, &p).is_some())
}

/// What the pass with the model did.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub name: String,
    pub ran: Result<Ran, String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ran {
    pub replaced: usize,
    /// What it tagged and ct left in: what a person or their agent should look at.
    pub unsure: Vec<Unsure>,
}

impl Report {
    #[must_use]
    pub fn json(&self) -> Map {
        match &self.ran {
            Err(why) => dict! { "name" => self.name.as_str(), "ran" => false, "why" => why.as_str() },
            Ok(r) => {
                let one = |u: &Unsure| {
                    Value::from(dict! {
                        "text" => u.text.as_str(), "label" => u.label.as_str(), "score" => u.score, "times" => u.times,
                        "why" => u.why.as_str(),
                    })
                };
                let unsure: Vec<Value> = r.unsure.iter().map(one).collect();
                dict! { "name" => self.name.as_str(), "ran" => true, "replaced" => r.replaced, "unsure" => unsure }
            }
        }
    }
}

/// The third pass over a session. want: Some(true) and it must run, Some(false) and it mustn't, None and it runs if
/// it's installed. An error only when it must run and can't.
pub fn step(
    env: &Env,
    red: &mut Redactor,
    text: &mut String,
    want: Option<bool>,
    say: &mut dyn FnMut(&str),
) -> Result<Report, String> {
    let name = chosen(env);
    if want == Some(false) {
        return Ok(Report { name, ran: Err("it was turned off for this run".into()) });
    }
    let mut run = || {
        let tags = tags(env, &name, text, say)?;
        let found = model_findings(text, &tags, cutoff(env)?).map_err(|e| e.to_string())?;
        let before = red.replaced().len();
        if let Some(new) = red.apply_values(text, &found.sure, "privacy-filter", false).map_err(|e| e.to_string())? {
            *text = new;
        }
        let mut unsure = found.unsure;
        unsure.truncate(MOST_UNSURE);
        Ok(Ran { replaced: red.replaced().len() - before, unsure })
    };
    match run() {
        Err(why) if want == Some(true) => Err(format!("The privacy model ({name}) couldn't run: {why}")),
        ran => Ok(Report { name, ran }),
    }
}

/// What the model tags in a trace. It reads one piece of text at a time, with none of the file's keys, ids and roles.
fn tags(env: &Env, name: &str, text: &str, say: &mut dyn FnMut(&str)) -> Result<Vec<Tag>, String> {
    let plan = plan(env, name)?;
    let py = installed(env, &plan).ok_or("it isn't installed: `ct model install` adds it")?;
    let texts: Vec<String> =
        text_fields(text, false).map_err(|e| e.to_string())?.1.into_iter().map(|f| f.text).collect();
    let how = dict! { "kind" => plan.kind.name(), "file" => plan.file.clone(), "revision" => plan.revision };
    let ask = dict! { "model" => name, "plan" => how, "texts" => texts.clone() };
    let said = run(&py, &dumps(&ask.into(), Style::ASCII), say)?;
    let found = loads(&said).map_err(|_| "the model gave no answer".to_owned())?;
    let mut tags = vec![];
    // a text's characters are counted once, for all of the tags in it
    let mut at: (usize, Vec<usize>) = (usize::MAX, vec![]);
    for t in found.as_list().ok_or("the model gave no answer")? {
        let n = |k: &str| t.at(k).as_i64().and_then(|n| usize::try_from(n).ok());
        let one = || {
            let (field, start, end) = (n("field")?, n("start")?, n("end")?);
            let text = texts.get(field)?;
            if at.0 != field {
                at = (field, text.char_indices().map(|c| c.0).chain([text.len()]).collect());
            }
            let value = text.get(*at.1.get(start)?..*at.1.get(end)?)?;
            Some(Tag { text: value.into(), label: t.at("label").as_str()?.into(), score: t.at("score").as_f64()? })
        };
        let mut one = one;
        tags.push(one().ok_or("the model's answer can't be read")?);
    }
    Ok(tags)
}

/// Run the worker on one question. say hears how far it is.
fn run(py: &Path, ask: &str, say: &mut dyn FnMut(&str)) -> Result<String, String> {
    let mut child = Command::new(py)
        .args(["-I", "-X", "utf8", "-c", WORKER])
        .envs([
            ("TRANSFORMERS_VERBOSITY", "error"),
            ("HF_HUB_DISABLE_PROGRESS_BARS", "1"),
            ("TOKENIZERS_PARALLELISM", "false"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("its Python couldn't be started ({e})"))?;
    let (Some(mut to), Some(mut from), Some(notes)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err("its Python couldn't be started".into());
    };
    let (mut last, mut answer) = (String::new(), String::new());
    let began = std::time::Instant::now();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let _ = to.write_all(ask.as_bytes()); // one that has stopped says why itself
        });
        scope.spawn(|| {
            let _ = from.read_to_string(&mut answer);
        });
        let mut first: Option<(f64, f64)> = None;
        for line in BufReader::new(notes).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line);
            let far = line.strip_prefix("@progress ").and_then(|l| l.split_once(' '));
            if let Some((Ok(done), Ok(all))) = far.map(|(a, b)| (a.parse::<f64>(), b.trim().parse::<f64>())) {
                let now = began.elapsed().as_secs_f64();
                let (was, at) = *first.get_or_insert((done, now));
                let left = (all - done) * (now - at) / (done - was).max(1.0);
                let still = if now - at >= 5.0 && left > 45.0 {
                    format!(", about {} min to go", (left / 60.0).round().max(1.0))
                } else {
                    String::new()
                };
                say(&format!("privacy model: {}%{still}", (100.0 * done / all.max(1.0)).floor()));
            } else if !line.trim().is_empty() {
                last = line.trim().chars().take(300).collect();
            }
        }
    });
    let ended = child.wait().map_err(|e| format!("the model stopped with an error ({e})"))?;
    if ended.success() {
        return Ok(answer);
    }
    Err(format!("the model stopped with an error{}{last}", if last.is_empty() { "" } else { ": " }))
}

/// A program on PATH.
fn which(env: &Env, name: &str) -> Option<PathBuf> {
    let name = if cfg!(windows) { format!("{name}.exe") } else { name.into() };
    std::env::split_paths(env.var("PATH")?).map(|d| d.join(&name)).find(|p| p.is_file())
}

/// Put the libraries the chosen model runs on in a folder of their own, then fetch the model. say hears each step,
/// and why it didn't work.
pub fn install(env: &Env, say: &mut dyn FnMut(&str)) -> bool {
    match put_in(env, say) {
        Ok(()) => true,
        Err(why) => {
            say(&capital(&why));
            false
        }
    }
}

/// With its first letter large.
#[must_use]
pub fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

fn put_in(env: &Env, say: &mut dyn FnMut(&str)) -> Result<(), String> {
    let name = chosen(env);
    let plan = plan(env, &name)?;
    env.make_cache_dir().map_err(|e| format!("{} couldn't be made ({e})", env.cache_dir().display()))?;
    let (dir, py) = (folder(env).to_string_lossy().into_owned(), python(env).to_string_lossy().into_owned());
    let uv = which(env, "uv").map(|p| p.to_string_lossy().into_owned());
    let strings = |all: &[&str]| all.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
    let pip = |what: &[&str]| {
        let mut c = match &uv {
            Some(uv) => strings(&[uv, "pip", "install", "--quiet", "--python", &py]),
            None => strings(&[&py, "-m", "pip", "install", "--quiet"]),
        };
        c.extend(strings(what));
        c
    };
    let mut steps = vec![];
    if !Path::new(&py).exists() {
        steps.push(match &uv {
            Some(uv) => strings(&[uv, "venv", "--quiet", &dir]),
            None => {
                let found = which(env, "python3").or_else(|| which(env, "python"));
                let found = found.ok_or(
                    "the privacy model needs uv (https://docs.astral.sh/uv) or Python 3.10 or newer, and neither is here",
                )?;
                strings(&[&found.to_string_lossy(), "-m", "venv", &dir])
            }
        });
    }
    let libraries = if plan.kind == Kind::Torch {
        // Linux's usual torch brings gigabytes of graphics-card libraries; the CPU build is far smaller.
        let small = cfg!(target_os = "linux") && env.var("COMMONTRACES_GPU").is_none();
        let from: &[&str] = &["torch", "--index-url", "https://download.pytorch.org/whl/cpu"];
        steps.extend([pip(if small { from } else { &from[..1] }), pip(&["transformers"])]);
        "transformers and torch"
    } else {
        steps.push(pip(&["onnxruntime", "tokenizers<1", "numpy", "huggingface_hub"]));
        "onnxruntime and tokenizers"
    };
    say(&format!("Installing {libraries} into {dir}…"));
    for step in steps {
        let mut c = Command::new(&step[0]);
        c.args(&step[1..]).stdin(Stdio::null()).stdout(Stdio::null());
        if !c.status().is_ok_and(|s| s.success()) {
            let has_pip = || {
                let mut c = Command::new(&py);
                c.args(["-m", "pip", "--version"]).stdout(Stdio::null()).stderr(Stdio::null());
                c.status().is_ok_and(|s| s.success())
            };
            let mut why = format!("that didn't work: {}", step.join(" "));
            if uv.is_none() && !has_pip() {
                let _ = std::fs::remove_dir_all(&dir); // a folder with no pip in it would fail the same way next time
                why += "\nThis Python has no pip to install the model's libraries with. Install uv \
                        (https://docs.astral.sh/uv), or on Debian and Ubuntu run `sudo apt install python3-venv`. Then run \
                        `ct model install` again.";
            }
            return Err(why);
        }
    }
    let kinds = folder(env).join("kinds");
    let mut all: Vec<String> =
        std::fs::read_to_string(&kinds).unwrap_or_default().split_whitespace().map(str::to_owned).collect();
    if !all.iter().any(|k| k == plan.kind.name()) {
        all.push(plan.kind.name().into());
    }
    std::fs::write(&kinds, all.join(" ")).map_err(|e| format!("{} couldn't be written ({e})", kinds.display()))?;
    say(&format!("Fetching {name}…"));
    let first = "A first line to read, so the model is on this machine before the first upload.";
    tags(env, &name, first, &mut |_| {})
        .map(drop)
        .map_err(|e| format!("the packages are in, but the model couldn't be loaded: {e}"))
}

/// Take its Python out. What Hugging Face's own cache holds stays.
pub fn remove(env: &Env) -> Result<(), String> {
    match std::fs::remove_dir_all(folder(env)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{} couldn't be removed ({e})", folder(env).display()))
        }
        _ => Ok(()),
    }
}
