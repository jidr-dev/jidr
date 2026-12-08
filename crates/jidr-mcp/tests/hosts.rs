//! MCP across hosts (D58): one local and several remote `TestDaemon`s, each
//! behind the one fake `ssh`, which picks the daemon by destination.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

mod common;

use std::time::Duration;

use common::hosts::{HostSpec, MultiHost};
use jidr_client::Client;
use jidr_daemon::testing::TestDaemon;
use serde_json::json;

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
