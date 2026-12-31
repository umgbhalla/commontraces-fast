use std::process::ExitCode;

use clap::Parser;
use ct_cli::args::{Cli, Command};
use ct_cli::env::Env;
use ct_cli::{commands, guard, out};

fn main() -> ExitCode {
    guard::quiet();
    let cli = Cli::parse();
    let as_json = cli.command.as_ref().is_some_and(Command::as_json);
    let code = match guard::safely(|| commands::run(&Env::from_system(), cli)) {
        Ok(done) => done.unwrap_or_else(|why| out::stopped(&why, as_json)),
        Err(bug) => {
            let _ = out::stopped(&format!("{bug}, and stopped.").into(), as_json);
            101
        }
    };
    ExitCode::from(code)
}
