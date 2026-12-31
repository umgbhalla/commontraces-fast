//! gitleaks: the pass after the rules. The rules know a fixed list of key shapes. gitleaks
//! (github.com/gitleaks/gitleaks, MIT) knows a couple of hundred, and it looks for what has no shape of its own: a
//! password after `curl -u`, a long random value given to something named token. It reads the text on this machine,
//! from a pipe, and makes no requests. The site runs the same release on every upload.
//!
//! Whatever keeps gitleaks from reading all of the text is an Error. It is never taken for "nothing found".

use std::collections::{BTreeSet, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ct_core::json::{self, JsonError, LoneSurrogate, Value, check_utf8};
use ct_core::redact::{Redactor, text_fields};
use ct_core::{rules, unicode};
use sha2::{Digest, Sha256};

/// The release ct runs, and the site too.
pub const VERSION: &str = "8.30.1";

/// The sha256 of each release archive, from gitleaks_8.30.1_checksums.txt.
const ARCHIVES: [(&str, &str); 10] = [
    ("darwin_arm64.tar.gz", "b40ab0ae55c505963e365f271a8d3846efbc170aa17f2607f13df610a9aeb6a5"),
    ("darwin_x64.tar.gz", "dfe101a4db2255fc85120ac7f3d25e4342c3c20cf749f2c20a18081af1952709"),
    ("linux_arm64.tar.gz", "e4a487ee7ccd7d3a7f7ec08657610aa3606637dab924210b3aee62570fb4b080"),
    ("linux_armv6.tar.gz", "5c2a4ee657a27614e10352bed2b8f1018ef9b05fc6c037cf737776bbe1255766"),
    ("linux_armv7.tar.gz", "8d39f0d94ba0d774b2282187656fb039a2d82893ec1fd6be7d7121aae759a57d"),
    ("linux_x32.tar.gz", "a87ba11adab22b4d6c6ea28b2da60f09154d5c2fdb44d4b07015d1e0433daecb"),
    ("linux_x64.tar.gz", "551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb"),
    ("windows_arm64.zip", "b95f5e4f5c425cedca7ee203d9afd29597e692c4924a12ed42f970537c72cc0f"),
    ("windows_x32.zip", "190ad53db301eec3e90afe3a1a75270768b8ebf89e731345e19421c32c1ae1a1"),
    ("windows_x64.zip", "d29144deff3a68aa93ced33dddf84b7fdc26070add4aa0f4513094c8332afc4e"),
];

/// Why gitleaks didn't read a text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// It couldn't be started, or talked to.
    Run(String),
    Timeout(Duration),
    /// It stopped with an error, or what it said wasn't a report.
    Failed(String),
    /// The text itself can't be read.
    Text(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Run(why) => write!(f, "gitleaks couldn't be run ({why})"),
            Error::Timeout(t) => write!(f, "gitleaks was stopped after {} seconds without an answer", t.as_secs()),
            Error::Failed(why) if why.is_empty() => f.write_str("gitleaks stopped with an error"),
            Error::Failed(why) => write!(f, "gitleaks stopped with an error: {why}"),
            Error::Text(why) => write!(f, "gitleaks can't read this text: {why}"),
        }
    }
}
impl std::error::Error for Error {}
impl From<JsonError> for Error {
    fn from(e: JsonError) -> Self {
        Error::Text(e.to_string())
    }
}
impl From<LoneSurrogate> for Error {
    fn from(e: LoneSurrogate) -> Self {
        Error::Text(e.to_string())
    }
}

/// One thing gitleaks flags in a trace. The value is a secret: never log or send it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub rule: String,
    /// The text as it stands in the trace.
    pub value: String,
    /// The trace's row, from 1.
    pub line: usize,
    /// Whether the value can be taken out everywhere without a person. It can't when it is under 6 characters,
    /// which would cut into ordinary words, or isn't in the text as gitleaks gave it.
    pub replace: bool,
}

/// What the pass did to a trace.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// How many values it took out.
    pub replaced: usize,
    /// The rows where it still finds something. They keep the session from being uploaded.
    pub left: Vec<usize>,
    pub rules: Vec<String>,
}

/// A gitleaks to run.
#[derive(Clone, Debug)]
pub struct Gitleaks {
    exe: PathBuf,
    timeout: Option<Duration>,
}

/// What gitleaks reads: each piece of text after the name of the field it stood under, so a value under "api_key"
/// reads as something given to api_key, as it would in a file.
struct View {
    text: String,
    /// For each line of it, the trace's row.
    rows: Vec<usize>,
    /// For each line of it, the name that was put in front.
    names: Vec<String>,
    /// Each field's text.
    texts: Vec<String>,
}

impl View {
    fn of(trace: &str) -> Result<Self, Error> {
        let (kept, fields) = text_fields(trace, false)?;
        let plain = matches!(kept, ct_core::redact::Rows::Text);
        let mut view = View { text: String::new(), rows: vec![], names: vec![], texts: vec![] };
        for (i, f) in fields.into_iter().enumerate() {
            let name = if f.key.is_empty() { String::new() } else { format!("{}: ", f.key) };
            if i > 0 {
                view.text.push('\n');
            }
            view.text += &name;
            view.text += &f.text;
            view.names.push(name);
            for n in 0..=f.text.matches('\n').count() {
                view.rows.push(if plain { view.rows.len() + 1 } else { f.row + 1 });
                if n > 0 {
                    view.names.push(String::new());
                }
            }
            view.texts.push(f.text);
        }
        check_utf8(&view.text)?;
        Ok(view)
    }

    fn has(&self, value: &str) -> bool {
        !value.is_empty() && self.texts.iter().any(|t| t.contains(value))
    }
}

impl Gitleaks {
    #[must_use]
    pub fn new(exe: impl Into<PathBuf>) -> Self {
        Gitleaks { exe: exe.into(), timeout: None }
    }

    /// Stop it after this long, instead of the usual two minutes or more for a long text.
    #[must_use]
    pub fn with_timeout(self, timeout: Duration) -> Self {
        Gitleaks { timeout: Some(timeout), ..self }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.exe
    }

    /// Everything gitleaks flags in a trace. It runs as it ships, with every one of its rules, and nothing it
    /// flags is dropped here, except a finding that is only placeholders: that secret is already gone.
    pub fn hits(&self, trace: &str) -> Result<Vec<Hit>, Error> {
        let view = View::of(trace)?;
        if unicode::strip(&view.text).is_empty() {
            return Ok(Vec::new());
        }
        let long = Duration::from_secs((view.text.len() as u64 / 100_000).max(120));
        let said = self.run(view.text.as_bytes(), self.timeout.unwrap_or(long))?;
        let Ok(Value::List(found)) = json::loads(&said) else {
            return Err(Error::Failed("its report isn't a list".into()));
        };
        let mut lines: Option<Vec<&str>> = None;
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        for h in &found {
            if h.as_dict().is_none() {
                return Err(Error::Failed("its report has something else than findings in it".into()));
            }
            let n = h.at("StartLine").as_i64().and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0).unwrap_or(1);
            let rule = h.at("RuleID").as_str().filter(|r| !r.is_empty()).unwrap_or("gitleaks");
            let mut value = secret_in(rule, h.at("Secret").as_str().unwrap_or("")).to_owned();
            if !view.has(&value)
                && let Some(rest) = view.names.get(n - 1).and_then(|name| after_name(name, &value, &view))
            {
                value = rest;
            }
            if !view.has(&value) {
                // found after decoding: take what stands there
                let lines = lines.get_or_insert_with(|| view.text.split('\n').collect());
                if let Some(token) = lines.get(n - 1).map(|l| packed(l, h, n == 1)).filter(|t| view.has(t)) {
                    value = token.to_owned();
                }
            }
            let said = rules::without_placeholders(&value);
            if !value.is_empty() && !said.chars().any(|c| unicode::is_word(c) && c != '_') {
                continue; // nothing but placeholders: the secret that stood there is already gone
            }
            let line = view.rows.get(n - 1).copied().unwrap_or(1);
            if seen.insert((rule.to_owned(), value.clone(), line)) {
                let replace = unicode::len(&value) >= 6 && view.has(&value) && !rules::has_half_placeholder(&value);
                out.push(Hit { rule: rule.into(), value, line, replace });
            }
        }
        // gitleaks gives its findings in a different order each time
        out.sort_by(|a, b| (a.line, &a.rule, &a.value).cmp(&(b.line, &b.rule, &b.value)));
        Ok(out)
    }

    /// Take out what gitleaks finds in a trace, and say what is left. On an error the text may only be used by
    /// someone who is told that gitleaks didn't read it.
    pub fn clean(&self, red: &mut Redactor, text: &mut String) -> Result<Report, Error> {
        let before = red.replaced().len();
        let mut left = self.hits(text)?;
        for _ in 0..3 {
            // taking one value out can leave another showing; three rounds is plenty
            let todo: Vec<String> = left.iter().filter(|h| h.replace).map(|h| h.value.clone()).collect();
            if todo.is_empty() {
                break; // nothing found, or only what a person has to take out
            }
            if let Some(new) = red.apply_secrets(text, &todo, "gitleaks")? {
                *text = new;
            }
            left = self.hits(text)?;
        }
        Ok(Report {
            replaced: red.replaced().len() - before,
            left: left.iter().map(|h| h.line).collect::<BTreeSet<_>>().into_iter().collect(),
            rules: left.into_iter().map(|h| h.rule).collect::<BTreeSet<_>>().into_iter().collect(),
        })
    }

    /// Give gitleaks a text, and get its report.
    fn run(&self, text: &[u8], timeout: Duration) -> Result<String, Error> {
        let mut cmd = Command::new(&self.exe);
        cmd.args(["stdin", "--no-banner", "--exit-code", "0", "--log-level", "error", "--ignore-gitleaks-allow"]);
        cmd.args(["--report-format", "json", "--report-path", "-"]);
        // Its own settings from the environment, or a .gitleaks.toml in this folder, would change what it finds.
        cmd.env_remove("GITLEAKS_CONFIG").env_remove("GITLEAKS_CONFIG_TOML");
        cmd.current_dir(self.exe.parent().filter(|p| p.is_dir()).unwrap_or(Path::new("/")));
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| Error::Run(e.to_string()))?;
        let (Some(mut to), Some(mut from), Some(mut log)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(Error::Run("it has no pipes".into()));
        };
        let end = Instant::now() + timeout;
        std::thread::scope(|scope| {
            let give = scope.spawn(move || to.write_all(text));
            let said = scope.spawn(move || {
                let mut b = Vec::new();
                from.read_to_end(&mut b).map(|_| b)
            });
            let logged = scope.spawn(move || {
                let mut b = Vec::new();
                log.read_to_end(&mut b).map(|_| b)
            });
            let mut nap = Duration::from_millis(1);
            let status = loop {
                match child.try_wait() {
                    Ok(Some(s)) => break Ok(s),
                    Ok(None) if Instant::now() < end => std::thread::sleep(nap),
                    other => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break Err(other.map_or_else(|e| Error::Run(e.to_string()), |_| Error::Timeout(timeout)));
                    }
                }
                nap = (nap * 2).min(Duration::from_millis(20));
            };
            let gone = || Error::Run("its pipe broke".into());
            let given = give.join().map_err(|_| gone())?;
            let said = said.join().map_err(|_| gone())?;
            let logged = logged.join().map_err(|_| gone())?.unwrap_or_default();
            let status = status?;
            if !status.success() {
                let log = String::from_utf8_lossy(&logged);
                let log = unicode::strip(&log);
                let from = log.char_indices().rev().nth(199).map_or(0, |(i, _)| i);
                return Err(Error::Failed(log[from..].to_owned()));
            }
            // It has to have read everything, and to have said something: with nothing found it says [].
            given.map_err(|_| Error::Failed("it didn't read all of the text".into()))?;
            let said = said.map_err(|e| Error::Run(e.to_string()))?;
            if said.trim_ascii().is_empty() {
                return Err(Error::Failed("it gave no report".into()));
            }
            Ok(String::from_utf8_lossy(&said).into_owned())
        })
    }
}

/// The string to take out for one finding. gitleaks reports `curl -u 'name:password'` quotes and all. The password is
/// the secret, and it is often written again with no curl near it, so a password long enough to be safe to look for
/// is taken out by itself, everywhere. A short one goes with its name, where it was found.
fn secret_in<'a>(rule: &str, value: &'a str) -> &'a str {
    let quoted = |q: char| value.strip_prefix(q).and_then(|v| v.strip_suffix(q));
    let value = quoted('\'').or_else(|| quoted('"')).unwrap_or(value);
    if rule == "curl-auth-user"
        && let Some((_, password)) = value.split_once(':')
    {
        let password = password.trim_matches(['\'', '"']);
        if unicode::len(password) >= 8 && !password.starts_with('$') {
            return password;
        }
    }
    value
}

/// A finding that starts in the name that was put in front of the text: the rest is the trace's own.
fn after_name(name: &str, value: &str, view: &View) -> Option<String> {
    name.char_indices().find_map(|(i, _)| value.strip_prefix(&name[i..]).filter(|v| view.has(v))).map(str::to_owned)
}

/// What stands in the text where gitleaks found a secret after decoding it: the base64 or hex it was packed in. Its
/// columns count bytes, and from the second line on they are one more than they should be, so this takes the whole
/// run they land in.
fn packed<'a>(line: &'a str, hit: &Value, first: bool) -> &'a str {
    let raw = line.as_bytes();
    let column = |k: &str| hit.at(k).as_i64().filter(|n| *n != 0);
    let start = column("StartColumn").unwrap_or(1) - if first { 1 } else { 2 };
    let start = usize::try_from(start).unwrap_or(0);
    let end = column("EndColumn").map_or(start as i64 + 1, |n| n) - i64::from(!first);
    let end = usize::try_from(end).unwrap_or(0).max(start + 1).min(raw.len());
    let stop = |b: &u8| b" \t\r\n\"'`,;()[]{}<>".contains(b);
    let start = start.min(raw.len());
    let from = raw[..start].iter().rposition(stop).map_or(0, |i| i + 1);
    let to = raw[end..].iter().position(stop).map_or(raw.len(), |i| end + i);
    unicode::strip(line.get(from..to).unwrap_or(""))
}

/// The release archive for this machine, or None when gitleaks isn't built for it.
#[must_use]
pub fn archive() -> Option<&'static str> {
    archive_for(std::env::consts::OS, std::env::consts::ARCH)
}

fn archive_for(os: &str, arch: &str) -> Option<&'static str> {
    let os = match os {
        "macos" => "darwin",
        other => other,
    };
    let cpu = match arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "arm" => "armv6", // runs on every arm the newer builds are for
        "x86" => "x32",
        _ => return None,
    };
    let want = format!("{os}_{cpu}.");
    ARCHIVES.iter().map(|(name, _)| *name).find(|name| name.starts_with(&want))
}

/// Where a release archive is fetched from.
#[must_use]
pub fn url(archive: &str) -> String {
    format!("https://github.com/gitleaks/gitleaks/releases/download/v{VERSION}/gitleaks_{VERSION}_{archive}")
}

/// The program in a release archive, after checking the archive against its hash. An error is in words.
pub fn unpack(archive: &str, data: &[u8]) -> Result<Vec<u8>, String> {
    let hash = ARCHIVES.iter().find(|(name, _)| *name == archive).map(|(_, hash)| *hash);
    if hash != Some(&*ct_core::trace::hex(&Sha256::digest(data))) {
        return Err("the download didn't match its checksum, so it wasn't kept".into());
    }
    program(archive, data).ok_or_else(|| "the download wasn't laid out as expected".into())
}

fn program(archive: &str, data: &[u8]) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    if archive.ends_with(".zip") {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(data)).ok()?;
        zip.by_name("gitleaks.exe").ok()?.read_to_end(&mut body).ok()?;
        return Some(body);
    }
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(data));
    for e in tar.entries().ok()? {
        let mut e = e.ok()?;
        if e.path().ok()? == Path::new("gitleaks") {
            e.read_to_end(&mut body).ok()?;
            return Some(body);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_archive_a_machine_gets() {
        assert_eq!(archive_for("macos", "aarch64"), Some("darwin_arm64.tar.gz"));
        assert_eq!(archive_for("linux", "x86_64"), Some("linux_x64.tar.gz"));
        assert_eq!(archive_for("windows", "x86"), Some("windows_x32.zip"));
        assert_eq!(archive_for("linux", "riscv64"), None);
        assert_eq!(archive_for("freebsd", "x86_64"), None);
        assert!(url("linux_x64.tar.gz").ends_with("/v8.30.1/gitleaks_8.30.1_linux_x64.tar.gz"));
    }

    #[test]
    fn an_archive_is_checked_before_it_is_opened() {
        assert!(unpack("linux_x64.tar.gz", b"something else").unwrap_err().contains("checksum"));
        assert!(unpack("nothing.zip", b"").is_err());

        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for (name, body) in [("LICENSE", &b"MIT"[..]), ("gitleaks", b"the program")] {
            let mut head = tar::Header::new_gnu();
            head.set_size(body.len() as u64);
            head.set_mode(0o755);
            tar.append_data(&mut head, name, body).unwrap();
        }
        let made = tar.into_inner().unwrap().finish().unwrap();
        assert_eq!(program("x.tar.gz", &made).unwrap(), b"the program");
        assert!(program("x.zip", &made).is_none() && program("x.tar.gz", b"junk").is_none());
    }

    #[test]
    fn what_to_take_out() {
        assert_eq!(secret_in("curl-auth-user", "'deploy:tr0ub4dor-9'"), "tr0ub4dor-9");
        assert_eq!(secret_in("curl-auth-user", "deploy:short"), "deploy:short");
        assert_eq!(secret_in("curl-auth-user", "deploy:$PASSWORD_9"), "deploy:$PASSWORD_9");
        assert_eq!(secret_in("other", "\"a:b\""), "a:b");
        assert_eq!(secret_in("other", "'"), "'");
    }
}
