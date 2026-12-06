//! `jidr daemon dial` (D53): the byte bridge to the local daemon, with piped stdio.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use common::Env;
use serde_json::{Value, json};

/// `jidr [--json] daemon dial` with piped stdio, `home` as `JIDR_HOME` and an empty `HOME`.
fn command(home: &Path, json_flag: bool) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_jidr"));
    if json_flag {
        c.arg("--json");
    }
    c.args(["daemon", "dial"])
        .env("JIDR_HOME", home)
        .env("HOME", home.with_file_name("home"))
        // Never spawn a real daemon from tests.
        .env("JIDR_DAEMON_BIN", "/nonexistent/jidr")
        .env("SSH_CLIENT", "10.0.0.2 5000 22")
        .env("SSH_CONNECTION", "10.0.0.2 5000 10.0.0.1 22")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}

/// The exit code once the child has exited, at most 10 s.
fn exit_code(child: &mut Child) -> i32 {
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().unwrap_or(-1);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    panic!("jidr daemon dial did not exit");
}

#[test]
fn a_hello_from_another_release_is_answered_so_the_connection_is_remote() {
    let env = Env::new();
    let mut child = command(&env.home, false).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let hello = json!({
        "jsonrpc": "2.0", "id": 1, "method": "hello",
        "params": { "version": "0.0.1-other", "client": "dial-test", "protocol": "0.1" },
    });
    writeln!(stdin, "{hello}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["result"]["protocol"], "0.1", "{reply}");

    drop(stdin);
    assert_eq!(exit_code(&mut child), 0);
}

/// Regression: the daemon `dial` starts inherited `JIDR_HOST` from the `ssh`
/// session, `jidr daemon` took it for `--host` and refused to run, so a
/// server that sets it could never start its daemon.
#[test]
fn a_jidr_host_in_the_environment_does_not_stop_the_daemon_dial_starts() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("j");
    // The one test that starts the real daemon, in its own home; it is
    // stopped below.
    let mut child = command(&home, false)
        .env("JIDR_DAEMON_BIN", env!("CARGO_BIN_EXE_jidr"))
        .env("JIDR_HOST", "mini")
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let hello = json!({
        "jsonrpc": "2.0", "id": 1, "method": "hello",
        "params": { "version": "0.0.1-other", "client": "dial-test", "protocol": "0.1" },
    });
    writeln!(stdin, "{hello}").unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let reply: Result<Value, _> = serde_json::from_str(&line);

    let stopped = Command::new(env!("CARGO_BIN_EXE_jidr"))
        .args(["daemon", "stop"])
        .env("JIDR_HOME", &home)
        .env_remove("JIDR_HOST")
        .output()
        .unwrap();
    drop(stdin);
    let code = exit_code(&mut child);
    let out = child.wait_with_output().unwrap();
    let reply = reply.unwrap_or_else(|e| {
        panic!(
            "no hello reply ({e}); stderr {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    assert_eq!(reply["result"]["protocol"], "0.1", "{reply}");
    assert!(stopped.status.success(), "{stopped:?}");
    assert_eq!(code, 0);
}

#[test]
fn closing_stdin_ends_the_process_with_exit_0() {
    let env = Env::new();
    let mut child = command(&env.home, false).spawn().unwrap();
    drop(child.stdin.take());
    assert_eq!(exit_code(&mut child), 0);
}

#[test]
fn no_daemon_that_cannot_start_is_a_typed_error_on_stderr_only() {
    let tmp = tempfile::tempdir().unwrap();
    let mut child = command(&tmp.path().join("j"), true).spawn().unwrap();
    let code = exit_code(&mut child);
    let out = child.wait_with_output().unwrap();
    assert_ne!(code, 0);
    assert!(out.stdout.is_empty(), "stdout: {:?}", out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.starts_with("error: cannot start the daemon"),
        "{stderr}"
    );
}

/// With the server's LaunchAgent installed, a missing daemon is started through
/// `launchctl kickstart` and `dial` does not spawn one itself.
#[cfg(target_os = "macos")]
#[test]
fn a_mac_server_starts_the_daemon_through_launchctl() {
    use std::os::unix::fs::MetadataExt;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let agents = home.join("Library/LaunchAgents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("ly.jidr.daemon.plist"), "<plist/>").unwrap();
    let log = tmp.path().join("launchctl.log");
    let fake = jidr_testkit::install_fake(
        &tmp.path().join("bin"),
        "launchctl",
        &json!([{ "log_args_to": log, "stdout": "" }]),
    )
    .unwrap();

    let mut child = command(&tmp.path().join("j"), false)
        .env("JIDR_LAUNCHCTL", &fake)
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while !log.exists() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    let out = child.wait_with_output().unwrap();

    let uid = std::fs::metadata(&home).unwrap().uid();
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().trim(),
        format!("kickstart gui/{uid}/ly.jidr.daemon")
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("cannot start the daemon"), "{stderr}");
}
