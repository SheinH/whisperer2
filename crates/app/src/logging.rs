use std::fs::{self, File, OpenOptions};
use std::panic;
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use tracing_subscriber::EnvFilter;

/// At startup, a larger log is set aside and a new one begun.
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

/// `WHISPERER_LOG` overrides what is logged, e.g. `WHISPERER_LOG=debug`.
fn filter() -> EnvFilter {
    EnvFilter::try_from_env("WHISPERER_LOG").unwrap_or_else(|_| EnvFilter::new("info"))
}

pub fn to_file(path: &Path) -> Result<()> {
    let file = open(path).with_context(|| format!("cannot open the log {}", path.display()))?;
    tracing_subscriber::fmt()
        .with_env_filter(filter())
        .with_ansi(false)
        .with_writer(Mutex::new(file))
        .init();
    // A panic ends the app. Launched from the Finder, this is the only trace it leaves.
    let default = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        tracing::error!("{info}");
        default(info);
    }));
    Ok(())
}

pub fn to_terminal() {
    tracing_subscriber::fmt().with_env_filter(filter()).with_writer(std::io::stderr).init();
}

fn open(path: &Path) -> std::io::Result<File> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    if fs::metadata(path).is_ok_and(|meta| meta.len() > MAX_LOG_BYTES) {
        fs::rename(path, path.with_extension("old.log"))?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}
