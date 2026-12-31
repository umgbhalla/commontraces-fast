//! ct's settings, and what it takes from the Python cli's without writing there.

#![allow(clippy::unwrap_used)] // clippy.toml allows it in tests, but not in what they call

use std::path::Path;

use ct_cli::config::{Choice, Config};
use ct_cli::env::Env;
use ct_cli::folders::folder_allowed;
use ct_core::json::Value;

const THEIRS: &str = r#"{"site": "http://127.0.0.1:9", "token": "tok-1", "name": "maren", "include": ["~/oss"], "exclude": ["~/oss/private"], "auto": true}"#;

fn machine(theirs: Option<&str>) -> (tempfile::TempDir, Env) {
    let dir = tempfile::tempdir().unwrap();
    let env = Env::of(dir.path().to_str().unwrap(), &[]);
    if let Some(text) = theirs {
        let p = env.original_config();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    (dir, env)
}

fn mode(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[test]
fn first_run_copies_the_login_and_only_that() {
    let (_dir, env) = machine(Some(THEIRS));
    let before = std::fs::metadata(env.original_config()).unwrap().modified().unwrap();
    assert!(Config::load(&env).adopt_login(&env));
    let ours = Config::load(&env);
    assert_eq!(ours.token(), Some("tok-1"));
    assert_eq!(ours.all.keys().collect::<Vec<_>>(), ["token", "site", "name"]);
    assert_eq!(ours.get("site").as_str(), Some("http://127.0.0.1:9"));
    let file = env.config_dir().join("config.json");
    assert_eq!(mode(&file), 0o600);
    // the original is as it was, and nothing was put beside it
    assert_eq!(std::fs::read_to_string(env.original_config()).unwrap(), THEIRS);
    assert_eq!(std::fs::metadata(env.original_config()).unwrap().modified().unwrap(), before);
    assert_eq!(std::fs::read_dir(env.original_config().parent().unwrap()).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(env.config_dir()).unwrap().count(), 1);
}

#[test]
fn logging_out_lasts_and_an_own_login_stays() {
    let (_dir, env) = machine(Some(THEIRS));
    let mut cfg = Config::load(&env);
    assert!(cfg.adopt_login(&env));
    cfg.log_out();
    cfg.save(&env).unwrap();
    let mut cfg = Config::load(&env);
    assert!(!cfg.adopt_login(&env) && cfg.token().is_none());
    assert_eq!(std::fs::read_to_string(env.original_config()).unwrap(), THEIRS);

    let mut cfg = Config::default();
    cfg.set("token", "mine");
    assert!(!cfg.adopt_login(&env));
    assert_eq!(cfg.token(), Some("mine"));
}

#[test]
fn nothing_to_copy() {
    for theirs in [None, Some("{}"), Some("not json"), Some(r#"{"token": null}"#), Some(r#"{"token": 7}"#)] {
        let (_dir, env) = machine(theirs);
        assert!(!Config::load(&env).adopt_login(&env));
        assert!(!env.config_dir().exists(), "{theirs:?}");
    }
}

#[test]
fn an_exclusion_in_either_config_excludes() {
    let (_dir, env) = machine(Some(THEIRS));
    let mut cfg = Config::default();
    cfg.set("include", vec![Value::from("~/play")]);
    cfg.set("exclude", vec![Value::from("~/play/diary")]);
    let choice = Choice::load(&env, &cfg);
    assert_eq!(choice.broken, None);
    let allowed = |f: &str| folder_allowed(&env, Some(&env.expand(f)), &choice);
    assert!(allowed("~/oss/tool") && allowed("~/play"));
    assert!(!allowed("~/oss/private/x") && !allowed("~/play/diary") && !allowed("~/work"));
    assert!(!folder_allowed(&env, None, &choice), "with an include list, a session of no known folder is left out");
}

#[test]
fn a_config_that_cannot_be_read_is_said_and_never_overwritten() {
    let (_dir, env) = machine(Some("{\"exclude\": [\"~/wo"));
    let choice = Choice::load(&env, &Config::load(&env));
    assert!(choice.broken.unwrap().contains("config.json"));

    std::fs::create_dir_all(env.config_dir()).unwrap();
    let ours = env.config_dir().join("config.json");
    std::fs::write(&ours, "[1").unwrap();
    let mut cfg = Config::load(&env);
    cfg.set("token", "x");
    assert!(cfg.save(&env).is_err());
    assert_eq!(std::fs::read_to_string(&ours).unwrap(), "[1");
}

#[test]
fn where_things_are() {
    let env = Env::of("/h", &[("XDG_CONFIG_HOME", "/c"), ("XDG_CACHE_HOME", "")]);
    assert_eq!(env.config_dir(), Path::new("/c/commontraces-ct"));
    assert_eq!(env.cache_dir(), Path::new("/h/.cache/commontraces-ct"));
    assert_eq!(env.original_config(), Path::new("/c/commontraces/config.json"));
    assert_eq!(env.short("/h/x"), "~/x");
    assert_eq!(env.short("/hx"), "/hx");
    assert_eq!(env.expand("~/x"), "/h/x");
    assert_eq!(env.expand("~jo/x"), "~jo/x");
}
