//! What a bug in ct costs: the session that was being read when it showed, and nothing else.
//!
//! Rust's own message for a panic can quote the text that was being read. So only the place in ct is told.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once, PoisonError};

thread_local! {
    static INSIDE: Cell<usize> = const { Cell::new(0) };
}
/// Whether nothing is said of a panic outside of safely either.
static QUIET: AtomicBool = AtomicBool::new(false);
/// Where the last one was.
static LAST: Mutex<Option<String>> = Mutex::new(None);

fn listen() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // a scope says that one of its threads had one, which is known already
            if info.payload().downcast_ref::<&str>() != Some(&"a scoped thread panicked") {
                let at = info.location().map_or("an unknown place".into(), |l| {
                    let file = l.file().rsplit(['/', '\\']).next().unwrap_or_default();
                    format!("{file}:{}", l.line())
                });
                *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(at);
            }
            if INSIDE.get() == 0 && !QUIET.load(Ordering::Relaxed) {
                before(info);
            }
        }));
    });
}

/// From now on no panic is written to stderr as it is.
pub fn quiet() {
    listen();
    QUIET.store(true, Ordering::Relaxed);
}

/// Where the last bug showed that nobody has asked for, in words.
pub fn last() -> Option<String> {
    let at = LAST.lock().unwrap_or_else(PoisonError::into_inner).take()?;
    Some(format!("ct has a bug at {at}"))
}

/// Do something that a bug may stop.
///
/// # Errors
/// Where the bug is, in words.
pub fn safely<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    listen();
    INSIDE.set(INSIDE.get() + 1);
    let done = catch_unwind(AssertUnwindSafe(f));
    INSIDE.set(INSIDE.get() - 1);
    done.map_err(|_| last().unwrap_or_else(|| "ct has a bug".into()))
}

/// Where a test wants a bug: CT_TEST_BUG is the place, and the session has "buggy" in its name. Not in a release.
pub fn trip(place: &str, name: &str) {
    if cfg!(debug_assertions) && name.contains("buggy") && std::env::var("CT_TEST_BUG").is_ok_and(|p| p == place) {
        panic!("this quotes what a session says: {name}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_place_is_told() {
        let why = safely(|| "private é".split_at(9).0.len()).unwrap_err();
        assert!(why.starts_with("ct has a bug at ") && !why.contains("private"), "{why}");
        let why = safely(|| std::thread::scope(|s| drop(s.spawn(|| panic!("private"))))).unwrap_err();
        assert!(why.starts_with("ct has a bug at guard.rs:"), "{why}");
        assert_eq!(safely(|| 3), Ok(3));
    }
}
