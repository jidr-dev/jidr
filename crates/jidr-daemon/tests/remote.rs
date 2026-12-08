//! Remote connections (`dial`, D53): the protocol match, the one-shot `dial`
//! line, `host.id` and the audit log, on the fake backend.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use common::{Conn, Harness};
use serde_json::{Value, json};

const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

fn hello(version: &str, protocol: Option<&str>) -> Value {
    let mut p = json!({ "version": version, "client": "remote-test" });
    if let Some(protocol) = protocol {
        p["protocol"] = json!(protocol);
    }
    p
}

/// A connection that sent `dial` first.
async fn dialed(h: &Harness) -> Conn {
    let mut c = h.conn().await;
    c.send_raw(DIAL).await;
    c
}

/// True once the daemon has closed the connection.
async fn closed(c: &mut Conn) -> bool {
    c.read_timeout = Duration::from_secs(5);
    c.try_read().await.is_none()
}

#[tokio::test]
async fn a_dialed_connection_matches_on_protocol_not_release() {
    let h = Harness::start().await;
    let mut c = dialed(&h).await;
    let r = c.call("hello", hello("0.0.1-other", Some("0.1"))).await;
    assert_eq!(r["result"]["protocol"], "0.1", "{r}");
    assert_eq!(h.daemon.remote_count(), 1);

    let mut local = h.conn().await;
    let r = local.call("hello", hello("0.0.1-other", Some("0.1"))).await;
    assert_eq!(r["error"]["data"]["code"], "daemon_stale", "{r}");
    assert!(r["error"]["data"]["details"]["remote"] == json!(false));
    h.stop().await;
}

#[tokio::test]
async fn a_remote_protocol_mismatch_is_stale_with_details_remote() {
    let h = Harness::start().await;
    let mut c = dialed(&h).await;
    let r = c
        .call("hello", hello(jidr_daemon::VERSION, Some("9.9")))
        .await;
    assert_eq!(r["error"]["data"]["code"], "daemon_stale", "{r}");
    assert_eq!(r["error"]["data"]["details"]["remote"], true);
    h.stop().await;
}

#[tokio::test]
async fn a_second_dial_closes_the_connection() {
    let h = Harness::start().await;
    let mut c = dialed(&h).await;
    c.send_raw(DIAL).await;
    assert!(closed(&mut c).await);
    h.stop().await;
}

#[tokio::test]
async fn dial_after_hello_closes_the_connection() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.send_raw(DIAL).await;
    assert!(closed(&mut c).await);
    h.stop().await;
}

#[tokio::test]
async fn dial_after_any_request_closes_the_connection() {
    let h = Harness::start().await;
    let mut c = h.conn().await;
    let r = c.call("device.list", json!({})).await;
    assert!(r.get("error").is_some(), "{r}");
    c.send_raw(DIAL).await;
    assert!(closed(&mut c).await);
    h.stop().await;
}

#[tokio::test]
async fn dial_with_an_id_closes_the_connection() {
    let h = Harness::start().await;
    let mut c = h.conn().await;
    c.send_raw(r#"{"jsonrpc":"2.0","id":1,"method":"dial","params":{}}"#)
        .await;
    assert!(closed(&mut c).await);
    h.stop().await;
}

#[tokio::test]
async fn shutdown_is_refused_on_a_remote_connection() {
    let h = Harness::start().await;
    let mut c = dialed(&h).await;
    let e = c.err("daemon.shutdown", json!({})).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("remote"));
    // The daemon still serves.
    let mut other = h.client().await;
    other.ok("device.list", json!({})).await;
    h.stop().await;
}

#[tokio::test]
async fn host_id_survives_a_restart_on_the_same_data_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let d = jidr_daemon::testing::TestDaemon::start(tmp.path())
            .await
            .unwrap();
        let mut c = Conn::open(&d.paths.endpoint()).await;
        let r = c
            .ok(
                "hello",
                json!({ "version": jidr_daemon::VERSION, "client": "t" }),
            )
            .await;
        let host = &r["host"];
        assert!(!host["name"].as_str().unwrap().is_empty());
        assert_eq!(host["version"], jidr_daemon::VERSION);
        assert!(host["os"].is_string() && host["arch"].is_string());
        ids.push(host["id"].as_str().unwrap().to_string());
        drop(c);
        d.stop().await;
    }
    assert_eq!(ids[0], ids[1]);
    uuid::Uuid::parse_str(&ids[0]).unwrap();
}

#[tokio::test]
async fn remote_connections_and_destructive_commands_are_audited() {
    let h = Harness::start().await;
    let mut c = dialed(&h).await;
    c.ok("hello", hello(jidr_daemon::VERSION, Some("0.1")))
        .await;
    c.ok("device.create", json!({ "name": "A", "image": "35" }))
        .await;
    c.ok("device.delete", json!({ "device": "A" })).await;

    let text = std::fs::read_to_string(h.paths.audit_log()).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(lines[0]["event"], "connection");
    assert_eq!(lines[0]["client"], "remote-test");
    assert_eq!(lines[0]["transport"], "ssh");
    assert_eq!(lines[0]["ssh_client"], "10.0.0.2 5000 22");
    assert_eq!(lines[1]["event"], "command");
    assert_eq!(lines[1]["method"], "device.delete");

    // A local connection adds nothing.
    let mut local = h.client().await;
    local
        .ok("device.create", json!({ "name": "B", "image": "35" }))
        .await;
    local.ok("device.delete", json!({ "device": "B" })).await;
    assert_eq!(
        std::fs::read_to_string(h.paths.audit_log())
            .unwrap()
            .lines()
            .count(),
        2
    );
    h.stop().await;
}
