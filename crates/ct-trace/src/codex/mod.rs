//! Codex: the databases in ~/.codex for the list and for finished items, and the rollouts for the rest.

mod calls;
mod db;
mod items;
mod list;
mod rollout;
mod steps;
#[cfg(test)]
mod tests;
mod trace;

use crate::{Homes, Listed, Result, SessionInfo, Trace};

/// Every session there is, subagents too, in no order.
#[must_use]
pub fn list(homes: &Homes) -> Listed {
    list::list(&homes.codex)
}

/// # Errors
/// When it can't be read.
pub fn open(homes: &Homes, info: &SessionInfo) -> Result<Box<dyn Trace>> {
    Ok(Box::new(trace::Thread::open(&homes.codex, info)?))
}
