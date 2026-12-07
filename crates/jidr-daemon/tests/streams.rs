//! `stream.open` (D53): the handshake and the `adb` pipe, on the fake backend
//! with a listener of the test standing in for the emulator's adb port.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::Duration;

use common::Harness;
use jidr_client::transport::{Reader, Writer, connect};
use jidr_core::stream::{ClosePayload, Frame, FrameType, MAX_PAYLOAD, read_frame, write_frame};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// A raw connection: JSON lines first, frames after `stream.open`.
struct Raw {
    reader: BufReader<Reader>,
    writer: Writer,
    next: u64,
}

impl Raw {
    async fn open(h: &Harness) -> Self {
        let (r, w) = connect(&h.paths.endpoint()).await.unwrap();
        Self {
            reader: BufReader::new(r),
            writer: w,
            next: 1,
        }
    }

    async fn hello(h: &Harness) -> Self {
        let mut c = Self::open(h).await;
        let r = c
            .call(
                "hello",
                json!({ "version": jidr_daemon::VERSION, "client": "test" }),
            )
            .await;
        assert!(r.get("result").is_some(), "{r}");
        c
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.writer
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        let mut l = String::new();
        tokio::time::timeout(Duration::from_secs(10), self.reader.read_line(&mut l))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&l).unwrap()
    }

    async fn frame(&mut self) -> Option<Frame> {
        tokio::time::timeout(Duration::from_secs(10), read_frame(&mut self.reader))
            .await
            .expect("a frame or the end of the stream")
            .unwrap()
    }

    async fn send(&mut self, ty: FrameType, payload: &[u8]) {
        write_frame(&mut self.writer, ty, payload).await.unwrap();
    }
}

fn open_params(target: &str, device: &str) -> Value {
    json!({ "kind": "pipe", "target": target, "device": device })
}

/// A running device named `E` whose adb port is the test's listener.
async fn emulator_with_adb(h: &Harness) -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    h.backend
        .set_adb_port(listener.local_addr().unwrap().port());
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "E", "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": "E" })).await;
    listener
}

async fn wait_for_clients(h: &Harness, count: usize) {
    for _ in 0..100 {
        if h.daemon.client_count() == count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "{} connections stayed open, expected {count}",
        h.daemon.client_count()
    );
}

#[tokio::test]
async fn an_adb_pipe_copies_frames_and_bytes_both_ways() {
    let h = Harness::start().await;
    let listener = emulator_with_adb(&h).await;
    let before = h.daemon.client_count();

    let mut c = Raw::hello(&h).await;
    let r = c.call("stream.open", open_params("adb", "E")).await;
    assert_eq!(r["result"]["kind"], "pipe", "{r}");
    assert_eq!(r["result"]["target"], "adb");
    assert!(!r["result"]["stream"].as_str().unwrap().is_empty());
    let (mut adb, _) = listener.accept().await.unwrap();

    c.send(FrameType::Data, b"host:version").await;
    let mut got = [0u8; 12];
    adb.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"host:version");

    adb.write_all(b"0004").await.unwrap();
    let f = c.frame().await.unwrap();
    assert_eq!(
        (f.ty, f.payload.as_slice()),
        (FrameType::Data, &b"0004"[..])
    );

    // A resize or input frame means nothing to a pipe and is ignored.
    c.send(FrameType::Resize, br#"{"rows":24,"cols":80}"#).await;
    c.send(FrameType::Data, b"x").await;
    let mut one = [0u8; 1];
    adb.read_exact(&mut one).await.unwrap();
    assert_eq!(&one, b"x");

    // The target closing ends the stream with a close frame, then the connection.
    drop(adb);
    let f = c.frame().await.unwrap();
    assert_eq!(f.ty, FrameType::Close);
    assert_eq!(
        ClosePayload::parse(&f.payload).unwrap(),
        ClosePayload::default()
    );
    assert!(c.frame().await.is_none());
    wait_for_clients(&h, before).await;
    h.stop().await;
}

#[tokio::test]
async fn a_client_close_or_hang_up_closes_the_target_and_the_count_drops() {
    let h = Harness::start().await;
    let listener = emulator_with_adb(&h).await;
    let before = h.daemon.client_count();

    let mut c = Raw::hello(&h).await;
    c.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let (mut adb, _) = listener.accept().await.unwrap();
    assert_eq!(h.daemon.client_count(), before + 1);
    c.send(FrameType::Close, b"").await;
    let mut rest = Vec::new();
    adb.read_to_end(&mut rest).await.unwrap();
    assert!(rest.is_empty());
    wait_for_clients(&h, before).await;

    let mut c = Raw::hello(&h).await;
    c.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let (mut adb, _) = listener.accept().await.unwrap();
    drop(c);
    adb.read_to_end(&mut Vec::new()).await.unwrap();
    wait_for_clients(&h, before).await;
    h.stop().await;
}

#[tokio::test]
async fn a_frame_over_the_limit_closes_the_stream() {
    let h = Harness::start().await;
    let listener = emulator_with_adb(&h).await;
    let before = h.daemon.client_count();

    let mut c = Raw::hello(&h).await;
    c.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let (mut adb, _) = listener.accept().await.unwrap();
    // A header that announces more than 1 MiB; the daemon doesn't wait for the payload.
    let len = (MAX_PAYLOAD as u32 + 2).to_be_bytes();
    c.writer.write_all(&len).await.unwrap();
    c.writer.write_all(&[1]).await.unwrap();
    let f = c.frame().await.unwrap();
    assert_eq!(f.ty, FrameType::Close);
    assert!(ClosePayload::parse(&f.payload).unwrap().error.is_some());
    assert!(c.frame().await.is_none());
    adb.read_to_end(&mut Vec::new()).await.unwrap();
    wait_for_clients(&h, before).await;
    h.stop().await;
}

#[tokio::test]
async fn an_unknown_frame_type_closes_the_stream() {
    let h = Harness::start().await;
    let listener = emulator_with_adb(&h).await;

    let mut c = Raw::hello(&h).await;
    c.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let _adb = listener.accept().await.unwrap();
    c.writer.write_all(&[0, 0, 0, 1, 99]).await.unwrap();
    let f = c.frame().await.unwrap();
    assert_eq!(f.ty, FrameType::Close);
    assert!(ClosePayload::parse(&f.payload).unwrap().error.is_some());
    h.stop().await;
}

#[tokio::test]
async fn stream_open_is_only_the_first_request_after_hello() {
    let h = Harness::start().await;
    let _listener = emulator_with_adb(&h).await;

    // Before hello.
    let mut c = Raw::open(&h).await;
    let r = c.call("stream.open", open_params("adb", "E")).await;
    assert_eq!(r["error"]["message"], "call hello first", "{r}");

    // After another request.
    let mut c = Raw::hello(&h).await;
    c.call("daemon.status", json!({})).await;
    let r = c.call("stream.open", open_params("adb", "E")).await;
    assert_eq!(r["error"]["data"]["code"], "usage", "{r}");

    // Twice: a failed attempt counts, and the connection stays in NDJSON mode.
    let mut c = Raw::hello(&h).await;
    let r = c.call("stream.open", open_params("adb", "nope")).await;
    assert_eq!(r["error"]["data"]["code"], "not_found", "{r}");
    let r = c.call("stream.open", open_params("adb", "E")).await;
    assert_eq!(r["error"]["data"]["code"], "usage", "{r}");
    let r = c.call("daemon.status", json!({})).await;
    assert!(r.get("result").is_some(), "{r}");
    h.stop().await;
}

#[tokio::test]
async fn bad_stream_params_are_usage_or_not_found() {
    let h = Harness::start().await;
    let _listener = emulator_with_adb(&h).await;
    let mut c = h.client().await;
    c.ok("device.create", json!({ "name": "S", "image": "35" }))
        .await;

    let cases = [
        (
            json!({ "kind": "screen", "target": "adb", "device": "E" }),
            "usage",
        ),
        (
            json!({ "kind": "tunnel", "target": "adb", "device": "E" }),
            "usage",
        ),
        (open_params("nope", "E"), "usage"),
        (open_params("shell", "E"), "usage"),
        (
            json!({ "kind": "pipe", "target": "adb", "device": "E", "tty": true }),
            "usage",
        ),
        (
            json!({ "kind": "pipe", "target": "adb", "device": "E", "extra": 1 }),
            "usage",
        ),
        // A device that exists but isn't running, and one that doesn't exist.
        (open_params("adb", "S"), "not_found"),
        (open_params("adb", "missing"), "not_found"),
    ];
    for (params, code) in cases {
        let mut raw = Raw::hello(&h).await;
        let r = raw.call("stream.open", params.clone()).await;
        assert_eq!(r["error"]["data"]["code"], code, "{params}: {r}");
    }
    let methods = c.ok("commands.list", json!({})).await;
    assert!(
        methods
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["id"] != "stream.open")
    );
    h.stop().await;
}

#[tokio::test]
async fn a_remote_stream_open_is_audited_and_a_local_one_is_not() {
    let h = Harness::start().await;
    let listener = emulator_with_adb(&h).await;

    let mut local = Raw::hello(&h).await;
    local.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let _local_adb = listener.accept().await.unwrap();
    assert!(!h.paths.audit_log().exists());

    let mut remote = Raw::open(&h).await;
    remote
        .writer
        .write_all(
            format!(
                "{}\n",
                json!({ "jsonrpc": "2.0", "method": "dial", "params": { "ssh_client": "10.0.0.2 5000 22" } })
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let r = remote
        .call(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "client": "streams-test", "protocol": "0.1" }),
        )
        .await;
    assert!(r.get("result").is_some(), "{r}");
    remote.call("stream.open", open_params("adb", "E")).await["result"]
        .as_object()
        .unwrap();
    let _remote_adb = listener.accept().await.unwrap();

    let text = std::fs::read_to_string(h.paths.audit_log()).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert_eq!(lines[0]["event"], "connection");
    assert_eq!(lines[1]["event"], "stream");
    assert_eq!(lines[1]["target"], "adb");
    assert_eq!(lines[1]["device"], "E");
    h.stop().await;
}
