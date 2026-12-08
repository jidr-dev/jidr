//! The TLS listener of a server daemon (D57): paired keys get a remote,
//! confined connection; unpaired keys get `not_paired` and tight limits.
//! Everything listens on `127.0.0.1` only. Unix only: the listener doesn't
//! run on Windows.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use common::Conn;
use jidr_core::JidrPaths;
use jidr_daemon::testing::TestDaemon;
use jidr_daemon::tls_listener::TlsLimits;
use jidr_tls::{KeyPair, Pin};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;

const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{}}"#;

/// A free port on 127.0.0.1: bound, read, released.
fn reserve_addr() -> SocketAddr {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap()
}

fn paths(root: &Path) -> JidrPaths {
    JidrPaths::under(root.join("j"))
}

/// Writes `listen.json` for a daemon about to start on `root`.
fn listen_at(root: &Path, addr: SocketAddr) {
    let p = paths(root);
    std::fs::create_dir_all(p.tls_dir()).unwrap();
    std::fs::write(
        p.listen_file(),
        json!({ "addr": addr.to_string() }).to_string(),
    )
    .unwrap();
}

/// Waits until the listener accepts TCP, then returns the server key's pin
/// (the key is written before the listener binds).
async fn server_pin(root: &Path, addr: SocketAddr) -> Pin {
    for _ in 0..500 {
        if TcpStream::connect(addr).await.is_ok() {
            return KeyPair::load_or_create(&paths(root).server_key_file())
                .unwrap()
                .pin();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("nothing listens on {addr}");
}

async fn handshake(addr: SocketAddr, key: &KeyPair, server: Pin) -> TlsStream<TcpStream> {
    let config = jidr_tls::client_config(key, server).unwrap();
    let tcp = TcpStream::connect(addr).await.unwrap();
    TlsConnector::from(config)
        .connect(ServerName::try_from("jidr").unwrap(), tcp)
        .await
        .unwrap()
}

async fn tls_conn(addr: SocketAddr, key: &KeyPair, server: Pin) -> Conn {
    let (r, w) = tokio::io::split(handshake(addr, key, server).await);
    Conn::from_parts(Box::new(r), Box::new(w))
}

fn hello() -> Value {
    json!({ "version": "0.0.1-other", "protocol": "0.1", "client": "tls-test" })
}

/// True once the daemon has closed the connection.
async fn closed(c: &mut Conn) -> bool {
    c.read_timeout = Duration::from_secs(5);
    c.try_read().await.is_none()
}

fn not_paired(r: &Value) -> bool {
    r["error"]["data"]["code"] == "usage" && r["error"]["data"]["details"]["reason"] == "not_paired"
}

#[tokio::test]
async fn a_paired_key_is_a_confined_remote_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    let key = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &key.pin(), "laptop").unwrap();
    listen_at(tmp.path(), addr);
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let pin = server_pin(tmp.path(), addr).await;
    let mut c = tls_conn(addr, &key, pin).await;

    // Matched on protocol, like a `dial` connection.
    let r = c.ok("hello", hello()).await;
    assert_eq!(r["protocol"], "0.1", "{r}");
    assert_eq!(d.daemon.remote_count(), 1);

    let elsewhere = tmp.path().join("app.apk");
    std::fs::write(&elsewhere, b"apk").unwrap();
    let e = c
        .err(
            "file.push",
            json!({ "device": "P", "local": elsewhere.to_str().unwrap() }),
        )
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert_eq!(e["data"]["details"]["reason"], "outside_transfers", "{e}");

    let e = c.err("daemon.shutdown", json!({})).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("remote"), "{e}");

    let audit = std::fs::read_to_string(d.paths.audit_log()).unwrap();
    let line: Value = audit
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|l| l["event"] == "connection")
        .unwrap();
    assert_eq!(line["transport"], "tls", "{line}");
    assert_eq!(line["client_name"], "laptop", "{line}");
    assert_eq!(line["client"], "tls-test", "{line}");
    assert_eq!(line["pin"], key.pin().to_string(), "{line}");
    assert!(
        line["peer"].as_str().unwrap().starts_with("127.0.0.1:"),
        "{line}"
    );

    // A `dial` line on a connection that is already remote closes it.
    c.send_raw(DIAL).await;
    assert!(closed(&mut c).await);

    // The daemon still serves.
    let mut local = Conn::open(&d.paths.endpoint()).await;
    local
        .ok(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "client": "t" }),
        )
        .await;
    d.stop().await;
}

#[tokio::test]
async fn an_unpaired_key_gets_not_paired_and_is_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    listen_at(tmp.path(), addr);
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let pin = server_pin(tmp.path(), addr).await;
    let key = KeyPair::generate().unwrap();

    for method in ["hello", "daemon.shutdown"] {
        let mut c = tls_conn(addr, &key, pin).await;
        let params = if method == "hello" {
            hello()
        } else {
            json!({})
        };
        let r = c.call(method, params).await;
        assert!(not_paired(&r), "{method}: {r}");
        assert!(closed(&mut c).await, "{method}");
    }
    assert_eq!(d.daemon.remote_count(), 0);

    // Lines of an unpaired connection are capped at 4 KiB.
    let mut c = tls_conn(addr, &key, pin).await;
    let long = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"hello","params":{{"client":"{}"}}}}"#,
        "x".repeat(4200)
    );
    c.send_raw(&long).await;
    let r = c.read().await;
    assert_eq!(r["error"]["message"], "request line too long", "{r}");
    assert!(closed(&mut c).await);

    // `daemon.shutdown` didn't stop the daemon.
    let mut local = Conn::open(&d.paths.endpoint()).await;
    local
        .ok(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "client": "t" }),
        )
        .await;
    d.stop().await;
}

#[tokio::test]
async fn an_unpaired_connection_that_sends_nothing_is_closed() {
    let defaults = TlsLimits::default();
    assert_eq!(defaults.pair_timeout, Duration::from_secs(10));
    assert_eq!(defaults.handshake_timeout, Duration::from_secs(10));
    assert_eq!(defaults.handshakes, 8);

    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    listen_at(tmp.path(), addr);
    let limits = TlsLimits {
        pair_timeout: Duration::from_millis(300),
        ..TlsLimits::default()
    };
    let d = TestDaemon::start_in_server_mode_with(tmp.path(), limits)
        .await
        .unwrap();
    let pin = server_pin(tmp.path(), addr).await;
    let key = KeyPair::generate().unwrap();

    let started = Instant::now();
    let mut c = tls_conn(addr, &key, pin).await;
    assert!(closed(&mut c).await);
    assert!(started.elapsed() >= Duration::from_millis(300));
    d.stop().await;
}

#[tokio::test]
async fn a_ninth_unpaired_connection_waits_for_a_slot() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    listen_at(tmp.path(), addr);
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let pin = server_pin(tmp.path(), addr).await;
    let key = KeyPair::generate().unwrap();

    let mut held = Vec::new();
    for _ in 0..8 {
        held.push(handshake(addr, &key, pin).await);
    }
    let ninth = {
        let key = KeyPair::generate().unwrap();
        tokio::spawn(async move { handshake(addr, &key, pin).await })
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!ninth.is_finished(), "the ninth handshake didn't wait");

    // Closing one unpaired connection frees its slot.
    drop(held.pop());
    let ninth = tokio::time::timeout(Duration::from_secs(5), ninth)
        .await
        .expect("the ninth handshake still waits")
        .unwrap();
    drop(ninth);
    drop(held);
    d.stop().await;
}

#[tokio::test]
async fn a_daemon_that_is_not_a_server_does_not_listen() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    listen_at(tmp.path(), addr);
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let mut local = Conn::open(&d.paths.endpoint()).await;
    local
        .ok(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "client": "t" }),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(TcpStream::connect(addr).await.is_err());
    assert!(!paths(tmp.path()).server_key_file().exists());
    d.stop().await;
}
