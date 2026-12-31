//! Where things are on this machine, read from the environment once.

use std::collections::HashMap;
use std::path::PathBuf;

/// The environment ct runs in. Everything it writes is under config_dir() and cache_dir().
#[derive(Clone, Debug, Default)]
pub struct Env {
    vars: HashMap<String, String>,
    pub home: String,
    pub cwd: PathBuf,
}

impl Env {
    #[must_use]
    pub fn from_system() -> Self {
        let vars: HashMap<String, String> =
            std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))).collect();
        let home = std::env::home_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        Env { vars, home, cwd: std::env::current_dir().unwrap_or_default() }
    }

    /// One with only these variables, for tests.
    #[must_use]
    pub fn of(home: &str, vars: &[(&str, &str)]) -> Self {
        let vars = vars.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())).collect();
        Env { vars, home: home.to_owned(), cwd: PathBuf::from(home) }
    }

    /// A variable that is set to something.
    #[must_use]
    pub fn var(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(String::as_str).filter(|s| !s.is_empty())
    }

    fn config_base(&self) -> PathBuf {
        if cfg!(windows) {
            return self.var("APPDATA").unwrap_or(&self.home).into();
        }
        self.var("XDG_CONFIG_HOME").map_or_else(|| PathBuf::from(&self.home).join(".config"), PathBuf::from)
    }

    fn cache_base(&self) -> PathBuf {
        if cfg!(windows) {
            return self.var("LOCALAPPDATA").unwrap_or(&self.home).into();
        }
        self.var("XDG_CACHE_HOME").map_or_else(|| PathBuf::from(&self.home).join(".cache"), PathBuf::from)
    }

    /// ct's own settings.
    #[must_use]
    pub fn config_dir(&self) -> PathBuf {
        self.config_base().join("commontraces-ct")
    }

    /// ct's own cache.
    #[must_use]
    pub fn cache_dir(&self) -> PathBuf {
        self.cache_base().join("commontraces-ct")
    }

    /// The Python cli's settings, which ct reads and never writes.
    #[must_use]
    pub fn original_config(&self) -> PathBuf {
        self.config_base().join("commontraces").join("config.json")
    }

    /// ct's cache folder, made if it isn't there and readable by you only.
    pub fn make_cache_dir(&self) -> std::io::Result<PathBuf> {
        let dir = self.cache_dir();
        std::fs::create_dir_all(&dir)?;
        only_yours(&dir, 0o700);
        Ok(dir)
    }

    /// os.path.expanduser
    #[must_use]
    pub fn expand(&self, path: &str) -> String {
        match path.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with(['/', std::path::MAIN_SEPARATOR]) => {
                self.home.trim_end_matches('/').to_owned() + rest
            }
            _ => path.to_owned(),
        }
    }

    /// A folder as it is shown: with ~ for home.
    #[must_use]
    pub fn short<'a>(&self, folder: &'a str) -> std::borrow::Cow<'a, str> {
        match folder.strip_prefix(&self.home) {
            Some(rest)
                if !self.home.is_empty() && (rest.is_empty() || rest.starts_with(['/', std::path::MAIN_SEPARATOR])) =>
            {
                format!("~{rest}").into()
            }
            _ => folder.into(),
        }
    }
}

/// Set a path's permissions where there are such things.
pub fn only_yours(path: &std::path::Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
}

/// Write a file that only you can read, in one step, so nothing ever reads half of it. A file that was there
/// keeps its permissions, and a link to a file elsewhere stays a link.
pub fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.clone().into_os_string();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        options.mode(std::fs::metadata(&path).map_or(0o600, |m| m.mode() & 0o777));
    }
    let done = options.open(&tmp).and_then(|mut f| f.write_all(bytes)).and_then(|()| std::fs::rename(&tmp, &path));
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}
