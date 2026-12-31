//! The command line: the Python cli's commands and flags, and what ct has besides.

use clap::{Args, Parser, Subcommand, ValueEnum};

/// Find your coding agents' sessions, read them, clean them on this machine, and share the ones you choose.
/// Without a command it opens the list of all of them.
#[derive(Parser)]
#[command(
    name = "ct",
    version,
    infer_long_args = true,
    after_help = "If you're an agent doing this for someone, read https://commontraces.org/skill.md first. It says how to \
                  pick sessions, how to check them, and what needs their OK. ct takes the same commands as commontraces."
)]
pub struct Cli {
    /// The site to use: https://commontraces.org, or COMMONTRACES_SITE
    #[arg(long)]
    pub site: Option<String>,
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// The same choices for list and upload.
#[derive(Args, Clone, Debug, Default)]
pub struct Narrow {
    /// Only sessions that ran in this folder or below; . is the folder you're in. Repeat for more
    #[arg(long, value_name = "DIR")]
    pub folder: Vec<String>,
    /// Only sessions active since then: 7d, 12h, yesterday, or 2026-12-01
    #[arg(long, value_name = "WHEN")]
    pub since: Option<String>,
    /// Only sessions last active before then; a date includes that day
    #[arg(long, value_name = "WHEN")]
    pub until: Option<String>,
    /// Only this agent's sessions, like codex or claude-code. Repeat for more
    #[arg(long, value_name = "NAME")]
    pub agent: Vec<String>,
}

#[derive(Args, Clone, Debug, Default)]
pub struct ModelFlags {
    /// Stop if the privacy model can't run (it runs anyway when it's installed)
    #[arg(long)]
    pub model: bool,
    /// Clean with the rules and gitleaks only
    #[arg(long)]
    pub no_model: bool,
}

impl ModelFlags {
    /// Some(true): it must run. Some(false): it mustn't. None: it runs if it's installed.
    #[must_use]
    pub fn want(&self) -> Option<bool> {
        if self.model { Some(true) } else { self.no_model.then_some(false) }
    }
}

#[derive(Args, Clone, Debug, Default)]
pub struct ListArgs {
    #[command(flatten)]
    pub narrow: Narrow,
    /// Include subagent runs
    #[arg(long)]
    pub all: bool,
    /// Ignore your include and exclude folders
    #[arg(long)]
    pub all_folders: bool,
    /// Don't open each session for its first message (faster)
    #[arg(long, alias = "no-check")]
    pub no_read: bool,
    /// Count the sessions by folder instead of listing them: where your sessions are, in a few lines
    #[arg(long)]
    pub by_folder: bool,
    /// How many to show (default 30, or every match when you narrow it; 40 folders with --by-folder)
    #[arg(short, allow_negative_numbers = true)]
    pub n: Option<i64>,
    /// Then stay, and print each session that is new or changes, until ctrl-c. With --json, one object to a line
    #[arg(long, conflicts_with = "by_folder")]
    pub live: bool,
    /// Print JSON, never prompt (for scripts and agents)
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Clone, Debug, Default)]
pub struct UploadArgs {
    /// Numbers from "ct list" (3, or 3-8 for a range), files, or .cleaned.jsonl files you edited; asks if left out
    pub targets: Vec<String>,
    #[command(flatten)]
    pub narrow: Narrow,
    /// Publish without your account on it: it isn't kept under your name, and you can't delete it once it's public
    #[arg(long)]
    pub anonymous: bool,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long, default_value = "")]
    pub notes: String,
    #[arg(long, value_enum, default_value = "unsure")]
    pub outcome: Outcome,
    #[command(flatten)]
    pub model: ModelFlags,
    /// Leave the sessions' pictures out
    #[arg(long)]
    pub no_images: bool,
    /// Count subagent runs, as "ct list --all" does
    #[arg(long)]
    pub all: bool,
    /// Don't stop to ask
    #[arg(short, long)]
    pub yes: bool,
    /// Upload even if the session's folder is excluded
    #[arg(long)]
    pub force: bool,
    /// Publish right after uploading: public for good. At the keyboard it asks first, unless --yes is there too
    #[arg(long)]
    pub publish: bool,
    #[arg(long)]
    pub token: Option<String>,
    /// Print JSON, never prompt (for scripts and agents)
    #[arg(long)]
    pub json: bool,
}

#[derive(ValueEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outcome {
    Worked,
    Partly,
    Failed,
    #[default]
    Unsure,
}

impl Outcome {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Outcome::Worked => "worked",
            Outcome::Partly => "partly",
            Outcome::Failed => "failed",
            Outcome::Unsure => "unsure",
        }
    }
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelAction {
    Status,
    Install,
    Skip,
    Use,
    Remove,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitleaksAction {
    Status,
    Install,
    Remove,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    On,
    Off,
    Status,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoAction {
    On,
    Off,
    Status,
    Run,
    One,
}

#[derive(Subcommand)]
pub enum Command {
    /// The list of every session, and a reader for them, with the keyboard (the default)
    Tui,
    /// What ct finds and can open of Claude Code's and Codex's sessions, and records it doesn't know. Counts only
    Doctor {
        /// Open every session, not only some of each age
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// One session of Claude Code or Codex as text, by its id or the start of it
    Show {
        id: String,
        /// How many columns
        #[arg(long, default_value_t = 100)]
        width: usize,
        /// Every step opened
        #[arg(long)]
        open: bool,
    },
    /// Log this machine in (works over ssh: you approve a code in any browser)
    Login {
        /// Print the link and code as JSON and return at once; the next command finishes the login once you've approved it
        #[arg(long)]
        json: bool,
    },
    /// Forget this machine's login
    Logout,
    /// Who this machine is logged in as
    Whoami {
        /// Print JSON, never prompt (for scripts and agents)
        #[arg(long)]
        json: bool,
    },
    /// Sessions on this machine, newest first
    List(ListArgs),
    /// What cleaning replaces in one session
    Check {
        target: String,
        /// Print JSON, never prompt (for scripts and agents)
        #[arg(long)]
        json: bool,
    },
    /// Scrub one session into a file you can read, without uploading
    Prep {
        /// A file path, the number from "ct list", or database#session for Cursor, OpenCode and Goose
        target: String,
        #[command(flatten)]
        model: ModelFlags,
        /// Count subagent runs, as "ct list --all" does
        #[arg(long)]
        all: bool,
        /// Where to write the cleaned file (default: ct's cache folder)
        #[arg(short, long)]
        out: Option<String>,
        /// Leave the session's pictures out
        #[arg(long)]
        no_images: bool,
        /// Print JSON, never prompt (for scripts and agents)
        #[arg(long)]
        json: bool,
    },
    /// Clean sessions and upload them as private drafts, or publish them (--publish)
    Upload(UploadArgs),
    /// Make your drafts public
    Publish {
        /// A draft's id, or its link. Several publish one after another
        #[arg(required = true)]
        id: Vec<String>,
        /// Take your account off it as it goes public: it isn't kept under your name, and you can't delete it afterwards
        #[arg(long)]
        anonymous: bool,
        #[arg(short, long)]
        yes: bool,
        #[arg(long)]
        token: Option<String>,
        /// Print JSON, never prompt (for scripts and agents)
        #[arg(long)]
        json: bool,
    },
    /// Show which folders' sessions are included and excluded
    Folders {
        /// Forget all include and exclude folders
        #[arg(long)]
        reset: bool,
        /// Print JSON, never prompt (for scripts and agents)
        #[arg(long)]
        json: bool,
    },
    /// Only show and share sessions from these folders (and below)
    Include {
        /// Folders, ~ and * work, e.g. ~/work or ~/src/acme-*
        #[arg(required = true)]
        folders: Vec<String>,
        /// Take these off the list instead
        #[arg(long)]
        remove: bool,
    },
    /// Never show or share sessions from these folders (and below)
    Exclude {
        /// Folders, ~ and * work, e.g. ~/work or ~/src/acme-*
        #[arg(required = true)]
        folders: Vec<String>,
        /// Take these off the list instead
        #[arg(long)]
        remove: bool,
    },
    /// Replace a string everywhere in a cleaned file, before you upload it
    Redact {
        /// A .cleaned.jsonl file from "ct prep"
        file: String,
        /// The exact text to take out. Several are fine
        #[arg(required = true)]
        text: Vec<String>,
        /// What to call it: PERSON, COMPANY, ...
        #[arg(long = "as", default_value = "PRIVATE")]
        label: String,
        /// Print JSON, never prompt (for scripts and agents)
        #[arg(long)]
        json: bool,
    },
    /// The privacy model that reads sessions on this machine: status, install, skip, use, remove. "skip" goes without
    /// it, so the first upload doesn't install it
    Model {
        #[arg(value_enum, default_value = "status")]
        action: ModelAction,
        /// For "use": a Hugging Face repo or a folder; "default" goes back to the usual one
        name: Option<String>,
        /// Print JSON, never prompt (for scripts and agents)
        #[arg(long)]
        json: bool,
    },
    /// The secret scanner that reads sessions on this machine after the rules: status, install, remove
    Gitleaks {
        #[arg(value_enum, default_value = "status")]
        action: GitleaksAction,
        /// Print JSON, never prompt (for scripts and agents)
        #[arg(long)]
        json: bool,
    },
    /// What this machine has uploaded with ct, oldest first
    Log {
        /// How many of the newest to show
        #[arg(short, default_value_t = 20, allow_negative_numbers = true)]
        n: i64,
        /// Print JSON, never prompt (for scripts and agents)
        #[arg(long)]
        json: bool,
    },
    /// One line when you start an agent, at most once a day, if there are finished sessions to share. Off until
    /// "remind on"; "remind off" takes it out
    Remind {
        #[arg(value_enum)]
        action: Option<Switch>,
        /// claude-code, codex, antigravity (default: the ones on this machine)
        #[arg(value_name = "AGENT")]
        agents: Vec<String>,
    },
    /// What the reminder's hook runs when an agent starts
    #[command(hide = true)]
    Hook {
        #[arg(long)]
        agent: Option<String>,
        /// Read what the hook had no time for
        #[arg(long)]
        later: bool,
    },
    /// Upload finished sessions that rate low as private drafts, by itself. Nothing is published. Off until "auto on"
    Auto {
        /// on, off or status (run and one are what the hook starts)
        #[arg(value_enum, default_value = "status")]
        action: AutoAction,
        #[arg(hide = true)]
        session: Option<String>,
        /// Turn it on without being asked again
        #[arg(short, long)]
        yes: bool,
    },
    /// Delete your traces from the site: drafts, and ones published under your account
    Delete {
        /// A trace's id, or its link. Several are deleted one after another
        #[arg(required = true)]
        id: Vec<String>,
        #[arg(short, long)]
        yes: bool,
        #[arg(long)]
        token: Option<String>,
        /// Print JSON, never prompt (for scripts and agents)
        #[arg(long)]
        json: bool,
    },
    /// Say how ct is updated. It never updates itself
    Update {
        #[arg(value_enum)]
        action: Option<Switch>,
        #[arg(long, hide = true)]
        quiet: bool,
        /// Print JSON, never prompt (for scripts and agents)
        #[arg(long)]
        json: bool,
    },
    /// Run the MCP server over stdio, for agents
    Mcp,
    /// Time finding, showing and searching the sessions on this machine. Prints numbers, not names
    Bench,
}

impl Command {
    #[must_use]
    pub fn as_json(&self) -> bool {
        match self {
            Command::List(a) => a.json,
            Command::Upload(a) => a.json,
            Command::Login { json }
            | Command::Whoami { json }
            | Command::Check { json, .. }
            | Command::Prep { json, .. }
            | Command::Publish { json, .. }
            | Command::Folders { json, .. }
            | Command::Redact { json, .. }
            | Command::Model { json, .. }
            | Command::Gitleaks { json, .. }
            | Command::Log { json, .. }
            | Command::Delete { json, .. }
            | Command::Doctor { json, .. }
            | Command::Update { json, .. } => *json,
            _ => false,
        }
    }
}
