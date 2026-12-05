//! `fingerprint.scenario` (D52, #22) offline: a daemon with the fake
//! backend and a fake `adb` that answers `dumpsys fingerprint` from a file
//! and records every call, so the tests see which acquired code reaches the
//! injector, when the dex is pushed and what is refused. The real injector
//! on a real emulator is in `widgets_emulator.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// `JIDR_HELPER_DIR` points the daemon at a fake dex. It is set before the
// daemon starts any thread, and nextest runs each test in its own process.
#![allow(unsafe_code)]

use std::path::PathBuf;

use jidr_client::Client;
use jidr_core::ErrorCode;
use jidr_daemon::testing::TestDaemon;
use jidr_helper::host::HELPER_DIR_ENV;
use serde_json::{Value, json};

const FAKE_ADB: &str = r#"#!/bin/sh
dir="$(dirname "$0")/fp"
while [ "$1" = -s ]; do shift 2; done
echo "$*" >> "$dir/log"
case "$1" in
  push) cp "$2" "$dir/pushed"; echo "1 file pushed";;
  shell)
    case "$2" in
      "getprop service.bootanim.exit") echo 1;;
      "dumpsys fingerprint") cat "$dir/dumpsys";;
      "sha256sum "*)
        [ -f "$dir/pushed" ] || exit 1
        sha256sum "$dir/pushed" 2>/dev/null || shasum -a 256 "$dir/pushed";;
      *app_process*)
        echo "ok sensor=0 user=0"
        exit "$(cat "$dir/exit" 2>/dev/null || echo 0)";;
      *) echo ok;;
    esac;;
  *) echo ok;;
esac
"#;

/// API 35 while Settings' BiometricPrompt runs, one finger enrolled.
const AIDL_LISTENING: &str = r#"Dumping for sensorId: 0, provider: FingerprintProvider
{"service":"FingerprintProvider\/default","prints":[{"id":0,"count":1,"accept":0,"reject":0}]}
Current operation: {[11] com.android.server.biometrics.sensors.fingerprint.aidl.FingerprintAuthenticationClient, proto=3, owner=com.android.settings, userId=0}, State: 2
"#;

/// API 31, idle, one finger enrolled.
const HIDL_IDLE: &str = r#"Dumping for sensorId: 0, provider: Fingerprint21
{"service":"Fingerprint21","isUdfps":false,"prints":[{"id":0,"count":1,"accept":0,"reject":0}]}
Current operation: null
"#;

struct Setup {
    _tmp: tempfile::TempDir,
    d: TestDaemon,
    c: Client,
    /// The fake `adb`'s files: `log`, `dumpsys`, `pushed`, `exit`.
    fp: PathBuf,
}

/// A running device `P` whose `dumpsys fingerprint` prints `dumpsys`; with
/// `dex`, a built injector is where the daemon looks.
async fn setup(dumpsys: &str, dex: bool) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let helper = tmp.path().join("helper");
    std::fs::create_dir_all(&helper).unwrap();
    if dex {
        std::fs::write(helper.join("jidr-fingerprint.dex"), b"dex\n035 fake").unwrap();
    }
    // SAFETY: no other thread exists yet; see the file's note.
    unsafe { std::env::set_var(HELPER_DIR_ENV, &helper) };
    let d = TestDaemon::start_with_providers(tmp.path(), vec![jidr_widgets::provider()])
        .await
        .unwrap();
    let adb = d.studio.join("platform-tools/adb");
    let fp = adb.parent().unwrap().join("fp");
    std::fs::create_dir_all(&fp).unwrap();
    std::fs::write(fp.join("dumpsys"), dumpsys).unwrap();
    std::fs::write(&adb, FAKE_ADB).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    c.call("device.create", json!({ "name": "P", "image": "35" }))
        .await
        .unwrap();
    c.run("device.start", json!({ "device": "P" }), |_| {})
        .await
        .unwrap();
    Setup {
        _tmp: tmp,
        d,
        c,
        fp,
    }
}

impl Setup {
    async fn scenario(&self, params: Value) -> jidr_core::JidrResult<Value> {
        let mut p = json!({ "device": "P" });
        if let (Some(p), Some(extra)) = (p.as_object_mut(), params.as_object()) {
            p.extend(extra.clone());
        }
        self.c.call("fingerprint.scenario", p).await
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.fp.join("log")).unwrap_or_default()
    }

    /// The acquired codes the injector was run with, in order.
    fn codes(&self) -> Vec<String> {
        self.log()
            .lines()
            .filter_map(|l| l.split("dev.jidr.fingerprint.Main acquired ").nth(1))
            .map(|rest| {
                rest.split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect()
    }

    fn pushes(&self) -> usize {
        self.log()
            .lines()
            .filter(|l| l.starts_with("push "))
            .count()
    }
}

#[tokio::test]
async fn aidl_devices_get_aidl_codes_and_the_dex_is_pushed_once() {
    let s = setup(AIDL_LISTENING, true).await;
    let v = s.scenario(json!({ "scenario": "dirty" })).await.unwrap();
    assert_eq!(v, json!({ "scenario": "dirty", "delivered": true }));
    for scenario in ["partial", "insufficient", "too_slow", "too_fast"] {
        s.scenario(json!({ "scenario": scenario })).await.unwrap();
    }
    // AcquiredInfo: SENSOR_DIRTY 4, PARTIAL 2, INSUFFICIENT 3, TOO_SLOW 5, TOO_FAST 6.
    assert_eq!(s.codes(), ["4", "2", "3", "5", "6"]);
    // Pushed to /data/local/tmp once; later calls find the same build there.
    assert_eq!(s.pushes(), 1, "{}", s.log());
    assert!(
        s.log().contains("push ") && s.log().contains("/data/local/tmp/jidr-fingerprint.dex"),
        "{}",
        s.log()
    );
    // It runs as the shell user: no `su`, no `adb root`.
    assert!(!s.log().contains("su -c") && !s.log().lines().any(|l| l == "root"));
    s.d.stop().await;
}

#[tokio::test]
async fn hidl_devices_get_framework_codes_and_say_when_nothing_listens() {
    let s = setup(HIDL_IDLE, true).await;
    let v = s.scenario(json!({ "scenario": "partial" })).await.unwrap();
    assert_eq!(v, json!({ "scenario": "partial", "delivered": false }));
    s.scenario(json!({ "scenario": "too_fast" })).await.unwrap();
    // FINGERPRINT_ACQUIRED_PARTIAL 1, FINGERPRINT_ACQUIRED_TOO_FAST 5.
    assert_eq!(s.codes(), ["1", "5"]);
    s.d.stop().await;
}

#[tokio::test]
async fn refuses_without_a_sensor_an_enrolled_finger_or_a_built_dex() {
    // No enrolled finger: refused before anything is pushed.
    let s = setup(&HIDL_IDLE.replace("\"count\":1", "\"count\":0"), true).await;
    let e = s
        .scenario(json!({ "scenario": "dirty" }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage);
    assert!(e.message.contains("enrolled"), "{}", e.message);
    // No fingerprint provider at all (`hw.fingerprint=no`).
    std::fs::write(s.fp.join("dumpsys"), "").unwrap();
    let e = s
        .scenario(json!({ "scenario": "dirty" }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage);
    assert!(e.message.contains("no fingerprint sensor"), "{}", e.message);
    assert_eq!(s.pushes(), 0);
    assert!(s.codes().is_empty());
    s.d.stop().await;

    // The injector isn't built: says how to build it.
    let s = setup(AIDL_LISTENING, false).await;
    let e = s
        .scenario(json!({ "scenario": "dirty" }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(
        e.message.contains("cargo xtask fingerprint-dex"),
        "{}",
        e.message
    );
    s.d.stop().await;
}

#[tokio::test]
async fn checks_params_and_reports_injector_failures() {
    let s = setup(AIDL_LISTENING, true).await;
    for bad in [
        json!({ "scenario": "wet" }),
        json!({ "scenario": "recognized", "finger": 11 }),
        json!({ "scenario": "dirty", "finger": 2 }),
    ] {
        let e = s.scenario(bad.clone()).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "{bad}: {}", e.message);
    }
    // The injector found no sensor (exit 3), or failed some other way.
    std::fs::write(s.fp.join("exit"), "3").unwrap();
    let e = s
        .scenario(json!({ "scenario": "dirty" }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage);
    std::fs::write(s.fp.join("exit"), "1").unwrap();
    let e = s
        .scenario(json!({ "scenario": "dirty" }))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Unexpected);
    assert!(e.message.contains("exit 1"), "{}", e.message);
    s.d.stop().await;
}
