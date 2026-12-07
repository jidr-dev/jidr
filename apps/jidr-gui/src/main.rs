//! Jidr.app: the desktop GUI (GPL-3.0-only, D18).

// A release build on Windows is a GUI-subsystem program: no console window opens behind the app.
// That also means `eprintln!` goes nowhere, so a start-up failure is written to a log file too.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use jidr_core::JidrPaths;

/// The file in Jidr's logs folder that start-up failures are appended to.
const STARTUP_LOG: &str = "gui-startup.log";

/// Appends one line (`<unix seconds> <message>`) to `<logs>/gui-startup.log`, creating the folder.
fn log_startup_failure(logs: &Path, message: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(logs)?;
    let path = logs.join(STARTUP_LOG);
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    writeln!(file, "{secs} {}", message.replace('\n', " "))?;
    Ok(path)
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();
    match jidr_ui::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("jidr: {e}");
            // Best effort: if the logs folder can't be written either, there is nowhere left to say so.
            if let Ok(paths) = JidrPaths::discover() {
                let _ = log_startup_failure(&paths.logs, &format!("jidr: {e}"));
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_failure_is_appended_to_the_logs_folder() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join("logs");
        let path = log_startup_failure(&logs, "jidr: no display\nsecond line").unwrap();
        log_startup_failure(&logs, "jidr: again").unwrap();
        assert_eq!(path, logs.join("gui-startup.log"));
        let text = std::fs::read_to_string(path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with(" jidr: no display second line"));
        assert!(lines[1].ends_with(" jidr: again"));
    }
}
