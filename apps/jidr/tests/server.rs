//! `jidr server status` against an in-process daemon, and `server install` and
//! `uninstall` against a temporary home with fake service tools (D53).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};

use common::Env;
use jidr_testkit::install_fake;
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

// ---- `server install` and `uninstall` ----------------------------------

const UNIT_GOLDEN: &str = "[Unit]
Description=Jidr daemon (server mode)
After=network.target

[Service]
Type=simple
ExecStart={EXE} daemon --server
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
";

const PLIST_GOLDEN: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>ly.jidr.daemon</string>
  <key>ProgramArguments</key>
  <array>
    <string>{EXE}</string>
    <string>daemon</string>
    <string>--server</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
</dict>
</plist>
"#;

/// A temporary home, fake service tools that log their arguments to one file
/// and fake probes, wired into `env` (which runs `jidr` as `os`).
struct Setup {
    _tmp: tempfile::TempDir,
    env: Env,
    home: PathBuf,
    log: PathBuf,
}

impl Setup {
    fn new(os: &str) -> Self {
        Self::with_systemctl_exit(os, 0)
    }

    fn with_systemctl_exit(os: &str, systemctl_exit: i32) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let bin = tmp.path().join("bin");
        let log = tmp.path().join("calls.log");
        let logged = |exit: i32| {
            let stderr = if exit == 0 { "" } else { "boom\n" };
            json!([{ "log_args_to": log, "exit": exit, "stderr": stderr }])
        };
        let mut env = Env::new();
        env.set_env("HOME", &home);
        env.set_env("JIDR_SERVER_OS", os);
        let tools = [
            ("systemctl", "JIDR_SYSTEMCTL", logged(systemctl_exit)),
            ("loginctl", "JIDR_LOGINCTL", logged(0)),
            ("launchctl", "JIDR_LAUNCHCTL", logged(0)),
            // Probes (not logged): no kvm group, FileVault on, no automatic login.
            ("id", "JIDR_ID", json!([{ "stdout": "me staff\n" }])),
            (
                "fdesetup",
                "JIDR_FDESETUP",
                json!([{ "stdout": "FileVault is On.\n" }]),
            ),
            (
                "defaults",
                "JIDR_DEFAULTS",
                json!([{ "exit": 1, "stderr": "does not exist\n" }]),
            ),
        ];
        for (name, var, rules) in tools {
            let fake = install_fake(&bin, name, &rules).unwrap();
            env.set_env(var, fake);
        }
        Self {
            _tmp: tmp,
            env,
            home,
            log,
        }
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// The file with the `jidr` binary's path replaced by `{EXE}`.
fn golden_form(file: &Path) -> String {
    let content = std::fs::read_to_string(file).unwrap();
    let exe = Path::new(env!("CARGO_BIN_EXE_jidr"));
    let canonical = std::fs::canonicalize(exe).unwrap();
    content
        .replace(exe.to_string_lossy().as_ref(), "{EXE}")
        .replace(canonical.to_string_lossy().as_ref(), "{EXE}")
}

#[test]
fn linux_install_then_uninstall_writes_and_removes_the_unit() {
    let s = Setup::new("linux");
    let unit = s.home.join(".config/systemd/user/jidr.service");

    let r = s.env.ok(&["server", "install"]);
    assert_eq!(r["action"], "installed", "{r}");
    assert_eq!(r["platform"], "linux");
    assert_eq!(golden_form(&unit), UNIT_GOLDEN);
    assert_eq!(
        s.calls(),
        [
            "--user daemon-reload",
            "--user enable --now jidr.service",
            "enable-linger"
        ]
    );
    assert!(r["warnings"].to_string().contains("kvm group"), "{r}");

    // A second install changes nothing and says so.
    let again = s.env.ok(&["server", "install"]);
    assert_eq!(again["action"], "unchanged", "{again}");
    assert_eq!(s.calls().len(), 3);
    let text = s.env.jidr(&["server", "install"]);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains("already installed"), "{text}");
    assert_eq!(s.calls().len(), 3);

    let r = s.env.ok(&["server", "uninstall"]);
    assert_eq!(r["action"], "removed", "{r}");
    assert!(!unit.exists());
    assert_eq!(
        s.calls()[3..],
        ["--user disable --now jidr.service", "--user daemon-reload"]
    );

    // Nothing left to remove.
    let r = s.env.ok(&["server", "uninstall"]);
    assert_eq!(r["action"], "not_installed", "{r}");
    assert_eq!(s.calls().len(), 5);
}

#[cfg(unix)]
#[test]
fn macos_install_then_uninstall_writes_and_removes_the_launch_agent() {
    use std::os::unix::fs::MetadataExt;

    let s = Setup::new("macos");
    let plist = s.home.join("Library/LaunchAgents/ly.jidr.daemon.plist");
    let uid = std::fs::metadata(&s.home).unwrap().uid();

    let r = s.env.ok(&["server", "install"]);
    assert_eq!(r["action"], "installed", "{r}");
    assert_eq!(golden_form(&plist), PLIST_GOLDEN);
    assert_eq!(
        s.calls(),
        [format!("bootstrap gui/{uid} {}", plist.display())]
    );
    let warnings = r["warnings"].to_string();
    assert!(warnings.contains("FileVault is on"), "{warnings}");
    assert!(warnings.contains("Automatic login is off"), "{warnings}");

    let again = s.env.ok(&["server", "install"]);
    assert_eq!(again["action"], "unchanged", "{again}");
    assert_eq!(s.calls().len(), 1);

    let r = s.env.ok(&["server", "uninstall"]);
    assert_eq!(r["action"], "removed", "{r}");
    assert!(!plist.exists());
    assert_eq!(
        s.calls()[1..],
        [format!("bootout gui/{uid}/ly.jidr.daemon")]
    );
}

#[test]
fn a_failing_service_tool_leaves_nothing_installed() {
    let s = Setup::with_systemctl_exit("linux", 1);
    let (code, v) = s.env.json(&["server", "install"]);
    assert_ne!(code, 0, "{v}");
    assert_eq!(v["ok"], false);
    assert!(
        v["error"]["message"].as_str().unwrap().contains("boom"),
        "{v}"
    );
    // A rerun must not take the file for a finished install.
    assert!(!s.home.join(".config/systemd/user/jidr.service").exists());
}

#[test]
fn windows_is_refused_with_a_usage_error() {
    let s = Setup::new("windows");
    for verb in ["install", "uninstall"] {
        let e = s.env.fail(&["server", verb], 2);
        assert!(
            e["message"].as_str().unwrap().contains("Linux and macOS"),
            "{e}"
        );
    }
    assert!(s.calls().is_empty());
}

#[test]
fn install_and_uninstall_refuse_host() {
    let s = Setup::new("linux");
    for verb in ["install", "uninstall"] {
        s.env.fail(&["--host", "mini", "server", verb], 2);
    }
    assert!(s.calls().is_empty());
}
