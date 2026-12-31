//! ct: find your agent traces, scrub them on your own machine, and share them.
//!
//! It lives beside the Python cli and writes nothing of the Python's: see env::Env.

pub mod args;
pub mod auto;
pub mod commands;
pub mod config;
pub mod env;
pub mod folders;
pub mod gitleaks;
pub mod guard;
pub mod listing;
pub mod mcp;
pub mod model;
pub mod out;
pub mod prep;
pub mod prepare;
pub mod remind;
pub mod site;
pub mod sources;
pub mod sqlite;
pub mod ui;
pub mod upload;
pub mod viewer;

/// This program's own version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
