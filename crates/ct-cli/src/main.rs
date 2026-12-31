use std::process::ExitCode;

use clap::Parser;
use ct_cli::args::{Cli, Command};
use ct_cli::env::Env;
use ct_cli::{commands, out};

fn main() -> ExitCode {
    let cli = Cli::parse();
    let as_json = cli.command.as_ref().is_some_and(Command::as_json);
    let code = commands::run(&Env::from_system(), cli).unwrap_or_else(|why| out::stopped(&why, as_json));
    ExitCode::from(code)
}
