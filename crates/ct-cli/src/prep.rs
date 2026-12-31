//! Cleaning a session on this machine: converted to the shared format, which drops its folder and ids, then the rules,
//! then gitleaks, then the privacy model if it is installed. What comes out is what would be uploaded.

use std::collections::BTreeSet;
use std::hash::{BuildHasher, Hasher};
use std::path::Path;

use ct_core::redact::{Redactor, scan_secrets};
use ct_core::{convert, pictures, trace};
use ct_gitleaks::Report;

use crate::env::Env;
use crate::guard::{safely, trip};
use crate::{gitleaks, model, sqlite};

/// What the pass with gitleaks did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pass {
    Ran(Report),
    /// The person turned it off.
    Off,
    /// It couldn't be done, and why. The text may only be used by someone who is told so.
    Failed(String),
}

/// A session that has been cleaned.
#[derive(Debug)]
pub struct Cleaned {
    pub text: String,
    pub harness: String,
    pub red: Redactor,
    pub gitleaks: Pass,
    pub model: model::Report,
    /// The rows where a secret still shows, to the rules or to gitleaks, from 1.
    pub left: Vec<usize>,
}

/// 16 hex digits at random: the id of a trace, which says nothing about the session it is from.
#[must_use]
pub fn random_id() -> String {
    let at_random = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    an_id(std::iter::repeat_with(at_random))
}

/// The first of these numbers whose hex digits cleaning leaves as they are. The id is in the trace while that is
/// cleaned, and digits alone can pass for a card number: one id in 12,500 did, and became [CARD_1].
fn an_id(mut numbers: impl Iterator<Item = u64>) -> String {
    let survives =
        |id: &String| id.contains(|c: char| c.is_ascii_alphabetic()) && Redactor::new().apply_rules(id, "") == *id;
    let id = numbers.by_ref().map(|n| format!("{n:016x}")).find(survives);
    id.unwrap_or_else(|| "a".repeat(16)) // only when the numbers run out
}

/// A text file as Python reads one: what isn't UTF-8 replaced, and every line ended by \n.
fn read_text(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    Ok(if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text })
}

/// A session's messages with nothing taken out yet, its agent and its model. An error is in words.
pub fn open(name: &str, images: bool) -> Result<convert::Session, String> {
    trip("read", name);
    let (path, id) = sqlite::split_ref(name);
    let path = Path::new(path);
    if sqlite::is_database(path) {
        let mut found = sqlite::read(path, id).map_err(|e| e.to_string())?;
        pictures::finish(&mut found.msgs, images).map_err(|e| e.to_string())?;
        return Ok(convert::Session { harness: found.harness.name().into(), model: found.model, msgs: found.msgs });
    }
    let raw = read_text(path).map_err(|e| e.to_string())?;
    convert::detect_and_convert(&raw, images).map_err(|e| e.to_string())
}

/// Clean a session. use_model is as for model::step. say hears what is being done when it can take long.
pub fn prep(
    env: &Env,
    name: &str,
    images: bool,
    use_model: Option<bool>,
    say: &mut dyn FnMut(&str),
) -> Result<Cleaned, String> {
    safely(|| clean(env, name, images, use_model, say))?
}

fn clean(
    env: &Env,
    name: &str,
    images: bool,
    use_model: Option<bool>,
    say: &mut dyn FnMut(&str),
) -> Result<Cleaned, String> {
    let s = open(name, images)?;
    if s.msgs.is_empty() {
        return Err("no messages found".into());
    }
    let raw = trace::to_sts(&s.harness, &s.model, &s.msgs, "", &random_id());
    let harness = s.harness.as_str().unwrap_or_default().to_owned();
    drop(s.msgs);
    let mut red = Redactor::new();
    let mut text = red.apply_structured(&raw).map_err(|e| e.to_string())?;
    drop(raw);
    let gitleaks = match gitleaks::ready(env, say) {
        Ok(None) => Pass::Off,
        Ok(Some(g)) => g.clean(&mut red, &mut text).map_or_else(|e| Pass::Failed(e.to_string()), Pass::Ran),
        Err(why) => Pass::Failed(why),
    };
    let model = model::step(env, &mut red, &mut text, use_model, say)?;
    let mut left: BTreeSet<usize> = scan_secrets(&text).map_err(|e| e.to_string())?.iter().map(|l| l.line).collect();
    if let Pass::Ran(r) = &gitleaks {
        left.extend(&r.left);
    }
    Ok(Cleaned { text, harness, red, gitleaks, model, left: left.into_iter().collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = concat!("sk-ant-", "api03-Zk3v9QmT7xLw2RbN8cYd5HfJ1gPs6UaE");

    fn session(dir: &Path) -> String {
        let path = dir.join("a.jsonl");
        let said = format!("mail ann.lee@corp-mail.io with {KEY}");
        let row = |text: &str| {
            format!(
                "{{\"type\":\"user\",\"sessionId\":\"s\",\"cwd\":\"/w/secret-place\",\"message\":{{\"role\":\"user\",\"content\":\"{text}\"}}}}\r\n"
            )
        };
        std::fs::write(&path, row(&said) + &row("again")).unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn what_is_private_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let name = session(dir.path());
        let env = Env::of(&dir.path().to_string_lossy(), &[("COMMONTRACES_GITLEAKS", "Off")]);
        let c = prep(&env, &name, true, None, &mut |_| {}).unwrap();
        assert_eq!((c.gitleaks, c.harness.as_str(), c.red.replaced().len()), (Pass::Off, "claude-code", 2));
        assert!(!c.text.contains(KEY) && !c.text.contains("ann.lee") && !c.text.contains("secret-place"));
        assert_eq!(c.text.lines().count(), 3);
    }

    #[test]
    fn a_gitleaks_that_does_not_run_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let name = session(dir.path());
        let home = dir.path().to_string_lossy();
        for (vars, why) in [
            (("COMMONTRACES_GITLEAKS", "/not/there"), "names a file that isn't there"),
            (("COMMONTRACES_OFFLINE", "1"), "COMMONTRACES_OFFLINE is set"),
            (("COMMONTRACES_GITLEAKS", "/usr/bin/false"), "gitleaks stopped with an error"),
        ] {
            let c = prep(&Env::of(&home, &[vars]), &name, true, None, &mut |_| {}).unwrap();
            assert!(matches!(&c.gitleaks, Pass::Failed(w) if w.contains(why)), "{:?}", c.gitleaks);
        }
    }

    #[test]
    fn the_id_survives_cleaning() {
        let cleaned = |id: &str| {
            let text = trace::to_sts(&"codex".into(), &ct_core::json::Value::Null, &[], "", id);
            Redactor::new().apply_structured(&text).unwrap()
        };
        let bad = ["9111659905953295", "4111111111111111"];
        assert!(bad.iter().all(|id| cleaned(id).contains("[CARD_1]")));
        let numbers = bad.map(|id| u64::from_str_radix(id, 16).unwrap());
        // digits only is never taken, a card number or not
        let numbers = numbers.into_iter().chain([0x1234_5678_9012_3456, 0x9111_6599_0595_329a]);
        let id = an_id(numbers);
        assert_eq!(id, "911165990595329a");
        assert!(cleaned(&id).contains(&format!("\"id\": \"{id}\"")), "{}", cleaned(&id));
        for _ in 0..20_000 {
            let id = random_id();
            assert!(id.len() == 16 && cleaned(&id).contains(&id), "{id}");
        }
    }

    #[test]
    fn nothing_to_clean() {
        let dir = tempfile::tempdir().unwrap();
        let env = Env::of(&dir.path().to_string_lossy(), &[("COMMONTRACES_GITLEAKS", "off")]);
        assert!(prep(&env, &dir.path().join("none").to_string_lossy(), true, None, &mut |_| {}).is_err());
        std::fs::write(dir.path().join("b.jsonl"), "{\"type\":\"session\"}\n").unwrap();
        assert!(prep(&env, &dir.path().join("b.jsonl").to_string_lossy(), true, None, &mut |_| {}).is_err());
    }
}
