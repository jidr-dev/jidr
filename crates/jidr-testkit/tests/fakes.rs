//! The fake tool end to end: a rule file, a Rust handler, and a handler
//! that notices its fake was killed.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use jidr_testkit::{install_fake, install_fake_fn, set_rules};
use serde_json::json;

#[test]
fn rules_answer_calls() {
    let dir = tempfile::tempdir().unwrap();
    let adb = install_fake(
        dir.path(),
        "adb",
        &json!([
            { "args": ["shell", "id*"], "skip_serial": true, "log_args_to": "calls", "stdout": "uid=0\n" },
            { "args": ["emu"], "stderr": "wait={env:JIDR_FAKE_TEST}\n", "exit": 3 },
            { "stdout": "ok\n" }
        ]),
    )
    .unwrap();
    assert!(adb.ends_with(format!("adb{}", std::env::consts::EXE_SUFFIX)));
    let out = Command::new(&adb)
        .args(["-s", "emulator-5554", "shell", "id -u"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "uid=0\n");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("calls")).unwrap(),
        "-s emulator-5554 shell id -u\n"
    );
    let out = Command::new(&adb)
        .arg("emu")
        .env("JIDR_FAKE_TEST", "300")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert_eq!(String::from_utf8_lossy(&out.stderr), "wait=300\n");

    // New rules apply to the next call; installing again reuses the copy.
    set_rules(&adb, &json!([{ "exit": 5 }])).unwrap();
    assert_eq!(Command::new(&adb).status().unwrap().code(), Some(5));
    install_fake(dir.path(), "adb", &json!([{ "exit": 6 }])).unwrap();
    assert_eq!(Command::new(&adb).status().unwrap().code(), Some(6));
}

#[test]
fn a_handler_answers_in_this_process() {
    let dir = tempfile::tempdir().unwrap();
    let simctl = install_fake_fn(dir.path(), "simctl", |call, reply| match call.rest() {
        [cmd, rest @ ..] if cmd == "echo" => {
            reply.out(rest.join(" "));
            reply.err("to stderr");
            0
        }
        _ => 64,
    })
    .unwrap();
    let out = Command::new(&simctl)
        .args(["echo", "a", "b"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "a b");
    assert_eq!(String::from_utf8_lossy(&out.stderr), "to stderr");
    assert_eq!(Command::new(&simctl).status().unwrap().code(), Some(64));
}

#[test]
fn a_handler_sees_its_fake_killed() {
    let dir = tempfile::tempdir().unwrap();
    let gone = Arc::new(AtomicBool::new(false));
    let seen = gone.clone();
    let tool = install_fake_fn(dir.path(), "logcat", move |_, reply| {
        reply.out("started\n");
        if !reply.wait(Duration::from_secs(30)) {
            seen.store(true, Ordering::SeqCst);
        }
        0
    })
    .unwrap();
    let mut child = Command::new(&tool).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    use std::io::BufRead;
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "started\n");
    child.kill().unwrap();
    child.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !gone.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "the handler never noticed");
        std::thread::sleep(Duration::from_millis(20));
    }
}
