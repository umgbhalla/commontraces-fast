//! ct list: the sessions on this machine as rows, newest first, and what is remembered about each between runs.

use std::collections::{BTreeMap, HashMap};
use std::io::BufRead;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ct_core::json::{Map, Style, Value, dumps, loads};
use ct_core::redact::Redactor;
use ct_core::slim::Slim;
use ct_core::{dict, pictures, trace, unicode};

use crate::args::{ListArgs, Narrow};
use crate::config::{Choice, Config};
use crate::env::{Env, write_private};
use crate::folders::{folder_allowed, folder_arg, folder_matches};
use crate::guard::{safely, trip};
use crate::out::{Done, Progress, Stop, json, json_lines, plain};
use crate::sources::{Session, age, agent_matches, discover, parse_when, session_folder, sources};
use crate::viewer::session::{Title, label};
use crate::viewer::tree::{Change, each};
use crate::viewer::{keeper, work::Msg};
use crate::{prep, say, sqlite};

/// Raised when what is kept about a session changes, so that all of them are read again.
const KEPT: u32 = 3;
/// A session in a file larger than this is read row by row. Whole, it takes some eight times its size in memory.
const WHOLE: u64 = 64 << 20;
/// Then only the ends of a text longer than this are kept.
const ENDS: usize = 4096;
/// Sessions over this size are read one at a time.
const LARGE: u64 = 32 << 20;
/// A session that changes all the time is printed again after this long, with --live.
const AGAIN: Duration = Duration::from_secs(5);

#[must_use]
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// What is remembered between runs, in ct's own cache folder: what was read of each session, which numbers the last
/// list gave them, and which session each cleaned file is from.
#[derive(Debug, Default)]
pub struct Cache {
    all: Map,
    changed: bool,
}

impl Cache {
    fn path(env: &Env) -> std::path::PathBuf {
        env.cache_dir().join("sessions.json")
    }

    #[must_use]
    pub fn load(env: &Env) -> Cache {
        let read = std::fs::read_to_string(Self::path(env)).ok().and_then(|t| loads(&t).ok());
        let all = if let Some(Value::Dict(d)) = read { d } else { Map::new() };
        if all.get("kept").and_then(Value::as_i64) == Some(KEPT.into()) {
            return Cache { all, changed: false };
        }
        Cache { all: dict! { "kept" => i64::from(KEPT) }, changed: false }
    }

    /// Without it everything still works, only slower, so a folder that can't be written is no error.
    pub fn save(&mut self, env: &Env) {
        if std::mem::take(&mut self.changed) {
            let text = dumps(&Value::Dict(self.all.clone()), Style::ASCII);
            let _ = env.make_cache_dir().and_then(|_| write_private(&Self::path(env), text.as_bytes()));
        }
    }

    fn part(&mut self, name: &str) -> &mut Map {
        let part = self.all.entry(name.into()).or_insert(Value::Null);
        if !matches!(part, Value::Dict(_)) {
            *part = Value::Dict(Map::new());
        }
        match part {
            Value::Dict(d) => d,
            _ => unreachable!("it was just made one"),
        }
    }

    /// The sessions as the last list numbered them.
    #[must_use]
    pub fn order(&self) -> Vec<String> {
        let all = self.all.get("order").and_then(Value::as_list).unwrap_or_default();
        all.iter().filter_map(Value::as_str).map(str::to_owned).collect()
    }

    pub fn set_order(&mut self, names: impl Iterator<Item = String>) {
        let order = Value::List(names.map(Value::from).collect());
        if self.all.get("order") != Some(&order) {
            self.all.insert("order".into(), order);
            self.changed = true;
        }
    }

    /// The session and folder that a cleaned file was made from.
    #[must_use]
    pub fn made_from(&self, cleaned: &str) -> Option<(String, Option<String>)> {
        let of = self.all.get("cleaned")?.at(cleaned).as_list()?;
        Some((of.first()?.as_str()?.to_owned(), of.get(1).and_then(Value::as_str).map(str::to_owned)))
    }

    pub fn set_made(&mut self, cleaned: String, source: &str, folder: Option<&str>) {
        self.part("cleaned").insert(cleaned, vec![Value::from(source), folder.into()].into());
        self.changed = true;
    }

    fn info(&self, name: &str) -> Option<Info> {
        Info::read(self.all.get("sessions")?.at(name))
    }

    fn set_info(&mut self, name: &str, info: &Info) {
        if info.bug.is_some() {
            return; // another version may not have it
        }
        self.part("sessions").insert(name.into(), info.write().into());
        self.changed = true;
    }
}

/// What is known about one session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub stamp: String,
    pub folder: Option<String>,
    /// What reading it said. None when nobody has read it.
    pub seen: Option<Seen>,
    /// The bug in ct that kept it from being read.
    pub bug: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Seen {
    /// The first thing the person said, cleaned by the rules as it would be for an upload.
    pub first: String,
    /// None for a session too large to be read for a list.
    pub messages: Option<usize>,
    /// How long it is in the shared format, without its pictures.
    pub cleaned_bytes: Option<usize>,
    pub images: usize,
    pub turns: usize,
    pub unreadable: Option<String>,
}

impl Info {
    fn read(v: &Value) -> Option<Info> {
        let text = |k: &str| v.at(k).as_str().map(str::to_owned);
        let n = |k: &str| v.at(k).as_i64().and_then(|n| usize::try_from(n).ok());
        let seen = text("first").map(|first| Seen {
            first,
            messages: n("messages"),
            cleaned_bytes: n("cleaned_bytes"),
            images: n("images").unwrap_or(0),
            turns: n("turns").unwrap_or(0),
            unreadable: text("unreadable"),
        });
        Some(Info { stamp: text("stamp")?, folder: text("folder"), seen, bug: None })
    }

    fn write(&self) -> Map {
        let mut d = dict! { "stamp" => self.stamp.as_str(), "folder" => self.folder.clone() };
        if let Some(s) = &self.seen {
            d.extend(dict! {
                "first" => s.first.as_str(), "messages" => s.messages, "cleaned_bytes" => s.cleaned_bytes,
                "images" => s.images, "turns" => s.turns,
            });
            if let Some(why) = &s.unreadable {
                d.insert("unreadable".into(), why.as_str().into());
            }
        }
        d
    }

    #[must_use]
    pub fn too_big(&self) -> bool {
        self.seen.as_ref().is_some_and(|s| s.cleaned_bytes.map_or(s.messages.is_none(), |n| n > pictures::MAX_TEXT))
    }
}

/// What a session's file is now, so that a change to it is seen. A database's log counts too.
fn stamp(name: &str) -> String {
    let (path, _) = sqlite::split_ref(name);
    let at = |p: &str| {
        let m = std::fs::metadata(p).ok()?;
        let t = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(format!("{}:{}", m.len(), t.as_nanos()))
    };
    let log = if path.len() == name.len() { None } else { at(&format!("{path}-wal")) };
    [at(path), log].into_iter().flatten().collect::<Vec<_>>().join(" ")
}

fn read(name: &str) -> Seen {
    let size = std::fs::metadata(sqlite::split_ref(name).0).map_or(0, |m| m.len());
    if size > WHOLE && !sqlite::is_database(Path::new(sqlite::split_ref(name).0)) {
        return by_rows(name).unwrap_or_else(|| {
            // one JSON document of this size
            let first = if let Title::Text(t) = label(name, None).title { first_line(&t) } else { String::new() };
            Seen { first, ..Seen::default() }
        });
    }
    match prep::open(name, true) {
        Ok(s) => Seen {
            first: first_line(trace::first_said(&s.msgs)),
            messages: Some(s.msgs.len()),
            cleaned_bytes: Some(unicode::len(&trace::to_sts(
                &s.harness,
                &s.model,
                &pictures::without_pictures(&s.msgs),
                "",
                &prep::random_id(),
            ))),
            images: pictures::attachments(&s.msgs).count(),
            turns: trace::turns(&s.msgs),
            unreadable: None,
        },
        Err(why) => unreadable(&why),
    }
}

fn unreadable(why: &str) -> Seen {
    Seen { messages: Some(0), unreadable: Some(format!("couldn't read it: {why}")), ..Seen::default() }
}

/// The same as from the whole session, for a large file with a row on each line.
fn by_rows(name: &str) -> Option<Seen> {
    trip("rows", name);
    let mut rows = Slim::new(ENDS);
    let mut file = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(name).ok()?);
    let mut line = vec![];
    while file.read_until(b'\n', &mut line).ok()? > 0 {
        if !rows.line(&String::from_utf8_lossy(&line)) {
            return None;
        }
        line.clear();
    }
    let (s, long) = match rows.finish(&prep::random_id()) {
        Ok(found) => found?,
        Err(why) => return Some(unreadable(&why.to_string())),
    };
    Some(Seen {
        first: first_line(trace::first_said(&s.msgs)),
        messages: Some(s.msgs.len()),
        cleaned_bytes: Some(long),
        images: pictures::attachments(&s.msgs).count(),
        turns: trace::turns(&s.msgs),
        unreadable: None,
    })
}

/// The first message is shown to people and to agents, so keys and emails in it are replaced as they would be on
/// upload.
fn first_line(said: &str) -> String {
    let line = unicode::one_line(said);
    let line = Redactor::new().apply_rules(unicode::head(unicode::strip(&line), 400), "");
    unicode::head(&line, 100).to_owned()
}

/// What is known about a session, read again when it has changed. Without open it is only looked at for its folder.
#[must_use]
pub fn info(name: &str, open: bool, cache: &Cache) -> Info {
    let stamp = stamp(name);
    let known = cache.info(name).filter(|i| i.stamp == stamp && !stamp.is_empty());
    match known {
        Some(i) if i.seen.is_some() || !open => i,
        known => {
            let mut bug = None;
            let folder = known.map_or_else(|| safely(|| session_folder(name)), |i| Ok(i.folder));
            let folder = folder.unwrap_or_else(|why| {
                bug = Some(why);
                None
            });
            let seen = open.then(|| {
                safely(|| read(name)).unwrap_or_else(|why| {
                    let seen = unreadable(&why);
                    bug = Some(why);
                    seen
                })
            });
            Info { stamp, folder, seen, bug }
        }
    }
}

/// One line of a list.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    /// What a command can call it by. None for a file that isn't in the list.
    pub n: Option<usize>,
    pub harness: &'static str,
    pub path: String,
    pub bytes: u64,
    pub info: Info,
    pub modified: f64,
}

impl Row {
    #[must_use]
    pub fn first(&self) -> &str {
        self.info.seen.as_ref().map_or("", |s| &s.first)
    }

    #[must_use]
    pub fn json(&self) -> Map {
        let seen = self.info.seen.as_ref();
        let mut d = dict! {
            "n" => self.n, "harness" => self.harness, "path" => self.path.as_str(), "bytes" => self.bytes as usize,
            "folder" => self.info.folder.clone(), "first" => self.first(), "messages" => seen.and_then(|s| s.messages),
            "cleaned_bytes" => seen.and_then(|s| s.cleaned_bytes), "too_big" => self.info.too_big(),
            "images" => seen.map_or(0, |s| s.images), "modified" => self.modified,
        };
        if let Some(why) = &self.info.bug {
            d.insert("unreadable".into(), why.as_str().into());
        }
        d
    }

    pub fn print(&self, env: &Env) {
        let n = self.n.map_or("-".into(), |n| n.to_string());
        let mark = match &self.info.bug {
            Some(_) => "[unreadable] ",
            None if self.info.too_big() => "[too big] ",
            None => "",
        };
        let folder = plain(&short(env, self.info.folder.as_deref()));
        let (harness, first) = (self.harness, plain(self.first()));
        let age = age(now(), self.modified);
        say!("{n:>4}  {age:>4}  {harness:13} {:34}  {mark}{}", unicode::head(&folder, 34), unicode::head(&first, 60));
    }
}

/// A folder as lists show it.
#[must_use]
pub fn short(env: &Env, folder: Option<&str>) -> String {
    folder.filter(|f| !f.is_empty()).map_or("?".into(), |f| env.short(f).into_owned())
}

/// Which sessions are wanted.
#[derive(Clone, Debug, Default)]
pub struct Want {
    pub include_sub: bool,
    pub limit: Option<usize>,
    /// Don't open the ones nobody has read yet.
    pub no_read: bool,
    pub all_folders: bool,
    pub folders: Vec<String>,
    pub since: Option<f64>,
    pub until: Option<f64>,
    pub agents: Vec<String>,
    /// How big each is has to be known, also in a database, which takes longer.
    pub measured: bool,
}

impl Want {
    /// What --folder, --since, --until and --agent ask for.
    pub fn of(env: &Env, a: &Narrow) -> Done<Want> {
        let now = jiff::Zoned::now();
        let when = |s: &Option<String>, end| {
            s.as_ref().filter(|s| !s.is_empty()).map(|s| parse_when(s, end, &now)).transpose()
        };
        let (since, until) = (when(&a.since, false)?, when(&a.until, true)?);
        if since.zip(until).is_some_and(|(s, u)| s >= u) {
            return Err("--since is later than --until, so nothing can match.".into());
        }
        let mut known: Vec<&str> = sources(env).iter().map(|s| s.harness).collect();
        known.sort_unstable();
        known.dedup();
        if let Some(name) = a.agent.iter().find(|name| !known.iter().any(|h| agent_matches(h, name))) {
            return Err(format!("There's no agent called {name}. ct reads: {}.", known.join(", ")).into());
        }
        let folders = a.folder.iter().map(|f| folder_arg(env, f)).collect();
        Ok(Want { folders, since, until, agents: a.agent.clone(), ..Want::default() })
    }

    #[must_use]
    pub fn narrows(&self) -> bool {
        !self.folders.is_empty() || self.since.is_some() || self.until.is_some() || !self.agents.is_empty()
    }

    fn fits(&self, harness: &str, modified: f64) -> bool {
        self.since.is_none_or(|t| modified >= t)
            && self.until.is_none_or(|t| modified < t)
            && (self.agents.is_empty() || self.agents.iter().any(|a| agent_matches(harness, a)))
    }

    fn fits_folder(&self, env: &Env, folder: Option<&str>, choice: &Choice) -> bool {
        let folder = folder.filter(|f| !f.is_empty());
        (self.all_folders || folder_allowed(env, folder, choice))
            && (self.folders.is_empty()
                || folder.is_some_and(|f| self.folders.iter().any(|w| folder_matches(env, f, w))))
    }
}

/// Read some sessions at once, but only one large one at a time.
fn read_all(rows: &mut [Row], cache: &Cache, progress: &mut Progress) {
    let todo: Vec<usize> = (0..rows.len()).filter(|i| rows[*i].info.seen.is_none()).collect();
    let (next, large, (to, from)) = (AtomicUsize::new(0), Mutex::new(()), channel());
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 6)).min(todo.len());
    let all: Vec<(usize, String, u64)> = todo.iter().map(|i| (*i, rows[*i].path.clone(), rows[*i].bytes)).collect();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            let (to, next, large, all) = (to.clone(), &next, &large, &all);
            scope.spawn(move || {
                while let Some((i, path, bytes)) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let one = (*bytes > LARGE).then(|| large.lock().unwrap_or_else(PoisonError::into_inner));
                    let found = info(path, true, cache);
                    drop(one);
                    if to.send((*i, found)).is_err() {
                        return;
                    }
                }
            });
        }
        drop(to);
        for (done, (i, found)) in from.into_iter().enumerate() {
            rows[i].info = found;
            if done >= 3 {
                progress.show(&format!("reading sessions: {} of {}", done + 1, todo.len()));
            }
        }
    });
    progress.clear();
}

/// Sessions on this machine, newest first, after the include and exclude folders are applied. Their numbers are the
/// ones that commands take.
pub fn sessions(env: &Env, want: &Want, progress: &mut Progress) -> Vec<Row> {
    let choice = Choice::load(env, &Config::load(env));
    let mut cache = Cache::load(env);
    let found = discover(env, want.include_sub, false);
    for why in &found.skipped {
        eprintln!("left out: {}", plain(why));
    }
    // Sessions are sorted by when they last changed, so the order moves while agents run. A number means what the
    // last list showed.
    cache.set_order(found.sessions.iter().map(|s| s.path.clone()));
    let fit: Vec<(usize, &Session)> =
        found.sessions.iter().enumerate().filter(|(_, s)| want.fits(s.harness, s.modified)).collect();
    let most = want.limit.unwrap_or(usize::MAX);
    let mut rows: Vec<Row> = vec![];
    let mut bugs: BTreeMap<String, String> = BTreeMap::new();
    for some in fit.chunks(256) {
        if rows.len() >= most {
            break;
        }
        let infos = each(some, |(_, s)| info(&s.path, false, &cache));
        for ((n, s), info) in some.iter().zip(infos) {
            let fits = want.fits_folder(env, info.folder.as_deref(), &choice);
            bugs.extend(info.bug.clone().map(|why| (s.path.clone(), why)));
            if cache.info(&s.path).as_ref() != Some(&info) {
                cache.set_info(&s.path, &info);
            }
            if fits && rows.len() < most {
                let (path, bytes, modified) = (s.path.clone(), s.size, s.modified);
                rows.push(Row { n: Some(n + 1), harness: s.harness, path, bytes, info, modified });
            }
        }
    }
    if !want.no_read {
        let new: Vec<usize> = (0..rows.len()).filter(|i| rows[*i].info.seen.is_none()).collect();
        read_all(&mut rows, &cache, progress);
        for i in new {
            let (path, info) = (&rows[i].path, &rows[i].info);
            cache.set_info(path, info);
            bugs.extend(info.bug.clone().map(|why| (path.clone(), why)));
        }
    }
    bugs.iter().for_each(|(path, why)| say_bug(path, why));
    if want.measured {
        measure(&mut rows);
    }
    cache.save(env);
    rows
}

fn say_bug(path: &str, why: &str) {
    eprintln!("couldn't read {}: {why}", plain(path));
}

/// Fill in the sizes of the sessions that are in databases which don't say them at once.
fn measure(rows: &mut [Row]) {
    let mut sizes: HashMap<String, HashMap<String, u64>> = HashMap::new();
    for r in rows.iter_mut().filter(|r| r.bytes == 0) {
        let (path, id) = sqlite::split_ref(&r.path);
        let all = sizes.entry(path.to_owned()).or_insert_with(|| {
            let at = Path::new(path);
            let all = safely(|| sqlite::Harness::of(at).and_then(|h| h.sessions(at, true).ok()));
            let all = all.ok().flatten().unwrap_or_default();
            all.into_iter().map(|l| (l.id, l.size)).collect()
        });
        r.bytes = all.get(id).copied().unwrap_or(0);
    }
}

/// A session's name from a file path, or from a number in the last list.
pub fn resolve(env: &Env, target: &str, include_sub: bool) -> Done<String> {
    if target.is_empty() || !target.bytes().all(|b| b.is_ascii_digit()) {
        return Ok(target.to_owned());
    }
    let mut order = Cache::load(env).order();
    if order.is_empty() {
        order = discover(env, include_sub, false).sessions.into_iter().map(|s| s.path).collect();
    }
    let n = target.parse::<usize>().ok().and_then(|n| n.checked_sub(1));
    let there = order.len();
    let found = n.and_then(|n| order.into_iter().nth(n));
    found.ok_or_else(|| format!("There's no session {target}; `ct list` shows {there}.").into())
}

/// Sessions counted by the folder they ran in, the folder with the most first. rows are newest first.
pub(crate) fn by_folder(rows: &[Row], most: usize) -> Map {
    struct Folder<'a> {
        folder: Option<&'a str>,
        sessions: usize,
        too_big: usize,
        last: f64,
        latest: String,
    }
    let mut at: HashMap<&str, usize> = HashMap::new();
    let mut all: Vec<Folder> = vec![];
    for r in rows {
        let folder = r.info.folder.as_deref();
        let i = *at.entry(folder.unwrap_or("")).or_insert(all.len());
        if i == all.len() {
            let latest = unicode::head(&unicode::one_line(r.first()), 80).to_owned();
            all.push(Folder { folder, sessions: 0, too_big: 0, last: r.modified, latest });
        }
        all[i].sessions += 1;
        all[i].too_big += usize::from(r.info.too_big());
    }
    all.sort_by(|a, b| b.sessions.cmp(&a.sessions).then(b.last.total_cmp(&a.last)));
    let too_big: usize = all.iter().map(|f| f.too_big).sum();
    let rest = all.split_off(most.min(all.len()));
    let one = |f: Folder| {
        Value::from(dict! {
            "folder" => f.folder, "sessions" => f.sessions, "too_big" => f.too_big, "last_active" => f.last,
            "latest" => f.latest,
        })
    };
    dict! {
        "sessions" => rows.len(), "too_big" => too_big, "folders" => all.into_iter().map(one).collect::<Vec<_>>(),
        "more_folders" => rest.len(), "more_sessions" => rest.iter().map(|f| f.sessions).sum::<usize>(),
    }
}

fn s(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn print_by_folder(env: &Env, summary: &Map) {
    let n = |v: &Value| v.as_i64().and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
    let of = |k: &str| summary.get(k).map_or(0, n);
    let shown = summary.get("folders").and_then(Value::as_list).unwrap_or_default();
    let (sessions, folders) = (of("sessions"), shown.len() + of("more_folders"));
    let big = match of("too_big") {
        0 => String::new(),
        b => format!(" {b} {} too big for the site.", if b == 1 { "is" } else { "are" }),
    };
    say!("{sessions} session{} in {folders} folder{}.{big}", s(sessions), s(folders));
    say!("\n{:>8}  {:>4}  {:34}  newest session", "sessions", "last", "folder");
    let now = now();
    for g in shown {
        let folder = plain(&short(env, g.at("folder").as_str()));
        let latest = plain(g.at("latest").as_str().unwrap_or_default());
        let last = age(now, g.at("last_active").as_f64().unwrap_or(0.0));
        let (folder, latest) = (unicode::head(&folder, 34), unicode::head(&latest, 60));
        say!("{:>8}  {last:>4}  {folder:34}  {latest}", n(g.at("sessions")));
    }
    let (more, left) = (of("more_folders"), of("more_sessions"));
    if more > 0 {
        let hold = if more == 1 { "holds" } else { "hold" };
        say!("\n{more} more folder{} {hold} {left} session{}. `-n {folders}` shows every folder.", s(more), s(left));
    }
    say!("\n`ct list --folder <folder>` lists one folder's sessions.");
}

/// ct list
pub fn list(env: &Env, a: &ListArgs) -> Done<u8> {
    let mut want = Want::of(env, &a.narrow)?;
    (want.include_sub, want.all_folders, want.no_read) = (a.all, a.all_folders, a.no_read);
    want.measured = a.json;
    let narrowed = want.narrows();
    let mut progress = Progress::new(!a.json);
    let n = a.n.filter(|n| *n != 0).map(|n| usize::try_from(n).unwrap_or(0));
    if a.by_folder {
        want.no_read = false; // every session that matches is counted, so every one is read
        let rows = sessions(env, &want, &mut progress);
        let summary = by_folder(&rows, n.unwrap_or(40));
        if a.json {
            json_lines(summary);
        } else if rows.is_empty() {
            say!("{}", if narrowed { "No sessions match." } else { "No sessions found." });
        } else {
            print_by_folder(env, &summary);
        }
        return Ok(0);
    }
    want.limit = n.or((!narrowed).then_some(30));
    let rows = sessions(env, &want, &mut progress);
    if a.json && a.live {
        rows.iter().for_each(|r| json(r.json()));
    } else if a.json {
        json_lines(rows.iter().map(|r| r.json().into()).collect::<Vec<Value>>());
    } else if rows.is_empty() {
        let choice = Choice::load(env, &Config::load(env));
        let (some, chosen) = (!choice.include.is_empty(), !choice.exclude.is_empty());
        if narrowed {
            let still = " Your include and exclude folders still apply; --all-folders ignores them.";
            say!("No sessions match.{}", if !a.all_folders && (some || chosen) { still } else { "" });
        } else {
            let where_ = if some { " in your included folders" } else { "" };
            say!("No sessions found{where_}. Pass a file path to `ct upload` instead.");
        }
    } else {
        rows.iter().for_each(|r| r.print(env));
        if rows.iter().any(|r| r.info.too_big()) {
            let most = pictures::MAX_TEXT >> 20;
            say!("\ntoo big: over {most} MB of text once cleaned, which is more than the site takes.");
        }
    }
    if a.live { live(env, &want, a.json, rows) } else { Ok(0) }
}

/// Print each session that is new or changes, until someone stops it.
fn live(env: &Env, want: &Want, as_json: bool, shown: Vec<Row>) -> Done<u8> {
    let (to, from) = channel();
    let (_keeper, _labels) = keeper::start(env, to);
    let choice = Choice::load(env, &Config::load(env));
    let places = sources(env);
    let began = now();
    let mut said: HashMap<String, (f64, Instant)> =
        shown.into_iter().map(|r| (r.path, (r.modified, Instant::now()))).collect();
    let mut waiting: HashMap<Arc<str>, (&'static str, f64, u64)> = HashMap::new();
    loop {
        match from.recv_timeout(Duration::from_millis(500)) {
            Ok(Msg::Changes(all)) => {
                for c in all {
                    match c {
                        Change::Now(r) => {
                            let modified = r.stamp.mtime as f64 / 1e9;
                            let harness = places.get(usize::from(r.source)).map_or("", |s| s.harness);
                            // what was there before is in the list, or was left out of it
                            let old = said.get(&*r.name).map_or(began - 1.0, |s| s.0);
                            if modified > old + 0.001 && (want.include_sub || !r.name.contains("/subagents/")) {
                                waiting.insert(r.name, (harness, modified, r.stamp.size));
                            }
                        }
                        Change::Gone(name) => drop(waiting.remove(&name)),
                    }
                }
            }
            Ok(_) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(Stop::Code(1)),
        }
        let ready = |name: &Arc<str>| said.get(&**name).is_none_or(|s| s.1.elapsed() >= AGAIN);
        let due: Vec<Arc<str>> = waiting.keys().filter(|n| ready(n)).cloned().collect();
        if due.is_empty() {
            continue;
        }
        let mut cache = Cache::load(env);
        let mut order = cache.order();
        for name in due {
            let Some((harness, modified, bytes)) = waiting.remove(&name) else { continue };
            let info = info(&name, !want.no_read, &cache);
            cache.set_info(&name, &info);
            if let Some(why) = &info.bug {
                say_bug(&name, why);
            }
            said.insert(name.to_string(), (modified, Instant::now()));
            if !want.fits(harness, modified) || !want.fits_folder(env, info.folder.as_deref(), &choice) {
                continue;
            }
            let n = order.iter().position(|p| **p == *name).unwrap_or_else(|| {
                order.push(name.to_string());
                order.len() - 1
            });
            let row = Row { n: Some(n + 1), harness, path: name.to_string(), bytes, info, modified };
            if as_json { json(row.json()) } else { row.print(env) }
        }
        cache.set_order(order.into_iter());
        cache.save(env);
    }
}
