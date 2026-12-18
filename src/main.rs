mod cli;
mod client;
mod daemon;
mod db;
mod ecosystem;
mod ipc;
mod logs;
mod metrics;
mod store;
mod supervisor;
mod ui;

use std::process::ExitCode;

use clap::Parser;

use cli::{Cli, Commands};
use store::RpmPaths;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    let paths = match RpmPaths::from_env() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("error: {}", err);
            return ExitCode::FAILURE;
        }
    };

    if matches!(cli.command, Commands::Daemon) {
        if let Err(err) = daemon::run_daemon(&paths).await
            && err.kind() != std::io::ErrorKind::AlreadyExists
        {
            eprintln!("daemon error: {}", err);
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }

    match cli::run(cli.command, &paths).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {}", msg);
            ExitCode::FAILURE
        }
    }
}
