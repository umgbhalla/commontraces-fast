//! What commontraces does to a session, with nothing around it: the redaction rules, Python-compatible JSON,
//! the converters for each agent's format, and the hashes. No IO, no clock and no random numbers.
//!
//! cli/commontraces.py is the reference for all of it, and conformance/ holds this to that file's answers.

pub mod convert;
pub mod json;
pub mod model;
pub mod pictures;
pub mod redact;
pub mod rules;
pub mod scan;
pub mod slim;
mod tables;
pub mod trace;
pub mod unicode;
pub mod view;

pub use json::{Map, Value};

/// The version of cli/commontraces.py that this follows.
pub const REFERENCE: &str = "0.4.13";
