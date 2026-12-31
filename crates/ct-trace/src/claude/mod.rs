//! Claude Code: files under ~/.claude, and no database of sessions.
//!
//! list has what each file says at its two ends, row takes one line apart, tools says what a call did, build puts the
//! rows together into steps and turns, and trace is a session that is open.

mod build;
mod json;
mod list;
mod live;
mod row;
mod tools;
mod trace;

#[cfg(test)]
mod tests;

use crate::{Homes, Listed, Result, SessionInfo, Trace};

/// Every session there is, subagents too, in no order.
#[must_use]
pub fn list(homes: &Homes) -> Listed {
    list::list(homes)
}

/// The sessions as the last list left them, without looking at any of them: for the first screen. Nothing in it is said
/// to be running, and it is empty the first time.
#[must_use]
pub fn list_quick(homes: &Homes) -> Listed {
    list::quick(homes)
}

/// # Errors
/// When it can't be read.
pub fn open(homes: &Homes, info: &SessionInfo) -> Result<Box<dyn Trace>> {
    Ok(Box::new(trace::Session::open(homes, info)?))
}
