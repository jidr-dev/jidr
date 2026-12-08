//! Q8 of the remote streams plan (D53) on a real emulator: a second adb
//! server with its own, fresh key reaches the device through the daemon's
//! `adb` pipe, and a `shell` pipe runs a command.
#![cfg(feature = "emulator")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use common::emulator::{Emu, name, test_image};
use jidr_client::transport::{Reader, Writer, connect};
use jidr_core::Endpoint;
#[cfg(unix)]
use jidr_core::stream::ClosePayload;
use jidr_core::stream::{FrameType, read_frame, write_frame};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// A free loopback port outside the 5555-5585 range adb scans for emulators.
fn free_port() -> u16 {
    loop {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        if !(5555..=5585).contains(&port) {
            return port;
        }
    }
}

/// A daemon connection after `hello` and a successful `stream.open`.
struct Pipe {
    reader: BufReader<Reader>,
    writer: Writer,
}

impl Pipe {
    async fn open(endpoint: &Endpoint, params: Value) -> Self {
        let (r, writer) = connect(endpoint).await.unwrap();
        let mut p = Self {
            reader: BufReader::new(r),
            writer,
        };
        let hello = p
            .call(
                1,
                "hello",
                json!({ "version": jidr_daemon::VERSION, "client": "test" }),
            )
            .await;
        assert!(hello.get("result").is_some(), "{hello}");
        let open = p.call(2, "stream.open", params).await;
        assert!(open.get("result").is_some(), "stream.open failed: {open}");
        p
    }

    async fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.writer
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(30), self.reader.read_line(&mut line))
            .await
            .expect("an answer line")
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

/// Copies bytes both ways between `sock` and one `adb` pipe of the daemon.
async fn bridge(endpoint: Endpoint, device: String, sock: TcpStream) {
    let params = json!({ "kind": "pipe", "target": "adb", "device": device });
    let Pipe {
        mut reader,
        mut writer,
    } = Pipe::open(&endpoint, params).await;
    let (mut from_sock, mut to_sock) = sock.into_split();
    let upstream = tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match from_sock.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if write_frame(&mut writer, FrameType::Data, &buf[..n])
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        let _ = write_frame(&mut writer, FrameType::Close, b"").await;
    });
    while let Ok(Some(frame)) = read_frame(&mut reader).await {
        match frame.ty {
            FrameType::Data => {
                if to_sock.write_all(&frame.payload).await.is_err() {
                    break;
                }
            }
            FrameType::Close => break,
            _ => {}
        }
    }
    let _ = to_sock.shutdown().await;
    upstream.abort();
}

/// The laptop's side: the SDK's `adb` with a fresh key and its own server.
/// Dropping it kills that server, however the test ends.
struct LaptopAdb {
    adb: PathBuf,
    home: PathBuf,
    server_port: u16,
}

impl LaptopAdb {
    fn run(&self, args: &[&str]) -> String {
        let o = Command::new(&self.adb)
            .env("HOME", &self.home)
            .env("ANDROID_USER_HOME", &self.home)
            .env_remove("ANDROID_SDK_HOME")
            .env_remove("ADB_VENDOR_KEYS")
            .env_remove("ADB_SERVER_SOCKET")
            .env("ANDROID_ADB_SERVER_PORT", self.server_port.to_string())
            .args(args)
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    }

    /// `device`, `unauthorized`, `offline`, ... for `serial`, or `none`.
    fn state(&self, serial: &str) -> String {
        self.run(&["devices"])
            .lines()
            .find_map(|l| {
                let mut it = l.split_whitespace();
                (it.next() == Some(serial)).then(|| it.next().unwrap_or("none").to_string())
            })
            .unwrap_or_else(|| "none".to_string())
    }

    /// Waits (60 s at most) for `serial` to reach `device`; the failure names
    /// the state it stayed in.
    fn wait_for_device(&self, serial: &str) {
        let start = Instant::now();
        let mut state = self.state(serial);
        while state != "device" && start.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_secs(1));
            state = self.state(serial);
        }
        if state == "unauthorized" {
            panic!(
                "the emulator refused the fresh adb key: {serial} stayed `unauthorized` for 60 s \
                 (an \"Allow USB debugging?\" prompt nobody answered); observed state: {state}"
            );
        }
        assert_eq!(
            state, "device",
            "{serial} never reached `device` in 60 s; observed state: {state}"
        );
    }
}

impl Drop for LaptopAdb {
    fn drop(&mut self) {
        self.run(&["kill-server"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_adb_pipe_serves_a_second_adb_and_a_shell_pipe_runs_a_command() {
    let h = Emu::start().await;
    let mut c = h.client().await;
    let dev = name("pipes");
    h.create(&mut c, &dev, "agent-lean").await;
    c.run_long("device.start", json!({ "device": dev })).await;
    let info = c.ok("device.connect_info", json!({ "device": dev })).await;
    let adb_path = PathBuf::from(info["adb_path"].as_str().unwrap());
    let api = test_image().api.to_string();

    // The acceptor: one `adb` pipe per accepted connection, on a port
    // outside the range adb scans for emulators.
    let listener = TcpListener::bind(("127.0.0.1", free_port())).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let endpoint = h.paths.endpoint();
    let device = dev.clone();
    let acceptor = tokio::spawn(async move {
        while let Ok((sock, _)) = listener.accept().await {
            tokio::spawn(bridge(endpoint.clone(), device.clone(), sock));
        }
    });

    // A second adb server with a fresh key reaches the device through it.
    let home = tempfile::tempdir().unwrap();
    let laptop = LaptopAdb {
        adb: adb_path,
        home: home.path().to_path_buf(),
        server_port: free_port(),
    };
    let serial = format!("127.0.0.1:{port}");
    let sdk = tokio::task::spawn_blocking(move || {
        println!("adb connect: {}", laptop.run(&["connect", &serial]).trim());
        laptop.wait_for_device(&serial);
        laptop.run(&["-s", &serial, "shell", "getprop", "ro.build.version.sdk"])
    })
    .await
    .unwrap();
    acceptor.abort();
    assert_eq!(sdk.trim(), api, "getprop through the adb pipe");

    #[cfg(unix)]
    {
        // A shell pipe runs a command and closes with its exit code. A Windows
        // daemon has no shell streams (`usage`).
        let mut p = Pipe::open(
            &h.paths.endpoint(),
            json!({
                "kind": "pipe",
                "target": "shell",
                "device": dev,
                "command": "getprop ro.build.version.sdk",
            }),
        )
        .await;
        let mut out = Vec::new();
        let close = loop {
            let frame = tokio::time::timeout(Duration::from_secs(60), read_frame(&mut p.reader))
                .await
                .expect("a frame or the end of the stream")
                .unwrap()
                .expect("a close frame before the end of the stream");
            match frame.ty {
                FrameType::Data => out.extend_from_slice(&frame.payload),
                FrameType::Close => break ClosePayload::parse(&frame.payload).unwrap(),
                _ => {}
            }
        };
        assert_eq!(
            String::from_utf8_lossy(&out).trim(),
            api,
            "shell pipe output"
        );
        assert_eq!(close.exit_code, Some(0), "{close:?}");
        assert_eq!(close.error, None);
    }

    c.ok("device.stop", json!({ "device": dev })).await;
    c.ok("device.delete", json!({ "device": dev })).await;
    h.stop().await;
}
