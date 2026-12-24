//! Entry point: picks the platform, sets up logging, and offers a few commands for the terminal.

mod logging;
mod transcribe;

use std::fs::{self, File};
use std::io::{Read, stdin};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use whisperer_core::config::ConfigFile;
use whisperer_core::controller::Setup;
use whisperer_core::{Controller, service};
use whisperer_macos::MacDesktop;

const USAGE: &str = "\
Push-to-talk dictation. Without a command, runs in the menu bar.

Usage: whisperer [command]

Commands:
  transcribe <file.wav> [--realtime]   Send a recording through the service and show what it says
  set-key                              Read the API key from standard input and store it
  help                                 Show this";

/// The original Whisperer, whose settings are used where this app has none of its own.
fn legacy_setting(key: &str) -> Option<String> {
    whisperer_macos::read_defaults("com.sheinhtike.whisperer", key)
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let result = match arguments[..] {
        [] => run_app(),
        ["transcribe", file] => transcribe::run(Path::new(file), false),
        ["transcribe", file, "--realtime"] => transcribe::run(Path::new(file), true),
        ["set-key"] => set_key(),
        ["help" | "--help" | "-h"] => {
            println!("{USAGE}");
            Ok(())
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!("{error:#}");
            eprintln!("Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run_app() -> Result<()> {
    let log_file = log_file()?;
    logging::to_file(&log_file)?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");

    let config_file = ConfigFile::at(ConfigFile::default_path()?);
    let _lock = lock(config_file.path())?;
    whisperer_macos::run(|events| {
        let setup = Setup { config_file, log_file, legacy: legacy_setting };
        let controller = Controller::new(events, MacDesktop::default(), setup)
            .context("could not start the worker threads")?;
        let level = controller.level();
        anyhow::Ok((Box::new(controller) as _, level))
    })?;
    tracing::info!("quit");
    Ok(())
}

/// Two instances would both react to the hotkeys. The lock goes away with the process, however
/// it ends.
fn lock(config_file: &Path) -> Result<File> {
    let path = config_file.with_file_name("lock");
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let file = File::create(&path).with_context(|| format!("cannot create {}", path.display()))?;
    if file.try_lock().is_err() {
        bail!("Whisperer is already running");
    }
    Ok(file)
}

fn log_file() -> Result<PathBuf> {
    let home = std::env::home_dir().context("cannot find the home folder")?;
    Ok(home.join("Library/Logs/Whisperer/whisperer.log"))
}

fn set_key() -> Result<()> {
    let mut key = String::new();
    stdin().read_to_string(&mut key)?;
    if key.trim().is_empty() {
        bail!("there is no key on standard input");
    }
    service::store_api_key(&key).map_err(anyhow::Error::msg)?;
    println!("Stored.");
    Ok(())
}
