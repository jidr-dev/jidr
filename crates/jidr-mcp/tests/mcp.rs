//! MCP tools against the fake daemon: tool list, generic commands, D5
//! policy, and the device tools' path through the daemon (D53).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use base64::Engine;
use common::Mcp;
use jidr_daemon::testing::TestDaemon;
use jidr_mcp::McpOptions;
use rmcp::model::ContentBlock;
use serde_json::json;

async fn setup(opts: McpOptions) -> (tempfile::TempDir, TestDaemon, jidr_client::Client, Mcp) {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let human = jidr_client::Client::connect(&d.paths.socket(), "test")
        .await
        .unwrap();
    let agent = jidr_client::Client::connect(&d.paths.socket(), "mcp")
        .await
        .unwrap();
    let mcp = Mcp::connect(agent, opts).await;
    (tmp, d, human, mcp)
}

#[tokio::test]
async fn tools_are_listed_with_annotations() {
    let (_t, d, _h, mcp) = setup(McpOptions::default()).await;
    let tools = mcp.tools().await;
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    for want in [
        "command_list",
        "command_run",
        "jobs_list",
        "jobs_cancel",
        "screenshot",
        "tap",
        "swipe",
        "type_text",
        "press_key",
        "ui_dump",
        "logcat_tail",
        "proxy_set",
        "proxy_clear",
        "ca_cert_install",
        "simulator_lease",
        "simulator_release",
    ] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    for t in &tools {
        let a = t
            .annotations
            .as_ref()
            .unwrap_or_else(|| panic!("{} has no annotations", t.name));
        assert!(
            a.read_only_hint.is_some()
                && a.destructive_hint.is_some()
                && a.open_world_hint.is_some(),
            "{}",
            t.name
        );
        assert_eq!(
            t.input_schema.get("type"),
            Some(&json!("object")),
            "{}",
            t.name
        );
        assert!(t.description.as_ref().is_some_and(|d| d.len() > 10));
    }
    let shot = tools.iter().find(|t| t.name == "screenshot").unwrap();
    assert_eq!(
        shot.annotations.as_ref().unwrap().read_only_hint,
        Some(true)
    );
    d.stop().await;
}

#[tokio::test]
async fn generic_commands_and_jobs() {
    let (_t, d, _h, mcp) = setup(McpOptions::default()).await;
    let list = mcp.ok("command_list", json!({ "prefix": "device." })).await;
    let cmds = list["commands"].as_array().unwrap();
    assert!(
        cmds.iter()
            .all(|c| c["id"].as_str().unwrap().starts_with("device."))
    );
    assert!(
        cmds.iter()
            .any(|c| c["id"] == "device.start" && c["longRunning"] == true)
    );

    let created = mcp
        .ok(
            "command_run",
            json!({ "command": "device.create", "params": { "name": "Bot", "image": "35" } }),
        )
        .await;
    assert_eq!(
        created["agent_owned"], true,
        "devices an agent creates are its own (D5)"
    );
    let started = mcp
        .ok(
            "command_run",
            json!({ "command": "device.start", "params": { "device": "Bot" } }),
        )
        .await;
    assert_eq!(started["status"]["state"], "running", "jobs are waited for");
    let logs = mcp
        .call("logcat_tail", json!({ "device": "Bot", "lines": 5 }))
        .await;
    assert!(common::text(&logs).contains("hello"));

    // A job still running at the timeout comes back as a job.
    let _gate = d.backend.gate_starts();
    mcp.ok(
        "command_run",
        json!({ "command": "device.stop", "params": { "device": "Bot" } }),
    )
    .await;
    let pending = mcp
        .ok(
            "command_run",
            json!({ "command": "device.start", "params": { "device": "Bot" }, "timeout_s": 1 }),
        )
        .await;
    assert_eq!(pending["pending"], true);
    let jobs = mcp.ok("jobs_list", json!({})).await;
    let job = jobs["jobs"][0]["id"].as_str().unwrap().to_string();
    mcp.ok("jobs_cancel", json!({ "job": job })).await;

    // Errors are tool results with a code the agent can act on.
    let e = mcp
        .err(
            "command_run",
            json!({ "command": "device.start", "params": { "device": "nope" } }),
        )
        .await;
    assert_eq!(e["code"], "not_found");
    let e = mcp
        .err(
            "command_run",
            json!({ "command": "device.start", "params": { "devise": "Bot" } }),
        )
        .await;
    assert_eq!(e["code"], "usage");
    let e = mcp
        .err("command_run", json!({ "command": "nope.nope" }))
        .await;
    assert!(e["message"].as_str().unwrap().contains("command_list"));
    for blocked in [
        "daemon.shutdown",
        "events.subscribe",
        "logcat.follow",
        "hello",
    ] {
        let e = mcp.err("command_run", json!({ "command": blocked })).await;
        assert!(
            e["message"].as_str().unwrap().contains("can't be called"),
            "{blocked}"
        );
    }
    let e = mcp.err("tap", json!({ "device": "Bot", "x": 1 })).await;
    assert_eq!(e["code"], "usage", "missing y");
    let e = mcp.err("proxy_set", json!({ "device": "Bot" })).await;
    assert_eq!(e["code"], "usage", "missing port");
    let e = mcp.err("ca_cert_install", json!({ "device": "Bot" })).await;
    assert_eq!(e["code"], "usage", "missing path");
    d.stop().await;
}

#[tokio::test]
async fn destructive_policy_d5() {
    let (_t, d, human, mcp) = setup(McpOptions::default()).await;
    // A device the user made: the agent may use it but not destroy it.
    human
        .call("device.create", json!({ "name": "Users", "image": "35" }))
        .await
        .unwrap();
    mcp.ok(
        "command_run",
        json!({ "command": "device.start", "params": { "device": "Users" } }),
    )
    .await;
    mcp.ok(
        "command_run",
        json!({ "command": "device.stop", "params": { "device": "Users" } }),
    )
    .await;
    for cmd in ["device.delete", "device.reset"] {
        let e = mcp
            .err(
                "command_run",
                json!({ "command": cmd, "params": { "device": "Users" } }),
            )
            .await;
        assert_eq!(e["data"]["policy"], "D5", "{cmd}: {e}");
    }
    // Its own device: allowed.
    mcp.ok(
        "command_run",
        json!({ "command": "device.create", "params": { "name": "Mine", "image": "35" } }),
    )
    .await;
    mcp.ok(
        "command_run",
        json!({ "command": "device.delete", "params": { "device": "Mine" } }),
    )
    .await;
    // Explicitly not agent-owned → refused even though the agent made it.
    mcp.ok("command_run", json!({ "command": "device.create", "params": { "name": "Shared", "image": "35", "agent_owned": false } })).await;
    mcp.err(
        "command_run",
        json!({ "command": "device.delete", "params": { "device": "Shared" } }),
    )
    .await;
    d.stop().await;

    // With --allow-destructive, anything goes.
    let (_t, d, human, mcp) = setup(McpOptions {
        allow_destructive: true,
    })
    .await;
    human
        .call("device.create", json!({ "name": "Users", "image": "35" }))
        .await
        .unwrap();
    mcp.ok(
        "command_run",
        json!({ "command": "device.delete", "params": { "device": "Users" } }),
    )
    .await;
    d.stop().await;
}

/// The MCPB bundle's manifest (packaging/mcp/manifest.json) lists the tools
/// for Claude Desktop and the registries; it must match what the server serves.
#[test]
fn mcpb_manifest_lists_every_tool() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packaging/mcp/manifest.json"
    );
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut listed: Vec<&str> = manifest["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    let served = jidr_mcp::JidrMcp::tools();
    let mut served: Vec<&str> = served.iter().map(|t| t.name.as_ref()).collect();
    listed.sort_unstable();
    served.sort_unstable();
    assert_eq!(listed, served);
}

/// pool_get leases a clone for the MCP session (its daemon connection) and
/// pool_release gives it back; D5 lets the agent release its own clone.
#[tokio::test]
async fn pool_tools_lease_for_the_session() {
    let (_t, d, human, mcp) = setup(McpOptions::default()).await;
    human
        .call(
            "device.create",
            json!({ "name": "Src", "image": "35", "profile": "agent-lean" }),
        )
        .await
        .unwrap();
    let job = human
        .call("device.start", json!({ "device": "Src" }))
        .await
        .unwrap();
    human
        .wait_job(jidr_client::pending_job(&job).unwrap(), None)
        .await
        .unwrap();
    let job = human
        .call(
            "base.create",
            json!({ "from_device": "Src", "name": "Base" }),
        )
        .await
        .unwrap();
    let base = human
        .wait_job(jidr_client::pending_job(&job).unwrap(), None)
        .await
        .unwrap();
    assert_eq!(base.state, jidr_core::JobState::Succeeded, "{base:?}");

    let got = mcp.ok("pool_get", json!({ "base": "Base" })).await;
    assert_eq!(got["lease"]["holder"]["kind"], "connection", "{got}");
    assert!(got["serial"].as_str().unwrap().starts_with("emulator-"));
    let name = got["device"]["name"].as_str().unwrap().to_string();
    mcp.ok("pool_release", json!({ "device": name })).await;
    let leases = human.call("pool.list", json!({})).await.unwrap();
    assert_eq!(leases, json!([]));
    let e = mcp.err("pool_release", json!({})).await;
    assert_eq!(e["code"], "usage", "{e}");
    d.stop().await;
}

/// adb for one ready USB phone: `exec-out screencap` prints `screen.png`
/// from the same folder, `wm size` says 1080×2400.
const PHONE_ADB: &str = r#"#!/bin/bash
dir="$(dirname "$0")"
while [ "$1" = -s ]; do shift 2; done
case "$1" in
  devices) printf 'List of devices attached\nR5CT1234ABC            device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n\n';;
  track-devices) sleep 30;;
  exec-out) cat "$dir/screen.png";;
  shell)
    case "$2" in
      "wm size") echo "Physical size: 1080x2400";;
      *) ;;
    esac;;
  *) ;;
esac
"#;

/// A 1080×2400 PNG, as a phone's `screencap` gives it.
fn phone_screen_png() -> Vec<u8> {
    let (w, h) = (1080u32, 2400u32);
    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, w, h);
        enc.set_color(png::ColorType::Rgba);
        let mut wr = enc.write_header().unwrap();
        wr.write_image_data(&vec![90u8; (w * h * 4) as usize])
            .unwrap();
    }
    png
}

/// #143 regression: the `screenshot` tool returns an image block and its
/// size, now that it goes through the daemon's inline screenshots.
#[tokio::test]
async fn screenshot_returns_an_image_through_the_daemon() {
    let (_t, d, _h, mcp) = setup(McpOptions::default()).await;
    let tools = d.studio.join("platform-tools");
    std::fs::write(tools.join("adb"), PHONE_ADB).unwrap();
    std::fs::write(tools.join("screen.png"), phone_screen_png()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(tools.join("adb"), std::fs::Permissions::from_mode(0o755)).unwrap();

    let shot = mcp
        .call("screenshot", json!({ "device": "R5CT1234ABC" }))
        .await;
    assert_ne!(shot.is_error, Some(true), "{shot:?}");
    let png = shot
        .content
        .iter()
        .find_map(|c| match c {
            ContentBlock::Image(i) => Some(i.data.clone()),
            _ => None,
        })
        .expect("an image");
    let png = base64::engine::general_purpose::STANDARD
        .decode(png)
        .unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let sc = shot.structured_content.clone().unwrap();
    assert_eq!(
        sc,
        json!({ "width": 461, "height": 1024, "screen": { "width": 1080, "height": 2400 } })
    );
    d.stop().await;
}

/// #143 regression: every command the device tools call exists in a daemon
/// with the widgets provider, as `jidr daemon` runs it.
#[tokio::test]
async fn device_tools_call_commands_the_daemon_has() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_with_providers(tmp.path(), vec![jidr_widgets::provider()])
        .await
        .unwrap();
    let c = jidr_client::Client::connect(&d.paths.socket(), "test")
        .await
        .unwrap();
    let list = c.call("commands.list", json!({})).await.unwrap();
    let ids: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    for m in jidr_mcp::device::commands() {
        assert!(ids.contains(&m), "the daemon has no {m}");
    }
    d.stop().await;
}
