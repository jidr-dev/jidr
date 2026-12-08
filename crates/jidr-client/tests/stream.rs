//! `Client::open_stream`: streams to a local daemon, and through the fake
//! `ssh` to a remote one (D53).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

use jidr_client::Client;
use jidr_client::stream::{StreamEvent, StreamOpenParams};
use jidr_core::ErrorCode;
use jidr_core::stream::ClosePayload;
use jidr_daemon::testing::TestDaemon;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn adb_params(device: &str) -> StreamOpenParams {
    StreamOpenParams {
        kind: "pipe".into(),
        target: "adb".into(),
        device: device.into(),
        ..Default::default()
    }
}

/// A running device `E` whose adb port is the returned listener.
async fn emulator_with_adb(d: &TestDaemon, c: &Client) -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    d.backend
        .set_adb_port(listener.local_addr().unwrap().port());
    c.call("device.create", json!({ "name": "E", "image": "35" }))
        .await
        .unwrap();
    c.run("device.start", json!({ "device": "E" }), |_| {})
        .await
        .unwrap();
    listener
}

async fn wait_for_clients(d: &TestDaemon, count: usize) {
    for _ in 0..100 {
        if d.daemon.client_count() == count {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "{} connections stayed open, expected {count}",
        d.daemon.client_count()
    );
}

async fn next(r: &mut jidr_client::stream::StreamReader) -> StreamEvent {
    tokio::time::timeout(Duration::from_secs(10), r.next())
        .await
        .expect("an event within 10 s")
        .unwrap()
}

/// Echoes through the adb pipe both ways and ends it from the target's side.
async fn echo_and_end(c: &Client, d: &TestDaemon, listener: &TcpListener) {
    let stream = c.open_stream(adb_params("E")).await.unwrap();
    assert_eq!(stream.info().kind, "pipe");
    assert_eq!(stream.info().target, "adb");
    let (mut adb, _) = listener.accept().await.unwrap();
    let (mut reader, mut writer) = stream.split();

    writer.data(b"host:version").await.unwrap();
    let mut got = [0u8; 12];
    adb.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"host:version");

    adb.write_all(b"0004").await.unwrap();
    assert_eq!(next(&mut reader).await, StreamEvent::Data(b"0004".to_vec()));

    // The client's own connection still answers calls.
    assert_eq!(
        c.call("device.list", json!({})).await.unwrap()[0]["name"],
        "E"
    );

    drop(adb);
    assert_eq!(
        next(&mut reader).await,
        StreamEvent::Close(ClosePayload::default())
    );
    // A closed stream keeps saying so.
    assert_eq!(
        next(&mut reader).await,
        StreamEvent::Close(ClosePayload::default())
    );
    drop((reader, writer));
    wait_for_clients(d, 1).await;
}

#[tokio::test]
async fn a_local_stream_echoes_adb_bytes_and_the_client_still_answers_calls() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    let listener = emulator_with_adb(&d, &c).await;
    echo_and_end(&c, &d, &listener).await;
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn the_halves_work_from_two_tasks_and_a_client_close_ends_the_target() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    let listener = emulator_with_adb(&d, &c).await;
    let (mut reader, mut writer) = c.open_stream(adb_params("E")).await.unwrap().split();
    let (mut adb, _) = listener.accept().await.unwrap();

    // Says when the target's reply has arrived: the client's close stops the
    // daemon forwarding, so bytes still in flight then would be dropped.
    let (pong_tx, pong_rx) = tokio::sync::oneshot::channel();
    let read = tokio::spawn(async move {
        let mut got = Vec::new();
        let mut pong_tx = Some(pong_tx);
        loop {
            // After the client's own close the daemon just hangs up.
            match reader.next().await {
                Ok(StreamEvent::Data(bytes)) => {
                    got.extend(bytes);
                    if got.ends_with(b"pong")
                        && let Some(tx) = pong_tx.take()
                    {
                        let _ = tx.send(());
                    }
                }
                Ok(StreamEvent::Close(_)) | Err(_) => return got,
            }
        }
    });
    let write = tokio::spawn(async move {
        writer.data(b"ping").await.unwrap();
        writer.data(&[]).await.unwrap();
        writer
    });
    let mut ping = [0u8; 4];
    adb.read_exact(&mut ping).await.unwrap();
    assert_eq!(&ping, b"ping");
    adb.write_all(b"pong").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), pong_rx)
        .await
        .unwrap()
        .unwrap();

    let mut writer = write.await.unwrap();
    writer.close().await.unwrap();
    writer.close().await.unwrap();
    assert!(writer.data(b"late").await.is_err());
    // The daemon closes the pipe: the target sees the end of its input.
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), adb.read_to_end(&mut rest))
        .await
        .unwrap()
        .unwrap();
    assert!(rest.is_empty());
    drop(adb);
    let got = tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, b"pong");
    drop((c, writer));
    d.stop().await;
}

#[tokio::test]
async fn a_refused_stream_open_comes_back_typed() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    c.call("device.create", json!({ "name": "S", "image": "35" }))
        .await
        .unwrap();

    let stopped = c.open_stream(adb_params("S")).await.unwrap_err();
    assert_eq!(stopped.code, ErrorCode::NotFound, "{stopped:?}");
    let bad = StreamOpenParams {
        kind: "tunnel".into(),
        ..adb_params("S")
    };
    assert_eq!(c.open_stream(bad).await.unwrap_err().code, ErrorCode::Usage);
    // Each attempt had its own connection: this client is fine.
    assert!(c.call("device.list", json!({})).await.is_ok());
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn pump_copies_bytes_between_a_stream_and_a_byte_stream() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    let listener = emulator_with_adb(&d, &c).await;
    let stream = c.open_stream(adb_params("E")).await.unwrap();
    let (mut adb, _) = listener.accept().await.unwrap();
    let (mine, mut theirs) = tokio::io::duplex(1024);
    let pump = tokio::spawn(stream.pump(mine));

    theirs.write_all(b"host:version").await.unwrap();
    let mut got = [0u8; 12];
    adb.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"host:version");
    adb.write_all(b"0004").await.unwrap();
    let mut back = [0u8; 4];
    theirs.read_exact(&mut back).await.unwrap();
    assert_eq!(&back, b"0004");

    // The target hanging up ends the pump and the byte stream's reads.
    drop(adb);
    let close = tokio::time::timeout(Duration::from_secs(10), pump)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(close, ClosePayload::default());
    let mut rest = Vec::new();
    theirs.read_to_end(&mut rest).await.unwrap();
    assert!(rest.is_empty());
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn pump_closes_the_stream_when_the_byte_stream_ends() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    let listener = emulator_with_adb(&d, &c).await;
    let stream = c.open_stream(adb_params("E")).await.unwrap();
    let (mut adb, _) = listener.accept().await.unwrap();
    let (mine, theirs) = tokio::io::duplex(1024);
    let pump = tokio::spawn(stream.pump(mine));

    drop(theirs);
    tokio::time::timeout(Duration::from_secs(10), pump)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), adb.read_to_end(&mut rest))
        .await
        .unwrap()
        .unwrap();
    wait_for_clients(&d, 1).await;
    drop(c);
    d.stop().await;
}

#[cfg(unix)]
mod remote {
    use std::path::{Path, PathBuf};

    use jidr_client::hosts::Hosts;
    use jidr_client::ssh::SshOptions;
    use jidr_core::{Endpoint, JidrPaths};
    use jidr_testkit::{FakeSsh, install_fake_ssh, set_rules};

    use super::*;

    const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

    /// A daemon and a client of host `mini` whose fake `ssh` bridges to it and
    /// appends a line to the returned log for every run.
    async fn remote_client(tmp: &Path) -> (TestDaemon, Client, PathBuf, PathBuf) {
        let d = TestDaemon::start(tmp).await.unwrap();
        let Endpoint::Unix(socket) = d.paths.endpoint() else {
            panic!("a Unix socket");
        };
        let ssh = install_fake_ssh(
            &tmp.join("bin"),
            FakeSsh::Bridge {
                socket: &socket,
                first_line: Some(DIAL),
                stop_file: None,
            },
        )
        .unwrap();
        let log = tmp.join("ssh.log");
        set_rules(
            &ssh,
            &json!([{
                "bridge": socket.to_string_lossy(),
                "bridge_first_line": DIAL,
                "log_args_to": log.to_string_lossy(),
            }]),
        )
        .unwrap();
        let paths = JidrPaths::under(tmp.join("client"));
        let mut hosts = Hosts::default();
        hosts.add("mini", "ssh://me@mini.local:2222").unwrap();
        hosts.save(&paths).unwrap();
        let opts = SshOptions {
            program: Some(ssh.clone()),
            ..Default::default()
        };
        let c = Client::connect_host_with(&paths, "mini", "test", &opts)
            .await
            .unwrap();
        (d, c, ssh, log)
    }

    fn runs(log: &Path) -> usize {
        std::fs::read_to_string(log).map_or(0, |t| t.lines().count())
    }

    #[tokio::test]
    async fn a_remote_stream_runs_its_own_ssh_and_dropping_it_ends_it() {
        let tmp = tempfile::tempdir().unwrap();
        let (d, c, _ssh, log) = remote_client(tmp.path()).await;
        let listener = emulator_with_adb(&d, &c).await;
        assert_eq!(runs(&log), 1, "the client's own ssh");

        echo_and_end(&c, &d, &listener).await;
        assert_eq!(runs(&log), 2, "the stream's own ssh");

        // Dropping a stream that is still open kills its ssh: the daemon
        // sees the connection go.
        let stream = c.open_stream(adb_params("E")).await.unwrap();
        let (_adb, _) = listener.accept().await.unwrap();
        assert_eq!(runs(&log), 3);
        wait_for_clients(&d, 2).await;
        drop(stream);
        wait_for_clients(&d, 1).await;
        assert!(c.call("device.list", json!({})).await.is_ok());
        drop(c);
        d.stop().await;
    }

    #[tokio::test]
    async fn a_remote_refusal_is_typed_and_a_broken_stream_names_the_host() {
        let tmp = tempfile::tempdir().unwrap();
        let (d, c, _ssh, _log) = remote_client(tmp.path()).await;
        c.call("device.create", json!({ "name": "S", "image": "35" }))
            .await
            .unwrap();
        let stopped = c.open_stream(adb_params("S")).await.unwrap_err();
        assert_eq!(stopped.code, ErrorCode::NotFound, "{stopped:?}");

        let listener = emulator_with_adb(&d, &c).await;
        let (mut reader, _writer) = c.open_stream(adb_params("E")).await.unwrap().split();
        let (adb, _) = listener.accept().await.unwrap();
        // The daemon stopping ends the stream with a close or a broken
        // connection; either way a read never hangs.
        d.stop().await;
        drop(adb);
        match tokio::time::timeout(Duration::from_secs(10), reader.next())
            .await
            .expect("a read must not hang")
        {
            Ok(StreamEvent::Close(_)) => {}
            Ok(other) => panic!("{other:?}"),
            Err(e) => assert!(e.message.contains("mini"), "{e:?}"),
        }
    }

    /// A server older than streams: it says hello and has no `stream.open`.
    #[tokio::test]
    async fn an_older_server_without_stream_open_is_a_daemon_stale_error() {
        use jidr_core::rpc::PROTOCOL_VERSION;
        use tokio::io::{AsyncBufReadExt, BufReader};
        use tokio::net::UnixListener;

        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("old.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((conn, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let (r, mut w) = conn.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let Ok(req) = serde_json::from_str::<serde_json::Value>(&line) else {
                            continue;
                        };
                        let Some(id) = req.get("id") else { continue };
                        let reply = if req["method"] == "hello" {
                            json!({ "jsonrpc": "2.0", "id": id, "result": {
                                "version": "0.11.0", "protocol": PROTOCOL_VERSION, "pid": 1
                            }})
                        } else {
                            json!({ "jsonrpc": "2.0", "id": id, "error": {
                                "code": -32601,
                                "message": format!("unknown method {}", req["method"].as_str().unwrap_or_default())
                            }})
                        };
                        if w.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });

        let ssh = install_fake_ssh(
            &tmp.path().join("bin"),
            FakeSsh::Bridge {
                socket: &socket,
                first_line: Some(DIAL),
                stop_file: None,
            },
        )
        .unwrap();
        let paths = JidrPaths::under(tmp.path().join("client"));
        let mut hosts = Hosts::default();
        hosts.add("old", "ssh://me@old.local").unwrap();
        hosts.save(&paths).unwrap();
        let opts = SshOptions {
            program: Some(ssh),
            ..Default::default()
        };
        let c = Client::connect_host_with(&paths, "old", "test", &opts)
            .await
            .unwrap();

        let e = c.open_stream(adb_params("E")).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::DaemonStale, "{e:?}");
        let data = e.data.unwrap();
        assert_eq!(data["remote"], true);
        assert_eq!(data["server_too_old"], true);
        assert_eq!(data["command"], "stream.open");
        assert_eq!(data["server_version"], "0.11.0");
        assert_eq!(data["needs_version"], "0.12.0");
    }
}
