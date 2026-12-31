//! ct's settings, and the little it takes from the Python cli's.

use ct_core::json::{self, Map, Style, Value, dumps};

use crate::env::{Env, write_private};

pub const DEFAULT_SITE: &str = "https://commontraces.org";

/// ct's own config.json.
#[derive(Clone, Debug, Default)]
pub struct Config {
    pub all: Map,
    /// Why the file couldn't be read, when it is there and couldn't.
    pub broken: Option<String>,
}

/// A config file: empty when there is none, and an error in words when there is one that can't be read.
fn read(path: &std::path::Path) -> Result<Map, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(format!("{} couldn't be read ({e})", path.display())),
    };
    match json::loads(&text) {
        Ok(Value::Dict(d)) => Ok(d),
        _ => Err(format!("{} isn't a JSON object", path.display())),
    }
}

impl Config {
    #[must_use]
    pub fn load(env: &Env) -> Self {
        match read(&env.config_dir().join("config.json")) {
            Ok(all) => Config { all, broken: None },
            Err(e) => Config { all: Map::new(), broken: Some(e) },
        }
    }

    pub fn save(&self, env: &Env) -> Result<(), String> {
        if let Some(why) = &self.broken {
            return Err(format!("{why}, so nothing was changed. Fix it or delete it, and try again"));
        }
        let path = env.config_dir().join("config.json");
        // The token is a password for your account: readable by you only.
        let text = dumps(&Value::Dict(self.all.clone()), Style::ASCII.indented(1));
        write_private(&path, text.as_bytes()).map_err(|e| format!("{} couldn't be written ({e})", path.display()))
    }

    #[must_use]
    pub fn get(&self, key: &str) -> &Value {
        self.all.get(key).unwrap_or(&Value::Null)
    }

    pub fn set(&mut self, key: &str, v: impl Into<Value>) {
        self.all.insert(key.into(), v.into());
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.all.shift_remove(key)
    }

    /// The strings in a list, like the include folders.
    #[must_use]
    pub fn strings(&self, key: &str) -> Vec<String> {
        strings(&self.all, key)
    }

    #[must_use]
    pub fn token(&self) -> Option<&str> {
        self.get("token").as_str().filter(|s| !s.is_empty())
    }

    /// Log in as the Python cli is, when ct has no login of its own and you haven't logged ct out. The
    /// Python's config is only read. Returns whether a login was copied.
    pub fn adopt_login(&mut self, env: &Env) -> bool {
        if self.broken.is_some()
            || self.token().is_some()
            || self.get("logged_out").truthy()
            || self.get("pending").truthy()
        {
            return false;
        }
        let Ok(theirs) = read(&env.original_config()) else { return false };
        let Some(token @ Value::Str(_)) = theirs.get("token").filter(|t| t.truthy()) else { return false };
        self.set("token", token.clone());
        // Without a site, the Python's token is for its default one, whatever ct was told to use.
        self.set("site", theirs.get("site").cloned().unwrap_or(DEFAULT_SITE.into()));
        if let Some(name) = theirs.get("name") {
            self.set("name", name.clone());
        }
        self.save(env).is_ok()
    }

    /// Forget this machine's login. The Python's is left alone, and isn't copied again.
    pub fn log_out(&mut self) {
        for k in ["token", "name", "pending"] {
            self.remove(k);
        }
        self.set("logged_out", true);
    }
}

fn strings(d: &Map, key: &str) -> Vec<String> {
    let list = d.get(key).and_then(Value::as_list).unwrap_or_default();
    list.iter().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// Which folders' sessions are shown and shared: ct's lists and the Python's together. A folder that either
/// one excludes is excluded.
#[derive(Clone, Debug, Default)]
pub struct Choice {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    /// Why one of the two files couldn't be read. Nothing is uploaded while that is so: it may exclude folders.
    pub broken: Option<String>,
}

impl Choice {
    #[must_use]
    pub fn load(env: &Env, cfg: &Config) -> Self {
        let (theirs, broken) = match read(&env.original_config()) {
            Ok(d) => (d, None),
            Err(e) => (Map::new(), Some(e)),
        };
        let both = |key: &str| {
            let mut all = cfg.strings(key);
            for f in strings(&theirs, key) {
                if !all.contains(&f) {
                    all.push(f);
                }
            }
            all
        };
        Choice { include: both("include"), exclude: both("exclude"), broken: cfg.broken.clone().or(broken) }
    }
}
