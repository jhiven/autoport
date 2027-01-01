//! Forwards the development ports of a remote server to localhost.

mod client;
mod config;
mod notify;
mod paths;
mod planner;
mod service;
mod ssh;
mod status;
mod watch;

use std::{
    io::{self, IsTerminal},
    process::ExitCode,
};

use clap::{Parser, Subcommand};

use crate::{client::Mode, config::Config, paths::Paths};

/// Open development servers from a remote machine on localhost.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Forward ports until interrupted
    Run {
        /// Never ask for a passphrase, and show important events as desktop notifications
        #[arg(long)]
        background: bool,
    },
    /// Show the forwarded ports
    List,
    /// Show the forwarded ports live, and open them by click or with Enter
    Watch,
    /// Run in the background, now and at every login
    Install,
    /// Stop running in the background
    Uninstall,
}

/// The service does not restart after this code, because trying again cannot help.
const NEEDS_OWNER: u8 = 78;

fn main() -> ExitCode {
    match execute(&Cli::parse().command) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("autoport: {}", describe(error.as_ref()));
            ExitCode::from(NEEDS_OWNER)
        }
    }
}

fn execute(command: &Command) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let paths = Paths::from_environment()?;
    match command {
        Command::Run { background } => {
            let config = Config::load(&paths.config_file())?;
            let mode = if *background {
                Mode::Background
            } else {
                Mode::Foreground
            };
            client::run(&config, &paths, mode).inspect_err(|error| {
                if mode == Mode::Background {
                    notify::send(&format!("autoport stopped: {}", describe(error)));
                }
            })?;
        }
        Command::List => {
            let Some(status) = status::read(&paths)? else {
                println!("autoport is not running. Start it with: autoport run");
                return Ok(ExitCode::FAILURE);
            };
            if io::stdout().is_terminal() {
                print!("{status:#}");
            } else {
                print!("{status}");
            }
        }
        Command::Watch => watch::run(&paths)?,
        Command::Install => {
            Config::load(&paths.config_file())?;
            service::install(&paths)?;
            println!("autoport now runs in the background. See its ports with: autoport watch");
        }
        Command::Uninstall => {
            service::uninstall(&paths)?;
            println!("autoport no longer runs in the background. Your settings were kept.");
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// An error and all its causes, on one line.
fn describe(error: &dyn std::error::Error) -> String {
    std::iter::successors(Some(error), |error| error.source())
        .map(|error| error.to_string().trim_end().to_owned())
        .collect::<Vec<_>>()
        .join(": ")
}
