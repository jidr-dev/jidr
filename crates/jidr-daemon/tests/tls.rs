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

async fn local(d: &TestDaemon) -> Conn {
    let mut c = Conn::open(&d.paths.endpoint()).await;
    c.ok(
        "hello",
        json!({ "version": jidr_daemon::VERSION, "client": "t" }),
    )
    .await;
    c
}

fn listen_file(root: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(paths(root).listen_file()).unwrap()).unwrap()
}

/// `server.listen {}` once the listener accepts again.
async fn listening_again(c: &mut Conn) -> Value {
    for _ in 0..500 {
        let r = c.ok("server.listen", json!({})).await;
        if r["listening"] == true {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the listener didn't come back");
}

#[tokio::test]
async fn server_listen_binds_shows_in_status_and_turns_off() {
    let tmp = tempfile::tempdir().unwrap();
    let key = KeyPair::generate().unwrap();
    TestDaemon::trust(tmp.path(), &key.pin(), "laptop").unwrap();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let mut c = local(&d).await;

    // Off until an address is set.
    let r = c.ok("server.listen", json!({})).await;
    assert_eq!(
        r,
        json!({ "listening": false, "addr": null, "pin": null }),
        "{r}"
    );
    assert_eq!(
        c.ok("daemon.status", json!({})).await["listen"],
        json!(null)
    );

    // Port 0 answers the real port and the server key's pin.
    let r = c
        .ok("server.listen", json!({ "addr": "127.0.0.1:0" }))
        .await;
    assert_eq!(r["listening"], true, "{r}");
    let addr: SocketAddr = r["addr"].as_str().unwrap().parse().unwrap();
    assert_ne!(addr.port(), 0, "{r}");
    let pin = KeyPair::load_or_create(&paths(tmp.path()).server_key_file())
        .unwrap()
        .pin();
    assert_eq!(r["pin"], pin.to_string(), "{r}");
    assert_eq!(
        c.ok("daemon.status", json!({})).await["listen"],
        json!({ "addr": addr.to_string(), "pin": pin.to_string() })
    );
    // `listen.json` keeps the address asked for.
    assert_eq!(listen_file(tmp.path()), json!({ "addr": "127.0.0.1:0" }));

    // A paired client connects; it can't change the listener.
    let mut tls = tls_conn(addr, &key, pin).await;
    tls.ok("hello", hello()).await;
    let e = tls.err("server.listen", json!({ "off": true })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("remote"), "{e}");

    // Bad params are `usage`.
    for params in [
        json!({ "addr": "127.0.0.1:0", "off": true }),
        json!({ "addr": "localhost:7444" }),
    ] {
        let e = c.err("server.listen", params.clone()).await;
        assert_eq!(e["data"]["code"], "usage", "{params}: {e}");
    }
    // A bind error is `usage` with the OS message; `listen.json` is
    // unchanged and its listener comes back.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken_addr = taken.local_addr().unwrap();
    let e = c
        .err("server.listen", json!({ "addr": taken_addr.to_string() }))
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(
        e["message"].as_str().unwrap().contains("cannot listen"),
        "{e}"
    );
    drop(taken);
    assert_eq!(listen_file(tmp.path()), json!({ "addr": "127.0.0.1:0" }));
    let r = listening_again(&mut c).await;
    let addr: SocketAddr = r["addr"].as_str().unwrap().parse().unwrap();

    // Off: no new connections, the open one stays.
    let r = c.ok("server.listen", json!({ "off": true })).await;
    assert_eq!(
        r,
        json!({ "listening": false, "addr": null, "pin": null }),
        "{r}"
    );
    assert_eq!(
        c.ok("daemon.status", json!({})).await["listen"],
        json!(null)
    );
    assert_eq!(listen_file(tmp.path()), json!({ "addr": null }));
    assert!(TcpStream::connect(addr).await.is_err());
    tls.ok("daemon.status", json!({})).await;
    d.stop().await;
}

#[tokio::test]
async fn server_listen_comes_back_after_a_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let addr = reserve_addr();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let r = local(&d)
        .await
        .ok("server.listen", json!({ "addr": addr.to_string() }))
        .await;
    assert_eq!(r["addr"], addr.to_string(), "{r}");
    d.stop().await;
    assert!(TcpStream::connect(addr).await.is_err());

    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let pin = server_pin(tmp.path(), addr).await;
    let r = listening_again(&mut local(&d).await).await;
    assert_eq!(
        r,
        json!({ "listening": true, "addr": addr.to_string(), "pin": pin.to_string() }),
        "{r}"
    );
    d.stop().await;
}

#[tokio::test]
async fn server_listen_is_usage_on_a_plain_daemon_and_over_dial() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let e = local(&d)
        .await
        .err("server.listen", json!({ "addr": "127.0.0.1:0" }))
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("jidr server install"),
        "{e}"
    );
    d.stop().await;

    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start_in_server_mode(tmp.path()).await.unwrap();
    let mut c = Conn::open(&d.paths.endpoint()).await;
    c.send_raw(DIAL).await;
    c.ok("hello", hello()).await;
    let e = c
        .err("server.listen", json!({ "addr": "127.0.0.1:0" }))
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("remote"), "{e}");
    assert!(!paths(tmp.path()).listen_file().exists());
    d.stop().await;
}
