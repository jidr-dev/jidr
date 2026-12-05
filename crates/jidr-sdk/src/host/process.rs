//! Other processes: is a pid alive, its children, ending it, the memory it
//! uses. The one place Jidr asks the OS about the emulator, its QEMU child
//! and leftovers of earlier runs.

use std::process::{Command, Stdio};

/// How to end a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kill {
    /// SIGTERM: the process may clean up first.
    Soft,
    /// SIGKILL.
    Hard,
}

/// A running process and its command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    /// The parent, when the OS still names one.
    pub ppid: Option<u32>,
    /// The command line, split on whitespace.
    pub args: Vec<String>,
}

/// True while `pid` runs (`kill -0`).
pub fn alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// `pid` and its direct children (the emulator launcher and its QEMU).
pub fn tree(pid: u32) -> Vec<u32> {
    let mut pids = vec![pid];
    if let Ok(out) = Command::new("pgrep")
        .args(["-P", &pid.to_string()])
        .output()
    {
        pids.extend(
            String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .filter_map(|p| p.parse::<u32>().ok()),
        );
    }
    pids
}

/// Sends `pid` SIGTERM or SIGKILL; true if the signal was delivered.
pub fn terminate(pid: u32, how: Kill) -> bool {
    let signal = match how {
        Kill::Soft => "-TERM",
        Kill::Hard => "-9",
    };
    Command::new("kill")
        .args([signal, &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Ends `pid`'s children, then `pid`: killing only the launcher would
/// orphan its QEMU.
pub fn terminate_tree(pid: u32, how: Kill) {
    for p in tree(pid).into_iter().rev() {
        terminate(p, how);
    }
}

/// Every process with its parent and command line (`ps`).
pub fn list() -> Vec<ProcessInfo> {
    let Ok(out) = Command::new("ps")
        .args(["-axo", "pid=,ppid=,command="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let ppid = parts.next()?.parse().ok();
            Some(ProcessInfo {
                pid,
                ppid,
                args: parts.map(str::to_string).collect(),
            })
        })
        .collect()
}

/// Host memory a process and its direct children use now, in MB: the
/// emulator launcher runs QEMU as a child. macOS counts the physical
/// footprint (`top`; RSS misses guest RAM mapped through HVF), Linux `VmRSS`
/// (KVM guest RAM is in QEMU's RSS). `None` when it can't be measured.
pub fn footprint_mb(pid: u32) -> Option<u64> {
    footprint_of(&tree(pid))
}

#[cfg(target_os = "macos")]
fn footprint_of(pids: &[u32]) -> Option<u64> {
    let mut args = vec![
        "-l".to_string(),
        "1".into(),
        "-stats".into(),
        "pid,mem".into(),
    ];
    for p in pids {
        args.extend(["-pid".into(), p.to_string()]);
    }
    let out = Command::new("top").args(&args).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let sum: u64 = text
        .lines()
        .filter_map(|l| {
            let mut cols = l.split_whitespace();
            let pid: u32 = cols.next()?.parse().ok()?;
            pids.contains(&pid)
                .then(|| super::parse_top_mem(cols.next()?))?
        })
        .sum();
    (sum > 0).then_some(sum)
}

#[cfg(target_os = "linux")]
fn footprint_of(pids: &[u32]) -> Option<u64> {
    let sum: u64 = pids
        .iter()
        .filter_map(|p| {
            let status = std::fs::read_to_string(format!("/proc/{p}/status")).ok()?;
            let kb: u64 = status
                .lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))?
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse()
                .ok()?;
            Some(kb / 1024)
        })
        .sum();
    (sum > 0).then_some(sum)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn footprint_of(_pids: &[u32]) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLEEPER_ENV: &str = "JIDR_PROCESS_TEST_SLEEPER";

    /// Not a test: the body of [`sleeper`], a child that sleeps until it's
    /// killed. Running this test binary again works on every OS, where a
    /// `sleep` command doesn't.
    #[test]
    #[ignore = "run by sleeper()"]
    fn sleeper_child() {
        if std::env::var_os(SLEEPER_ENV).is_some() {
            std::thread::sleep(std::time::Duration::from_secs(300));
        }
    }

    fn sleeper() -> std::process::Child {
        Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "host::process::tests::sleeper_child"])
            .env(SLEEPER_ENV, "1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn alive_tree_and_terminate() {
        let me = std::process::id();
        assert!(alive(me));
        let mut child = sleeper();
        let pid = child.id();
        assert!(alive(pid));
        assert_eq!(tree(pid).first(), Some(&pid), "the root comes first");
        assert!(tree(me).contains(&pid), "a child of this process");
        assert!(
            list()
                .iter()
                .any(|p| p.pid == pid && p.ppid == Some(me) && p.args.iter().any(|a| a.ends_with("sleeper_child"))),
            "listed with its parent and arguments"
        );
        assert!(terminate(pid, Kill::Hard));
        child.wait().unwrap();
        assert!(!alive(pid));
        assert!(!terminate(pid, Kill::Hard), "nothing left to end");
    }

    #[test]
    fn soft_terminate_ends_a_sleeper() {
        let mut child = sleeper();
        terminate_tree(child.id(), Kill::Soft);
        assert!(child.wait().is_ok());
    }

    #[test]
    fn measures_our_own_footprint() {
        assert!(footprint_mb(std::process::id()).is_some());
    }
}
