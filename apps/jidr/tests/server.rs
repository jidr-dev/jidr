//! `jidr server status` against an in-process daemon (D53).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Env;
use serde_json::json;

const KEYS: [&str; 10] = [
    "daemon",
    "server",
    "hypervisor",
    "xcode",
    "sdk",
    "budget",
    "remote_connections",
    "transfers",
    "gui_session",
    "warnings",
];

#[test]
fn status_json_has_every_key_for_a_plain_daemon() {
    let env = Env::new();
    let r = env.ok(&["server", "status"]);
    for k in KEYS {
        assert!(r.get(k).is_some(), "{k} missing in {r}");
    }
    assert_eq!(r["server"], false);
    assert_eq!(r["remote_connections"], 0);
    assert_eq!(r["transfers"]["bytes"], 0);
    assert_eq!(r["transfers"]["max_bytes"], 8192u64 * 1024 * 1024);
    assert!(r["budget"]["budget_mb"].is_number(), "{r}");
    assert!(
        r["sdk"]["installed_images"].as_array().unwrap().len() >= 2,
        "{r}"
    );
    let warnings = r["warnings"].to_string();
    assert!(warnings.contains("server mode"), "{warnings}");
}

#[test]
fn a_server_daemon_reports_server_mode_in_daemon_status_and_server_status() {
    let env = Env::new_server();
    assert_eq!(env.ok(&["daemon", "status"])["server"], true);
    let r = env.ok(&["server", "status"]);
    assert_eq!(r["server"], true);
    assert!(!r["warnings"].to_string().contains("server mode"), "{r}");
}

#[test]
fn daemon_status_has_the_server_fields() {
    let env = Env::new();
    let s = env.ok(&["daemon", "status"]);
    assert_eq!(s["server"], false);
    assert_eq!(s["remote_connections"], 0);
    assert_eq!(s["transfers"]["bytes"], 0);
    assert!(s["gui_session"].is_null() || s["gui_session"].is_boolean());
    if cfg!(not(target_os = "macos")) {
        assert_eq!(s["gui_session"], json!(null));
    }
}

#[test]
fn status_text_lists_the_checks() {
    let env = Env::new();
    let o = env.jidr(&["server", "status"]);
    let t = String::from_utf8_lossy(&o.stdout);
    for needle in [
        "Daemon:",
        "Server mode: no",
        "Hypervisor",
        "Android SDK:",
        "Remote connections: 0",
        "Transfers folder: 0 MB of 8192 MB",
        "Warning:",
    ] {
        assert!(t.contains(needle), "{needle} in {t}");
    }
}
