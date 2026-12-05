//! A graceful stop flushes the guest's storage first (#79): `proxy clear`
//! right before `device stop` must survive the next start.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::Harness;
use jidr_testkit::install_fake;
use serde_json::{Value, json};

/// Gives the fake SDK's `adb` new `rules`.
fn replace_adb(h: &Harness, rules: &Value) {
    install_fake(&h.tmp.path().join("studio/platform-tools"), "adb", rules).unwrap();
}

async fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[tokio::test]
async fn stop_syncs_guest_storage_before_shutdown() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "S", "image": "35" }))
        .await;
    let d = c.run("device.start", json!({ "device": "S" })).await;
    let serial = d["runtime"]["adb_serial"].as_str().unwrap().to_string();
    assert_eq!(h.backend.running().len(), 1);

    // An adb whose `shell sync` logs itself, then holds until released.
    let log = h.tmp.path().join("adb.log");
    let release = h.tmp.path().join("release");
    replace_adb(
        &h,
        &json!([
            {
                "args": ["shell", "sync"], "skip_serial": true, "log_args_to": log,
                "wait_for": release, "wait_ms": 10_000, "stdout": "ok\n"
            },
            { "log_args_to": log, "stdout": "ok\n" }
        ]),
    );

    let mut c2 = h.client().await;
    let stop = tokio::spawn(async move { c2.ok("device.stop", json!({ "device": "S" })).await });

    let expected = format!("-s {serial} shell sync");
    wait_for("the guest sync", || {
        read(&log).lines().any(|l| l.trim() == expected)
    })
    .await;
    assert_eq!(
        h.backend.running().len(),
        1,
        "the emulator must still run while the guest syncs"
    );

    std::fs::write(&release, b"").unwrap();
    let s = stop.await.unwrap();
    assert_eq!(s["status"]["state"], "stopped", "{s}");
    assert!(h.backend.running().is_empty());
    h.stop().await;
}

#[tokio::test]
async fn stop_goes_ahead_when_the_guest_sync_fails() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "F", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "F" })).await;
    replace_adb(
        &h,
        &json!([{ "stderr": "error: device offline\n", "exit": 1 }]),
    );
    let s = c.ok("device.stop", json!({ "device": "F" })).await;
    assert_eq!(s["status"]["state"], "stopped", "{s}");
    assert!(h.backend.running().is_empty());
    h.stop().await;
}
