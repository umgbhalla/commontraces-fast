//! Codex: the databases in ~/.codex for the list and for finished items, and the rollouts for the rest.

use crate::{Homes, Listed, Result, SessionInfo, Trace};

/// Every session there is, subagents too, in no order.
#[must_use]
pub fn list(_homes: &Homes) -> Listed {
    Listed::default()
}

/// # Errors
/// When it can't be read.
pub fn open(_homes: &Homes, _info: &SessionInfo) -> Result<Box<dyn Trace>> {
    Err("not written yet".into())
}
