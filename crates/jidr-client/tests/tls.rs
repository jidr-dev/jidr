//! `jidr://` hosts over TLS and `pair_host` (D57), against a server
//! `TestDaemon` listening on a reserved `127.0.0.1` port. Unix only: the
//! listener doesn't run on Windows.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use jidr_client::hosts::Hosts;
use jidr_client::ssh::SshOptions;
use jidr_client::stream::StreamOpenParams;
use jidr_client::{Client, pair_host};
use jidr_core::{ErrorCode, JidrError, JidrPaths};
use jidr_daemon::testing::TestDaemon;
use jidr_tls::KeyPair;
use serde_json::{Value, json};

/// A free port on 127.0.0.1: bound, read, released.
fn reserve_addr() -> SocketAddr {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap()
}

/// The client install's own data folder.
fn client_paths(tmp: &Path) -> JidrPaths {
    JidrPaths::under(tmp.join("client"))
}

/// Short reconnect backoff; a call waits up to a minute for a reconnect.
fn opts() -> SshOptions {
    SshOptions {
        program: None,
        reconnect_start: Some(Duration::from_millis(50)),
        reconnect_max: Some(Duration::from_millis(200)),
        reconnect_wait: Some(Duration::from_secs(60)),
    }
}

/// A server daemon on `tmp` and a local client of it.
async fn server(tmp: &Path) -> (TestDaemon, Client) {
    let d = TestDaemon::start_in_server_mode(tmp).await.unwrap();
    let local = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    (d, local)
}

/// A server daemon listening on a reserved port, and a local client of it.
async fn listening(tmp: &Path) -> (TestDaemon, Client, SocketAddr) {
    let addr = reserve_addr();
    let (d, local) = server(tmp).await;
    let r = local
        .call("server.listen", json!({ "addr": addr.to_string() }))
        .await
        .unwrap();
    assert_eq!(r["listening"], true, "{r}");
    (d, local, addr)
}

/// A fresh pairing token: `{token, url, …}`.
async fn pairing(local: &Client) -> Value {
    local.call("server.pair", json!({})).await.unwrap()
}

/// Pairs the client install on `tmp` as the host `mini` and connects to it.
async fn paired_client(tmp: &Path, local: &Client) -> Client {
    let t = pairing(local).await;
    let cp = client_paths(tmp);
    pair_host(
        &cp,
        "mini",
        t["url"].as_str().unwrap(),
        t["token"].as_str().unwrap(),
        None,
    )
    .await
    .unwrap();
    Client::connect_host_with(&cp, "mini", "test", &opts())
        .await
        .unwrap()
}

/// Waits until the TLS listener of a restarted daemon accepts connections.
async fn wait_listening(addr: SocketAddr) {
    for _ in 0..500 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("nothing listens on {addr}");
}

/// Waits for the client to give up reconnecting, and returns why. A failure
/// a retry can fix would keep `wait_connected` waiting (a minute here).
async fn stopped_reconnecting(c: &Client) -> JidrError {
    for _ in 0..100 {
        match tokio::time::timeout(Duration::from_secs(5), c.wait_connected()).await {
            // Not noticed yet: a call meets the closed connection.
            Ok(Ok(())) => {
                let _ = c.call("device.list", json!({})).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(Err(e)) => return e,
            Err(_) => panic!("the client is still reconnecting"),
        }
    }
    panic!("the connection never broke");
}

fn details<'a>(e: &'a JidrError, key: &str) -> Option<&'a str> {
    e.data.as_ref().and_then(|d| d[key].as_str())
}

#[tokio::test]
async fn a_paired_host_connects_over_tls_and_the_server_names_the_client() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, local, addr) = listening(tmp.path()).await;
    let t = pairing(&local).await;
    assert_eq!(t["url"], format!("jidr://{addr}"));
    let cp = client_paths(tmp.path());

    let hello = pair_host(
        &cp,
        "mini",
        t["url"].as_str().unwrap(),
        t["token"].as_str().unwrap(),
        None,
    )
    .await
    .unwrap();
    assert!(hello.host.is_some(), "{hello:?}");

    // Saved with the server's pin; the client key was made on first use.
    let hosts = Hosts::load(&cp).unwrap();
    let host = hosts.get("mini").unwrap();
    assert_eq!(host.url, format!("jidr://{addr}"));
    assert_eq!(host.pin.as_deref(), t["pin"].as_str());
    let key = KeyPair::load_or_create(&cp.client_key_file()).unwrap();

    let c = Client::connect_host_with(&cp, "mini", "test", &opts())
        .await
        .unwrap();
    assert!(c.is_remote());
    assert!(c.daemon().host.is_some(), "{:?}", c.daemon());
    c.call("device.list", json!({})).await.unwrap();

    // The host's alias isn't sent: the server picked `client-<8 hex>`.
    let clients = local.call("server.clients", json!({})).await.unwrap();
    let clients = clients.as_array().unwrap();
    assert_eq!(clients.len(), 1, "{clients:?}");
    let expected = format!("client-{}", hex::encode(&key.pin().as_bytes()[..4]));
    assert_eq!(clients[0]["name"], expected, "{clients:?}");
    assert_eq!(clients[0]["pin"], key.pin().to_string(), "{clients:?}");
    assert_eq!(clients[0]["connected"], true, "{clients:?}");

    // Streams dial their own TLS connection: a stopped device is typed.
    let e = c
        .open_stream(StreamOpenParams {
            kind: "pipe".into(),
            target: "adb".into(),
            device: "nope".into(),
            command: None,
            tty: None,
            rows: None,
            cols: None,
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");

    drop(c);
    drop(local);
    d.stop().await;
}

#[tokio::test]
async fn the_client_reconnects_after_the_server_restarts() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, local, addr) = listening(tmp.path()).await;
    let c = paired_client(tmp.path(), &local).await;
    c.call("device.list", json!({})).await.unwrap();
    let mut reconnects = c.subscribe_reconnects();

    drop(local);
    d.stop().await;
    // The listener comes back from `listen.json` on the same port.
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    wait_listening(addr).await;

    tokio::time::timeout(Duration::from_secs(10), reconnects.wait_for(|n| *n >= 1))
        .await
        .expect("no reconnect within 10 s")
        .unwrap();
    c.call("device.list", json!({})).await.unwrap();

    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn an_edited_pin_is_pin_mismatch() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, local, _) = listening(tmp.path()).await;
    let c = paired_client(tmp.path(), &local).await;
    drop(c);

    let cp = client_paths(tmp.path());
    let file = cp.hosts_file();
    let mut hosts: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    hosts["hosts"][0]["pin"] = json!(KeyPair::generate().unwrap().pin().to_string());
    std::fs::write(&file, hosts.to_string()).unwrap();

    let e = Client::connect_host_with(&cp, "mini", "test", &opts())
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Unexpected, "{e:?}");
    assert_eq!(details(&e, "tls"), Some("pin_mismatch"), "{e:?}");
    assert_eq!(details(&e, "host"), Some("mini"), "{e:?}");

    drop(local);
    d.stop().await;
}

#[tokio::test]
async fn a_changed_server_key_stops_the_reconnecting() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, local, addr) = listening(tmp.path()).await;
    let c = paired_client(tmp.path(), &local).await;

    let key_file = d.paths.server_key_file();
    drop(local);
    d.stop().await;
    std::fs::remove_file(key_file).unwrap();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    wait_listening(addr).await;

    let e = stopped_reconnecting(&c).await;
    assert_eq!(details(&e, "tls"), Some("pin_mismatch"), "{e:?}");
    assert_eq!(*c.subscribe_reconnects().borrow(), 0);
    // Later calls get the same error.
    let e = c.call("device.list", json!({})).await.unwrap_err();
    assert_eq!(details(&e, "tls"), Some("pin_mismatch"), "{e:?}");

    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn a_revoked_client_stops_reconnecting_with_not_paired() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, local, _) = listening(tmp.path()).await;
    let c = paired_client(tmp.path(), &local).await;
    c.call("device.list", json!({})).await.unwrap();

    let clients = local.call("server.clients", json!({})).await.unwrap();
    let name = clients[0]["name"].as_str().unwrap().to_owned();
    local
        .call("server.revoke", json!({ "name": name }))
        .await
        .unwrap();

    let e = stopped_reconnecting(&c).await;
    assert_eq!(e.code, ErrorCode::Usage, "{e:?}");
    assert_eq!(details(&e, "reason"), Some("not_paired"), "{e:?}");
    assert_eq!(*c.subscribe_reconnects().borrow(), 0);

    drop(c);
    drop(local);
    d.stop().await;
}

#[tokio::test]
async fn a_used_token_is_pair_refused_and_saves_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, local, _) = listening(tmp.path()).await;
    let t = pairing(&local).await;
    let (url, token) = (t["url"].as_str().unwrap(), t["token"].as_str().unwrap());
    let cp = client_paths(tmp.path());

    // The client's own name is sent when given.
    pair_host(&cp, "mini", url, token, Some("laptop"))
        .await
        .unwrap();
    let clients = local.call("server.clients", json!({})).await.unwrap();
    assert_eq!(clients[0]["name"], "laptop", "{clients}");
    let before = std::fs::read(cp.hosts_file()).unwrap();

    // Another install (another key) tries the same token.
    let other = JidrPaths::under(tmp.path().join("other"));
    let mut hosts = Hosts::default();
    hosts.add("box", "ssh://me@box.local").unwrap();
    hosts.save(&other).unwrap();
    let other_before = std::fs::read(other.hosts_file()).unwrap();
    let e = pair_host(&other, "mini", url, token, None)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage, "{e:?}");
    assert_eq!(details(&e, "reason"), Some("pair_refused"), "{e:?}");
    let secret = token.rsplit('.').next().unwrap();
    assert!(!e.message.contains(secret), "{}", e.message);
    assert_eq!(std::fs::read(other.hosts_file()).unwrap(), other_before);
    let clients = local.call("server.clients", json!({})).await.unwrap();
    assert_eq!(clients.as_array().unwrap().len(), 1, "{clients}");

    // A name already in hosts.json is refused before anything is sent.
    let fresh = pairing(&local).await;
    let e = pair_host(&cp, "mini", url, fresh["token"].as_str().unwrap(), None)
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage, "{e:?}");
    assert_eq!(std::fs::read(cp.hosts_file()).unwrap(), before);

    drop(local);
    d.stop().await;
}

/// CR-4: an install whose key the server already trusts (its host removed
/// here, or a pairing whose `hello` or save failed) pairs again: the server
/// answers `already_paired` and the host is saved. TL-26: the token is
/// spent all the same, so nobody else can pair with it.
#[tokio::test]
async fn an_already_paired_install_pairs_again_and_spends_the_token() {
    let tmp = tempfile::tempdir().unwrap();
    let (d, local, _) = listening(tmp.path()).await;
    let t = pairing(&local).await;
    let url = t["url"].as_str().unwrap();
    let cp = client_paths(tmp.path());
    pair_host(
        &cp,
        "mini",
        url,
        t["token"].as_str().unwrap(),
        Some("laptop"),
    )
    .await
    .unwrap();
    let mut hosts = Hosts::load(&cp).unwrap();
    hosts.remove("mini").unwrap();
    hosts.save(&cp).unwrap();

    let fresh = pairing(&local).await;
    let token = fresh["token"].as_str().unwrap();
    let hello = pair_host(&cp, "mini", url, token, Some("other"))
        .await
        .unwrap();
    assert!(hello.host.is_some(), "{hello:?}");
    let hosts = Hosts::load(&cp).unwrap();
    assert_eq!(hosts.get("mini").unwrap().pin.as_deref(), t["pin"].as_str());
    // Still one client, with its first name.
    let clients = local.call("server.clients", json!({})).await.unwrap();
    assert_eq!(clients.as_array().unwrap().len(), 1, "{clients}");
    assert_eq!(clients[0]["name"], "laptop", "{clients}");
    Client::connect_host_with(&cp, "mini", "test", &opts())
        .await
        .unwrap();

    // The token is spent: another install can't pair with it.
    let other = JidrPaths::under(tmp.path().join("other"));
    let e = pair_host(&other, "mini", url, token, Some("box"))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage, "{e:?}");
    assert_eq!(e.data.unwrap()["reason"], "pair_refused");
    let clients = local.call("server.clients", json!({})).await.unwrap();
    assert_eq!(clients.as_array().unwrap().len(), 1, "{clients}");
    // Running the pairing again here still works: the key is trusted.
    let mut hosts = Hosts::load(&cp).unwrap();
    hosts.remove("mini").unwrap();
    hosts.save(&cp).unwrap();
    pair_host(&cp, "mini", url, token, None).await.unwrap();

    drop(local);
    d.stop().await;
}
