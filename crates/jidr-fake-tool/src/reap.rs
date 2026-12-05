//! `jidr-fake-tool reap <list-file>`: the test-process reaper (W5 of the
//! Windows port replaces the `sh` one in `jidr_backend::testing` with it).
//!
//! The list file's first line is the pid to watch; every other line names
//! an AVD. Once that pid is gone, every process whose command line holds
//! `-avd <name>` for a listed name is killed, and the list is deleted.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

pub fn run(list: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(list).map_err(|e| format!("{}: {e}", list.display()))?;
    let pid: u32 = text
        .lines()
        .next()
        .and_then(|l| l.trim().parse().ok())
        .ok_or("the list's first line must be the pid to watch")?;
    while alive(pid) {
        std::thread::sleep(Duration::from_secs(2));
    }
    // Read again: AVDs were added while the tests ran.
    let text = std::fs::read_to_string(list).unwrap_or_default();
    let listing = processes();
    for avd in text
        .lines()
        .skip(1)
        .map(str::trim)
        .filter(|a| !a.is_empty())
    {
        for p in avd_pids(&listing, avd) {
            kill(p);
        }
    }
    let _ = std::fs::remove_file(list);
    Ok(())
}

/// The pids in a `<pid> <command line>` listing whose command line has
/// `-avd <avd>`.
pub fn avd_pids(listing: &str, avd: &str) -> Vec<u32> {
    listing
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let words: Vec<&str> = words.collect();
            words
                .windows(2)
                .any(|w| w[0] == "-avd" && w[1] == avd)
                .then_some(pid)
        })
        .collect()
}

fn output(program: &str, args: &[&str]) -> String {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

#[cfg(not(windows))]
fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(windows)]
fn alive(pid: u32) -> bool {
    let filter = format!("PID eq {pid}");
    output("tasklist", &["/FI", &filter, "/NH", "/FO", "CSV"]).contains(&format!("\"{pid}\""))
}

#[cfg(not(windows))]
fn processes() -> String {
    output("ps", &["-axo", "pid=,command="])
}

#[cfg(windows)]
fn processes() -> String {
    output(
        "powershell",
        &[
            "-NoProfile",
            "-Command",
            "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) $($_.CommandLine)\" }",
        ],
    )
}

#[cfg(not(windows))]
fn kill(pid: u32) {
    let _ = output("kill", &["-9", &pid.to_string()]);
}

#[cfg(windows)]
fn kill(pid: u32) {
    let _ = output("taskkill", &["/F", "/T", "/PID", &pid.to_string()]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_avds_emulators_only() {
        let listing = "\
  101 /sdk/emulator/qemu-system-aarch64 -avd jidr_a_1 -no-window\n\
  102 /sdk/emulator/emulator -avd jidr_a_10\n\
  103 C:\\sdk\\emulator\\emulator.exe -avd jidr_a_1 -gpu host\n\
  104 sh -c sleep 300 jidr_a_1\n\
  bad line\n";
        assert_eq!(avd_pids(listing, "jidr_a_1"), vec![101, 103]);
        assert_eq!(avd_pids(listing, "jidr_a_10"), vec![102]);
        assert!(avd_pids(listing, "nope").is_empty());
    }

    #[test]
    fn a_list_without_a_pid_is_refused() {
        let list = std::env::temp_dir().join(format!("jidr-reap-{}.avds", std::process::id()));
        std::fs::write(&list, "jidr_a_1\n").unwrap();
        assert!(run(&list).unwrap_err().contains("first line"));
        let _ = std::fs::remove_file(&list);
    }
}
