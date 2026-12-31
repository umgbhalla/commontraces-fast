//! The gitleaks ct runs: the copy that COMMONTRACES_GITLEAKS names, or the pinned release, which is fetched once and
//! kept in ct's own cache folder. One that happens to be on PATH isn't used: the site runs this release, and another
//! could disagree with it about what a secret is.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

use ct_gitleaks::{Gitleaks, VERSION, archive, unpack, url};

use crate::env::{Env, only_yours, write_private};

/// The most that is read of a release.
const MOST: u64 = 64 * 1024 * 1024;
/// After a fetch that failed it isn't tried again for this long, so a machine with no network waits once.
const REST: Duration = Duration::from_secs(3600);

/// Where ct keeps it.
#[must_use]
pub fn kept(env: &Env) -> PathBuf {
    env.cache_dir().join("gitleaks").join(VERSION).join(if cfg!(windows) { "gitleaks.exe" } else { "gitleaks" })
}

/// Where the gitleaks is that would run, if it is here, and whether the person turned it off.
#[must_use]
pub fn here(env: &Env) -> (Option<PathBuf>, bool) {
    match env.var("COMMONTRACES_GITLEAKS").map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) if is_off(n) => (None, true),
        Some(n) => (Some(PathBuf::from(n)).filter(|p| p.is_file()), false),
        None => (Some(kept(env)).filter(|p| p.is_file()), false),
    }
}

fn is_off(named: &str) -> bool {
    ["off", "0", "no", "false"].contains(&named.to_lowercase().as_str())
}

/// The gitleaks to run, fetched when it isn't here. None when the person turned it off. An error says why it can't
/// run, and then nothing may be taken for clean. say hears when it is fetched.
pub fn ready(env: &Env, say: &mut dyn FnMut(&str)) -> Result<Option<Gitleaks>, String> {
    static ONE: Mutex<()> = Mutex::new(());
    let named = env.var("COMMONTRACES_GITLEAKS").map(str::trim).filter(|n| !n.is_empty());
    if let Some(named) = named {
        return match named {
            _ if is_off(named) => Ok(None),
            _ if std::path::Path::new(named).is_file() => Ok(Some(Gitleaks::new(named))),
            _ => Err("COMMONTRACES_GITLEAKS names a file that isn't there".into()),
        };
    }
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let path = kept(env);
    if path.is_file() {
        return Ok(Some(Gitleaks::new(path)));
    }
    if env.var("COMMONTRACES_OFFLINE").is_some() {
        return Err("gitleaks isn't on this machine yet, and COMMONTRACES_OFFLINE is set".into());
    }
    let failed = path.with_file_name("failed");
    let recent = std::fs::metadata(&failed).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if recent.is_some_and(|t| t < REST)
        && let Ok(why) = std::fs::read_to_string(&failed)
    {
        return Err(why);
    }
    say(&format!("fetching gitleaks {VERSION} from github.com, 8 MB, one time"));
    let done = fetch(env);
    if let Err(why) = &done {
        let _ = write_private(&failed, why.as_bytes());
    }
    done.map(Some)
}

/// Fetch the release, check it against its hash, and keep the one file in it that runs.
pub fn fetch(env: &Env) -> Result<Gitleaks, String> {
    let archive = archive().ok_or("gitleaks isn't built for this kind of machine")?;
    let get = || -> Result<Vec<u8>, ureq::Error> {
        let agent: ureq::Agent =
            ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(120))).build().into();
        let mut said =
            agent.get(url(archive)).header("User-Agent", concat!("ct/", env!("CARGO_PKG_VERSION"))).call()?;
        said.body_mut().with_config().limit(MOST).read_to_vec()
    };
    let data = get().map_err(|e| format!("gitleaks couldn't be fetched from github.com ({e})"))?;
    let body = unpack(archive, &data).map_err(|why| format!("gitleaks couldn't be fetched: {why}"))?;
    let path = kept(env);
    let keep = env.make_cache_dir().and_then(|_| write_private(&path, &body));
    keep.map_err(|e| format!("gitleaks couldn't be kept in {}: {e}", path.display()))?;
    only_yours(&path, 0o700);
    Ok(Gitleaks::new(path))
}
