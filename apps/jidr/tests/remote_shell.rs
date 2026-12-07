//! `jidr phone shell mini/<serial>` without a command (D53, #136): an
//! interactive shell opens a `physical.shell` pipe on the server instead of
//! being refused; `jidr device shell` on an emulator, on the server itself and
//! through a `shell` pipe (with a command: no PTY). Two `TestDaemon` homes joined by a fake `ssh` that runs the
//! real `jidr daemon dial`; the server's adb is a fake tool. Stdin is never a
//! terminal here, so there is no PTY and no raw mode (GAPS ST-9).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

mod common;

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use common::Env;
use jidr_testkit::{install_fake, set_rules};
use serde_json::{Value, json};

const JIDR: &str = env!("CARGO_BIN_EXE_jidr");
const PHONE: &str = "R5CT1234ABC";
const PHONE_LINE: &str = "List of devices attached\nR5CT1234ABC device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n\n";

struct Rig {
    client: Env,
    server: Env,
    ssh: PathBuf,
    log: PathBuf,
    _tmp: tempfile::TempDir,
}

/// A server with a ready phone and a running emulator `Pixel`, whose
/// `adb shell` prints a line and logs its arguments, and a laptop that knows
/// it as `mini`.
fn rig(exit: i32) -> Rig {
    let server = Env::new();
    let mut client = Env::new();
    let tmp = tempfile::tempdir().unwrap();
    let home = server.home.to_str().unwrap().to_owned();
    let ssh_home = server
        .home
        .with_file_name("home")
        .to_str()
        .unwrap()
        .to_owned();
    let ssh = install_fake(
        &tmp.path().join("bin"),
        "ssh",
        &json!([{
            "exec": JIDR,
            "exec_args": ["daemon", "dial"],
            "exec_env": {
                "JIDR_HOME": home,
                "HOME": ssh_home,
                "JIDR_DAEMON_BIN": "/nonexistent/jidr",
                "SSH_CLIENT": "10.0.0.2 5000 22",
                "SSH_CONNECTION": "10.0.0.2 5000 10.0.0.1 22",
            },
        }]),
    )
    .unwrap();
    client.set_env("JIDR_SSH", &ssh);
    client.ok(&["remote", "add", "mini", "ssh://me@mini.example"]);
    let log = tmp.path().join("adb.log");
    set_rules(
        &server.studio().join(format!(
            "platform-tools/adb{}",
            std::env::consts::EXE_SUFFIX
        )),
        &json!([
            { "args": ["devices"], "stdout": PHONE_LINE },
            {
                "args": ["shell"], "skip_serial": true, "log_args_to": log,
                "stdout": "phone says hi\n", "exit": exit
            },
        ]),
    )
    .unwrap();
    server.ok(&["device", "create", "Pixel", "--image", "35"]);
    server.ok(&["device", "start", "Pixel"]);
    Rig {
        client,
        server,
        ssh,
        log,
        _tmp: tmp,
    }
}

impl Rig {
    /// `jidr <args>` as the laptop runs it, stdin a pipe that holds `stdin`.
    fn run(&self, args: &[&str], stdin: &str) -> std::process::Output {
        let mut child = Command::new(JIDR)
            .args(args)
            .env("JIDR_HOME", &self.client.home)
            .env("JIDR_SSH", &self.ssh)
            .env("JIDR_DAEMON_BIN", "/nonexistent/jidr")
            .env_remove("JIDR_HOST")
            .env_remove("JIDR_RESTART_STALE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

#[test]
fn an_interactive_phone_shell_on_a_host_opens_a_shell_pipe() {
    let rig = rig(0);
    let target = format!("mini/{PHONE}");
    let o = rig.run(&["phone", "shell", &target], "echo hi\n");
    assert_eq!(
        o.status.code(),
        Some(0),
        "stderr {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout), "phone says hi\n");
    // No command, no PTY flag: adb was started as `-s <serial> shell`.
    let logged = std::fs::read_to_string(&rig.log).unwrap();
    assert_eq!(logged.trim_end(), format!("-s {PHONE} shell"));
    let _ = &rig.server;
}

#[test]
fn the_shells_exit_code_is_the_commands_exit_code() {
    let rig = rig(7);
    let target = format!("mini/{PHONE}");
    let o = rig.run(&["phone", "shell", &target], "");
    assert_eq!(o.status.code(), Some(7));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "phone says hi\n");
}

#[test]
fn an_unknown_phone_is_not_found_and_leaves_no_shell() {
    let rig = rig(0);
    let o = rig.run(&["--json", "phone", "shell", "mini/NOPE"], "");
    assert_eq!(o.status.code(), Some(3));
    let v: Value = serde_json::from_str(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .last()
            .unwrap_or("null"),
    )
    .unwrap();
    assert_eq!(v["error"]["code"], "not_found", "{v}");
}

#[test]
fn a_device_shell_command_on_a_host_prints_the_adbs_output_and_exits_with_its_code() {
    let rig = rig(5);
    let serial = rig.server.ok(&["device", "connect-info", "Pixel"])["adb_serial"]
        .as_str()
        .unwrap()
        .to_owned();
    let o = rig.run(&["device", "shell", "mini/Pixel", "echo", "hi"], "");
    assert_eq!(
        o.status.code(),
        Some(5),
        "stderr {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout), "phone says hi\n");
    // A command runs with no PTY: `adb -s <serial> shell echo hi`.
    let logged = std::fs::read_to_string(&rig.log).unwrap();
    assert_eq!(logged.trim_end(), format!("-s {serial} shell echo hi"));
}

#[test]
fn an_interactive_device_shell_on_a_host_opens_a_shell_pipe() {
    let rig = rig(0);
    let serial = rig.server.ok(&["device", "connect-info", "Pixel"])["adb_serial"]
        .as_str()
        .unwrap()
        .to_owned();
    let o = rig.run(&["device", "shell", "mini/Pixel"], "echo hi\n");
    assert_eq!(
        o.status.code(),
        Some(0),
        "stderr {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout), "phone says hi\n");
    let logged = std::fs::read_to_string(&rig.log).unwrap();
    assert_eq!(logged.trim_end(), format!("-s {serial} shell"));
}

#[test]
fn a_device_shell_on_a_stopped_device_is_not_found() {
    let rig = rig(0);
    rig.server.ok(&["device", "stop", "Pixel"]);
    let o = rig.run(&["--json", "device", "shell", "mini/Pixel", "id"], "");
    assert_eq!(o.status.code(), Some(3));
}

#[test]
fn a_local_device_shell_runs_the_daemons_adb_on_this_machine() {
    let rig = rig(0);
    let serial = rig.server.ok(&["device", "connect-info", "Pixel"])["adb_serial"]
        .as_str()
        .unwrap()
        .to_owned();
    let o = rig.server.jidr(&["device", "shell", "Pixel", "echo", "hi"]);
    assert_eq!(
        o.status.code(),
        Some(0),
        "stderr {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&o.stdout), "phone says hi\n");
    let logged = std::fs::read_to_string(&rig.log).unwrap();
    assert_eq!(logged.trim_end(), format!("-s {serial} shell echo hi"));
    let _ = &rig.client;
}
