//! `jidr server`: set up and check a computer that serves its devices to
//! remote hosts (D53). The report is built from commands the daemon already
//! has (`daemon.status`, `sdk.status`, `host.budget`, `simulator.runtimes`),
//! so it describes the daemon the client is connected to, here or on a
//! `--host`.

use jidr_client::Client;
use jidr_core::JidrResult;
use serde_json::{Value, json};

use crate::output;

/// `jidr server status`: asks the daemon and puts the answers together.
pub async fn status(c: &Client) -> JidrResult<Value> {
    let daemon = c.call("daemon.status", json!({})).await?;
    let sdk = c.call("sdk.status", json!({})).await?;
    let budget = c.call("host.budget", json!({})).await?;
    // Xcode only matters on a Mac: simulators need its `simctl`.
    let xcode = if daemon["os"] == "macos" {
        Some(
            c.call("simulator.runtimes", json!({}))
                .await
                .map_err(|e| e.message),
        )
    } else {
        None
    };
    Ok(report(&daemon, &sdk, &budget, xcode))
}

/// Puts the daemon's answers into the report. `xcode` is `None` off macOS,
/// else the result of `simulator.runtimes` or its error message.
pub fn report(
    daemon: &Value,
    sdk: &Value,
    budget: &Value,
    xcode: Option<Result<Value, String>>,
) -> Value {
    let hypervisor = json!({
        "kind": match daemon["os"].as_str() {
            Some("macos") => "hvf",
            Some("windows") => "whpx",
            _ => "kvm",
        },
        "ready": sdk["hypervisor"].as_bool().unwrap_or(false),
        "problem": sdk["hypervisor_problem"],
    });
    let xcode = match xcode {
        None => Value::Null,
        Some(Ok(runtimes)) => json!({
            "ready": true,
            "problem": null,
            "runtimes": runtimes.as_array().map_or(0, Vec::len),
        }),
        Some(Err(message)) => json!({ "ready": false, "problem": message, "runtimes": 0 }),
    };
    let mut r = json!({
        "daemon": {
            "version": daemon["version"],
            "pid": daemon["pid"],
            "uptime_s": daemon["uptime_s"],
            "socket": daemon["socket"],
            "os": daemon["os"],
        },
        "server": daemon["server"].as_bool().unwrap_or(false),
        "hypervisor": hypervisor,
        "xcode": xcode,
        "sdk": {
            "tools_sdk": sdk["tools_sdk"],
            "emulator_version": sdk["emulator_version"],
            "installed_images": sdk["installed_images"],
        },
        "budget": budget,
        "remote_connections": daemon["remote_connections"],
        "transfers": daemon["transfers"],
        "gui_session": daemon["gui_session"],
    });
    r["warnings"] = json!(warnings(&r));
    r
}

fn warnings(r: &Value) -> Vec<String> {
    let mut w = Vec::new();
    if r["server"] != true {
        w.push(
            "The daemon isn't in server mode, so it exits when idle; run `jidr daemon --server`"
                .to_owned(),
        );
    }
    if r["hypervisor"]["ready"] != true {
        let kind = r["hypervisor"]["kind"].as_str().unwrap_or("kvm");
        let problem = r["hypervisor"]["problem"].as_str().unwrap_or("");
        w.push(
            format!("Hardware virtualization ({kind}) isn't usable. {problem}")
                .trim()
                .to_owned(),
        );
    }
    if r["xcode"]["ready"] == false {
        w.push(format!(
            "Xcode's simulator tools aren't usable: {}",
            r["xcode"]["problem"].as_str().unwrap_or("unknown error")
        ));
    }
    if r["sdk"]["tools_sdk"].is_null() {
        w.push("No Android SDK with an emulator: run `jidr sdk install`".to_owned());
    } else if r["sdk"]["installed_images"]
        .as_array()
        .is_none_or(Vec::is_empty)
    {
        w.push("No system image is installed: run `jidr image install`".to_owned());
    }
    if r["gui_session"] == false {
        w.push(
            "The daemon has no GUI session: emulators and simulators need a logged-in user on this Mac (log in, or turn on automatic login)"
                .to_owned(),
        );
    }
    let (bytes, max) = (
        r["transfers"]["bytes"].as_u64().unwrap_or(0),
        r["transfers"]["max_bytes"].as_u64().unwrap_or(0),
    );
    if max > 0 && bytes >= max {
        w.push(
            "The transfers folder is full: uploads are refused until files are deleted or `transfers_max_mb` is raised"
                .to_owned(),
        );
    }
    w
}

fn mb(bytes: &Value) -> String {
    format!("{} MB", bytes.as_u64().unwrap_or(0) / (1024 * 1024))
}

pub fn text(r: &Value) -> String {
    let yes_no = |b: bool| if b { "yes" } else { "no" };
    let mut lines = vec![
        format!(
            "Daemon: {} (pid {}, up {} s, {})",
            r["daemon"]["version"].as_str().unwrap_or("?"),
            r["daemon"]["pid"],
            r["daemon"]["uptime_s"],
            r["daemon"]["os"].as_str().unwrap_or("?"),
        ),
        format!("Server mode: {}", yes_no(r["server"] == true)),
    ];
    let h = &r["hypervisor"];
    lines.push(format!(
        "Hypervisor ({}): {}",
        h["kind"].as_str().unwrap_or("?"),
        if h["ready"] == true {
            "ready"
        } else {
            "not usable"
        }
    ));
    if !r["xcode"].is_null() {
        lines.push(format!(
            "Xcode: {}",
            if r["xcode"]["ready"] == true {
                format!("ready ({} simulator runtimes)", r["xcode"]["runtimes"])
            } else {
                "not usable".to_owned()
            }
        ));
    }
    lines.push(format!(
        "Android SDK: {}",
        match r["sdk"]["tools_sdk"].as_str() {
            Some(p) => match r["sdk"]["emulator_version"].as_str() {
                Some(v) => format!("{p} (emulator {v})"),
                None => p.to_owned(),
            },
            None => "not installed".to_owned(),
        }
    ));
    let images: Vec<&str> = r["sdk"]["installed_images"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    lines.push(if images.is_empty() {
        "Images: none installed".to_owned()
    } else {
        format!("Images: {}", images.join(", "))
    });
    lines.push(
        output::budget(&r["budget"])
            .lines()
            .next()
            .unwrap_or("")
            .to_owned(),
    );
    lines.push(format!("Remote connections: {}", r["remote_connections"]));
    lines.push(format!(
        "Transfers folder: {} of {}",
        mb(&r["transfers"]["bytes"]),
        mb(&r["transfers"]["max_bytes"])
    ));
    if let Some(g) = r["gui_session"].as_bool() {
        lines.push(format!("GUI session: {}", yes_no(g)));
    }
    for w in r["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        lines.push(format!("Warning: {w}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daemon(os: &str, server: bool, gui: Value) -> Value {
        json!({
            "version": "1.0.0", "pid": 7, "uptime_s": 3, "socket": "/s", "os": os,
            "server": server, "remote_connections": 2,
            "transfers": { "bytes": 3 * 1024 * 1024, "max_bytes": 8192u64 * 1024 * 1024 },
            "gui_session": gui,
        })
    }

    fn sdk(ready: bool) -> Value {
        json!({
            "tools_sdk": "/sdk", "emulator_version": "35.1",
            "hypervisor": ready,
            "hypervisor_problem": if ready { Value::Null } else { json!("add yourself to the kvm group") },
            "installed_images": ["system-images;android-35;google_apis;arm64-v8a"],
        })
    }

    #[test]
    fn a_healthy_linux_server_has_no_warnings() {
        let budget = json!({ "used_mb": 0, "budget_mb": 1024, "budget_percent": 75, "total_mb": 2048, "available_mb": 1024 });
        let r = report(
            &daemon("linux", true, Value::Null),
            &sdk(true),
            &budget,
            None,
        );
        assert_eq!(r["warnings"], json!([]), "{r}");
        assert_eq!(r["hypervisor"]["kind"], "kvm");
        assert!(r["xcode"].is_null());
        let t = text(&r);
        assert!(t.contains("Server mode: yes"), "{t}");
        assert!(t.contains("Remote connections: 2"), "{t}");
        assert!(t.contains("Transfers folder: 3 MB of 8192 MB"), "{t}");
        assert!(!t.contains("GUI session"), "{t}");
    }

    #[test]
    fn warns_about_a_plain_daemon_a_missing_gui_session_and_a_broken_hypervisor() {
        let r = report(
            &daemon("macos", false, json!(false)),
            &sdk(false),
            &json!({}),
            Some(Err("no simctl".into())),
        );
        let w = r["warnings"].to_string();
        for needle in ["server mode", "hvf", "Xcode", "GUI session"] {
            assert!(w.contains(needle), "{needle} in {w}");
        }
        assert!(text(&r).contains("Warning: The daemon has no GUI session"));
    }
}
