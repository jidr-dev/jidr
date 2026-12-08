//! MCP across hosts (D58): one local and several remote `TestDaemon`s, each
//! behind the one fake `ssh`, which picks the daemon by destination.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

mod common;

use std::time::Duration;

use common::hosts::{HostSpec, MultiHost};
use common::{Mcp, text};
use jidr_client::Client;
use jidr_daemon::testing::TestDaemon;
use jidr_mcp::McpOptions;
use serde_json::{Value, json};

/// The USB phone every fake host has, by the same serial.
const SERIAL: &str = "R5CT1234ABC";
/// A phone plugged in but not authorized: its error comes from the daemon
/// itself and never falls through to simulators (no `xcrun` in tests).
const UNAUTHORIZED: &str = "R5CTUNAUTH";

/// A fake `adb` on `d` with the ready phones `serials`, all `width`×2000
/// (`wm size`) with `log` as their logcat, and [`UNAUTHORIZED`]. The width
/// and the log tell which daemon answered.
fn phones(d: &TestDaemon, serials: &[&str], width: u32, log: &str) {
    let mut devices = String::from("List of devices attached\n");
    for s in serials {
        devices.push_str(&format!(
            "{s}            device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n"
        ));
    }
    devices.push_str(&format!(
        "{UNAUTHORIZED}             unauthorized usb:1-2 transport_id:4\n\n"
    ));
    let wm = format!("Physical size: {width}x2000\n");
    let log = format!("{log}\n");
    let png = small_png();
    jidr_testkit::install_fake_fn(
        &d.studio.join("platform-tools"),
        "adb",
        move |call, reply| {
            match (call.arg(0), call.arg(1)) {
                ("devices", _) => reply.out(&devices),
                ("track-devices", _) => {
                    reply.wait(Duration::from_secs(30));
                }
                ("exec-out", _) => reply.out(&png),
                ("shell", "wm size") => reply.out(&wm),
                ("logcat", _) => reply.out(&log),
                _ => {}
            }
            0
        },
    )
    .unwrap();
}

/// A 10×20 PNG: the screen size comes from `wm size`.
fn small_png() -> Vec<u8> {
    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, 10, 20);
        enc.set_color(png::ColorType::Rgba);
        let mut wr = enc.write_header().unwrap();
        wr.write_image_data(&[90u8; 10 * 20 * 4]).unwrap();
    }
    png
}

/// The screen width `screenshot` reports for `device`.
async fn width(mcp: &Mcp, device: &str) -> Value {
    mcp.ok("screenshot", json!({ "device": device })).await["screen"]["width"].clone()
}

/// The text `logcat_tail` returns for `device`.
async fn log(mcp: &Mcp, device: &str) -> String {
    let r = mcp
        .call("logcat_tail", json!({ "device": device, "lines": 5 }))
        .await;
    assert_ne!(r.is_error, Some(true), "{device}: {}", text(&r));
    text(&r)
}

/// The id a daemon gives itself, asked over its own socket.
async fn host_id(d: &TestDaemon) -> uuid::Uuid {
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    c.daemon().host.as_ref().expect("hello's host").id
}

/// Waits until `rx` sees a reconnect.
async fn reconnected(rx: &mut tokio::sync::watch::Receiver<u64>) {
    tokio::time::timeout(Duration::from_secs(10), rx.changed())
        .await
        .expect("a reconnect within 10 s")
        .unwrap();
}

/// The tooling itself: each host's client reaches its own daemon over the
/// one fake `ssh`, and killing or breaking one host's `ssh` leaves the
/// other alone.
#[tokio::test]
async fn fake_ssh_reaches_a_different_daemon_per_host() {
    let tmp = tempfile::tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        None,
        vec![HostSpec::new("mini"), HostSpec::new("lab")],
    )
    .await;
    let mini = hosts.connect("mini", "test").await.unwrap();
    let lab = hosts.connect("lab", "test").await.unwrap();
    assert!(mini.is_remote() && lab.is_remote());

    let id = |c: &Client| c.daemon().host.as_ref().expect("hello's host").id;
    assert_eq!(id(&mini), host_id(hosts.daemon(Some("mini"))).await);
    assert_eq!(id(&lab), host_id(hosts.daemon(Some("lab"))).await);
    assert_ne!(id(&mini), id(&lab));
    assert_ne!(id(&mini), host_id(hosts.daemon(None)).await);

    // A device made through mini exists on mini only.
    mini.call("device.create", json!({ "name": "OnMini", "image": "35" }))
        .await
        .unwrap();
    let names = |list: serde_json::Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["name"].as_str().map(str::to_owned))
            .collect()
    };
    let on_lab = names(lab.call("device.list", json!({})).await.unwrap());
    assert!(!on_lab.contains(&"OnMini".to_owned()), "{on_lab:?}");

    // Killing mini's ssh: mini reconnects, lab never noticed.
    let mut mini_rx = mini.subscribe_reconnects();
    let lab_rx = lab.subscribe_reconnects();
    hosts.kill_ssh("mini");
    reconnected(&mut mini_rx).await;
    assert!(!hosts.remote("mini").stop_file.exists(), "the fake took it");
    assert!(!lab_rx.has_changed().unwrap(), "lab kept its connection");
    let on_mini = names(mini.call("device.list", json!({})).await.unwrap());
    assert!(on_mini.contains(&"OnMini".to_owned()), "{on_mini:?}");

    // Breaking mini: its calls fail as unreachable, lab still answers.
    hosts.break_host("mini");
    hosts.kill_ssh("mini");
    // The fake polls its stop file, so the first calls may still get through.
    let e = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match mini.call("device.list", json!({})).await {
                Ok(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                Err(e) => break e,
            }
        }
    })
    .await
    .expect("mini's calls fail within 20 s");
    let data = e.data.clone().unwrap_or_default();
    assert_eq!(data["host"], "mini", "{e:?}");
    lab.call("device.list", json!({})).await.unwrap();
    let e = hosts.connect("mini", "test").await.unwrap_err();
    assert_eq!(
        e.data.clone().unwrap_or_default()["ssh"],
        "unreachable",
        "{e:?}"
    );
    hosts.mend_host("mini");
    hosts.connect("mini", "test").await.unwrap();

    drop((mini, lab));
    hosts.stop().await;
}

/// A host saved later is reached once listed; a destination the fake
/// wasn't given fails like a name that doesn't resolve.
#[tokio::test]
async fn fake_ssh_reaches_a_host_listed_later_and_not_an_unknown_one() {
    let tmp = tempfile::tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![HostSpec::new("late").unlisted()]).await;
    let e = hosts.connect("late", "test").await.unwrap_err();
    assert_eq!(e.code, jidr_core::ErrorCode::NotFound, "{e:?}");
    hosts.list("late");
    let late = hosts.connect("late", "test").await.unwrap();
    assert_eq!(
        late.daemon().host.as_ref().unwrap().id,
        host_id(hosts.daemon(Some("late"))).await
    );

    let mut saved = jidr_client::hosts::Hosts::load(&hosts.paths).unwrap();
    saved.add("nohost", "ssh://me@nohost.test").unwrap();
    saved.save(&hosts.paths).unwrap();
    let e = hosts.connect("nohost", "test").await.unwrap_err();
    assert_eq!(
        e.data.clone().unwrap_or_default()["ssh"],
        "unreachable",
        "{e:?}"
    );

    drop(late);
    hosts.stop().await;
}

/// One `jidr mcp` serves this machine and every saved host (D58): the
/// device tools go where the `host/` prefix says, with the prefix removed.
#[tokio::test]
async fn routes_device_tools_by_host_prefix() {
    let tmp = tempfile::tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        None,
        vec![
            HostSpec::new("mini"),
            HostSpec::new("lab"),
            HostSpec::new("down").broken(),
        ],
    )
    .await;
    let nohost = format!("nohost/{SERIAL}");
    // An adb serial can hold a `/`: one whose prefix isn't a host is local.
    phones(
        hosts.daemon(None),
        &[SERIAL, &nohost],
        1000,
        "local says hi",
    );
    phones(hosts.daemon(Some("mini")), &[SERIAL], 1100, "mini says hi");
    phones(hosts.daemon(Some("lab")), &[SERIAL], 1200, "lab says hi");
    let mcp = hosts.mcp().await;

    for (device, want, said) in [
        (SERIAL.to_owned(), 1000, "local says hi"),
        (format!("mini/{SERIAL}"), 1100, "mini says hi"),
        (format!("lab/{SERIAL}"), 1200, "lab says hi"),
        (nohost.clone(), 1000, "local says hi"),
    ] {
        assert_eq!(width(&mcp, &device).await, want, "{device}");
        assert!(log(&mcp, &device).await.contains(said), "{device}");
    }

    let e = mcp
        .err("screenshot", json!({ "device": format!("mini:{SERIAL}") }))
        .await;
    assert_eq!(e["code"], "usage", "{e}");

    // A remote host's own error says which host answered; a local one doesn't.
    let e = mcp
        .err(
            "tap",
            json!({ "device": format!("mini/{UNAUTHORIZED}"), "x": 1, "y": 1 }),
        )
        .await;
    assert_eq!(
        (&e["code"], &e["data"]["host"]),
        (&json!("not_found"), &json!("mini")),
        "{e}"
    );
    assert_eq!(e["data"]["state"], "unauthorized", "{e}");
    let e = mcp.err("ui_dump", json!({ "device": UNAUTHORIZED })).await;
    assert_eq!(e["data"]["host"], Value::Null, "{e}");

    // A host whose `ssh` fails is a tool error naming it, not a crash.
    let e = mcp
        .err("screenshot", json!({ "device": format!("down/{SERIAL}") }))
        .await;
    assert_eq!(e["data"]["host"], "down", "{e}");

    // A connected host that breaks: its calls fail naming it, lab answers.
    hosts.break_host("mini");
    hosts.kill_ssh("mini");
    // The fake polls its stop file, so the first calls may still get through.
    let e = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let r = mcp
                .call("screenshot", json!({ "device": format!("mini/{SERIAL}") }))
                .await;
            if r.is_error == Some(true) {
                break r.structured_content.unwrap_or_default();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("mini's calls fail within 30 s");
    assert_eq!(e["data"]["host"], "mini", "{e}");
    assert_eq!(width(&mcp, &format!("lab/{SERIAL}")).await, 1200);
    assert_eq!(width(&mcp, SERIAL).await, 1000);

    drop(mcp);
    hosts.stop().await;
}

/// `jidr mcp --host mini` serves mini alone: a plain name goes to mini, and
/// another saved host's prefix is `usage`.
#[tokio::test]
async fn routes_everything_to_the_only_host() {
    let tmp = tempfile::tempdir().unwrap();
    let hosts = MultiHost::start(
        tmp.path(),
        None,
        vec![HostSpec::new("mini"), HostSpec::new("lab")],
    )
    .await;
    phones(hosts.daemon(None), &[SERIAL], 1000, "local says hi");
    phones(hosts.daemon(Some("mini")), &[SERIAL], 1100, "mini says hi");
    phones(hosts.daemon(Some("lab")), &[SERIAL], 1200, "lab says hi");
    let mcp = Mcp::connect_targets(hosts.only("mini").await, McpOptions::default()).await;

    assert_eq!(width(&mcp, SERIAL).await, 1100);
    assert_eq!(width(&mcp, &format!("mini/{SERIAL}")).await, 1100);
    assert!(log(&mcp, SERIAL).await.contains("mini says hi"));
    let e = mcp
        .err("screenshot", json!({ "device": format!("lab/{SERIAL}") }))
        .await;
    assert_eq!(e["code"], "usage", "{e}");
    let msg = e["message"].as_str().unwrap();
    assert!(msg.contains("serves only mini"), "{msg}");

    drop(mcp);
    hosts.stop().await;
}

/// A host saved while MCP runs is reached without a restart: its prefix
/// is looked up in `hosts.json` again.
#[tokio::test]
async fn routes_to_a_host_saved_after_start() {
    let tmp = tempfile::tempdir().unwrap();
    let hosts = MultiHost::start(tmp.path(), None, vec![HostSpec::new("late").unlisted()]).await;
    let late = format!("late/{SERIAL}");
    phones(hosts.daemon(None), &[SERIAL, &late], 1000, "local says hi");
    phones(hosts.daemon(Some("late")), &[SERIAL], 1300, "late says hi");
    let mcp = hosts.mcp().await;

    assert_eq!(width(&mcp, &late).await, 1000, "not saved yet: local");
    hosts.list("late");
    assert_eq!(width(&mcp, &late).await, 1300);
    assert!(log(&mcp, &late).await.contains("late says hi"));

    drop(mcp);
    hosts.stop().await;
}
