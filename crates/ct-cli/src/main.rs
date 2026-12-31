use std::io::IsTerminal;
use std::process::ExitCode;

use clap::Parser;
use ct_cli::env::Env;
use ct_cli::viewer;

/// Every coding agent session on this machine, and a reader for them. It reads files here, and changes and sends
/// nothing.
#[derive(Parser)]
#[command(name = "ct", version)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Time finding, showing and searching the sessions on this machine. Prints numbers, not names
    Bench,
}

fn main() -> ExitCode {
    let args = Args::parse();
    if let Some(Command::Bench) = args.command {
        viewer::bench::run(&Env::from_system());
        return ExitCode::SUCCESS;
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("ct shows sessions in a terminal, and this isn't one. Its other commands aren't here yet.");
        return ExitCode::from(2);
    }
    match viewer::run(&Env::from_system()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ct: {e}");
            ExitCode::FAILURE
        }
    }
}
