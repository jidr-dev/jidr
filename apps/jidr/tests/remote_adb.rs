//! `jidr remote adb` (D53, #136): a local port that reaches a remote
//! emulator's adb port through `stream.open` pipes, and the laptop's `adb
//! connect` / `adb disconnect` around it. Two `TestDaemon` homes joined by a
//! fake `ssh` that runs the real `jidr daemon dial`; the laptop's adb is a
//! fake tool, and `HOME`, `ANDROID_HOME` and `PATH` are set so a dev Mac's
//! real adb is never found.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::Env;
use jidr_testkit::{install_fake, set_rules};
use serde_json::{Value, json};

const JIDR: &str = env!("CARGO_BIN_EXE_jidr");
const PHONE: &str = "R5CT1234ABC";
const PHONE_LINE: &str = "List of devices attached\nR5CT1234ABC device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n\n";

struct Rig {
    /// The laptop.
    client: Env,
    /// The machine `ssh` reaches.
    server: Env,
    ssh: PathBuf,
    tmp: tempfile::TempDir,
}

/// The fake `ssh` rule that runs the real `jidr daemon dial` on the server's home.
fn exec_rule(home: &str, ssh_home: &str) -> Value {
    json!({
        "exec": JIDR,
        "exec_args": ["daemon", "dial"],
        "exec_env": {
            "JIDR_HOME": home,
            "HOME": ssh_home,
            "JIDR_DAEMON_BIN": "/nonexistent/jidr",
            "SSH_CLIENT": "10.0.0.2 5000 22",
            "SSH_CONNECTION": "10.0.0.2 5000 10.0.0.1 22",
        },
    })
}

/// A server with a running `Pixel` whose adb port is an echo server, and a
/// laptop that knows it as `mini`.
fn rig() -> Rig {
    let server = Env::new();
    let mut client = Env::new();
    let tmp = tempfile::tempdir().unwrap();
    let home = server.home.to_str().unwrap().to_owned();
    let ssh_home = server
        .home
        .with_file_name("home")
        .to_str()
        .unwrap()
        .to_owned();
    let ssh = install_fake(
        &tmp.path().join("bin"),
        "ssh",
        &json!([exec_rule(&home, &ssh_home)]),
    )
    .unwrap();
    client.set_env("JIDR_SSH", &ssh);
    client.ok(&["remote", "add", "mini", "ssh://me@mini.example"]);

    let echo = TcpListener::bind("127.0.0.1:0").unwrap();
    server
        .backend()
        .set_adb_port(echo.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for conn in echo.incoming().flatten() {
            std::thread::spawn(move || echo_back(conn));
        }
    });
    server.ok(&["device", "create", "Pixel", "--image", "35"]);
    server.ok(&["device", "start", "Pixel"]);
    Rig {
        client,
        server,
        ssh,
        tmp,
    }
}

/// Writes back whatever it reads, until the peer closes.
fn echo_back(mut conn: TcpStream) {
    let mut buf = [0u8; 1024];
    while let Ok(n) = conn.read(&mut buf) {
        if n == 0 || conn.write_all(&buf[..n]).is_err() {
            return;
        }
    }
}

/// A port nothing listens on now.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A folder with a fake `adb` that logs its arguments to the returned file.
fn fake_adb_dir(root: &Path) -> (PathBuf, PathBuf) {
    let dir = root.join("laptop-bin");
    let log = root.join("calls.log");
    install_fake(
        &dir,
        "adb",
        &json!([
            { "args": ["connect"], "log_args_to": log, "stdout": "connected to 127.0.0.1\n" },
            { "args": ["disconnect"], "log_args_to": log, "stdout": "disconnected\n" },
        ]),
    )
    .unwrap();
    (dir, log)
}

impl Rig {
    /// `jidr --json …` as the laptop runs it, left running: `HOME`,
    /// `ANDROID_HOME` and `PATH` point at empty or fake folders only. Returns
    /// once it printed its result.
    fn spawn_adb(&self, path_dir: &Path, args: &[&str]) -> Forward {
        let empty = self.tmp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let mut child = Command::new(JIDR)
            .arg("--json")
            .args(args)
            .env("JIDR_HOME", &self.client.home)
            .env("JIDR_SSH", &self.ssh)
            .env("JIDR_DAEMON_BIN", "/nonexistent/jidr")
            .env("HOME", &empty)
            .env("ANDROID_HOME", &empty)
            .env("ANDROID_SDK_ROOT", &empty)
            .env("PATH", path_dir)
            .env_remove("JIDR_HOST")
            .env_remove("JIDR_RESTART_STALE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let _ = BufReader::new(stdout).read_line(&mut line);
            let _ = tx.send(line);
        });
        let line = rx
            .recv_timeout(Duration::from_secs(60))
            .unwrap_or_else(|_| {
                let _ = child.kill();
                panic!("{args:?} printed nothing in 60 s");
            });
        let v: Value = serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("{args:?}: bad JSON {line:?} ({e})"));
        assert_eq!(v["ok"], true, "{args:?} → {v}");
        Forward {
            child,
            result: v["result"].clone(),
        }
    }
}

/// A running `jidr remote adb` and the object it printed.
struct Forward {
    child: Child,
    result: Value,
}

impl Forward {
    fn port(&self) -> u16 {
        u16::try_from(self.result["port"].as_u64().unwrap()).unwrap()
    }

    /// Sends Ctrl-C and returns the exit code.
    fn interrupt(mut self) -> Option<i32> {
        let st = Command::new("kill")
            .args(["-INT", &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(st.success());
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            assert!(
                Instant::now() < deadline,
                "jidr remote adb did not stop after SIGINT"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Writes `bytes` and reads the same number back.
fn echoes(conn: &mut TcpStream, bytes: &[u8]) {
    conn.set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    conn.write_all(bytes).unwrap();
    let mut got = vec![0u8; bytes.len()];
    conn.read_exact(&mut got).unwrap();
    assert_eq!(got, bytes);
}

#[test]
fn forwards_adb_connections_and_connects_and_disconnects_the_laptops_adb() {
    let rig = rig();
    let (bin, log) = fake_adb_dir(rig.tmp.path());
    let port = free_port();
    let fwd = rig.spawn_adb(
        &bin,
        &["remote", "adb", "mini/Pixel", "--port", &port.to_string()],
    );
    assert_eq!(
        fwd.result,
        json!({ "host": "mini", "device": "Pixel", "port": port, "adb_connected": true })
    );

    // Two connections at once each get their own pipe: interleaved bytes
    // come back to the connection that sent them.
    let mut a = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut b = TcpStream::connect(("127.0.0.1", port)).unwrap();
    echoes(&mut a, b"host:version");
    echoes(&mut b, b"host:devices");
    echoes(&mut a, b"again");
    echoes(&mut b, b"and again");

    let logged = std::fs::read_to_string(&log).unwrap();
    assert_eq!(logged.trim_end(), format!("connect 127.0.0.1:{port}"));
    assert_eq!(fwd.interrupt(), Some(0));
    let logged = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        logged.lines().collect::<Vec<_>>(),
        [
            format!("connect 127.0.0.1:{port}"),
            format!("disconnect 127.0.0.1:{port}")
        ]
    );
}

#[test]
fn a_free_port_is_outside_the_emulator_range_and_the_host_can_be_a_flag() {
    let rig = rig();
    let (bin, log) = fake_adb_dir(rig.tmp.path());
    let fwd = rig.spawn_adb(&bin, &["remote", "adb", "--host", "mini", "Pixel"]);
    let port = fwd.port();
    assert!(!(5555..=5585).contains(&port), "{port}");
    assert_eq!(fwd.result["host"], "mini");
    assert_eq!(fwd.result["device"], "Pixel");
    echoes(&mut TcpStream::connect(("127.0.0.1", port)).unwrap(), b"hi");
    let logged = std::fs::read_to_string(&log).unwrap();
    assert_eq!(logged.trim_end(), format!("connect 127.0.0.1:{port}"));
    assert_eq!(fwd.interrupt(), Some(0));
}

#[test]
fn without_an_adb_it_forwards_and_says_so() {
    let rig = rig();
    let nothing = rig.tmp.path().join("no-adb-here");
    std::fs::create_dir_all(&nothing).unwrap();
    let fwd = rig.spawn_adb(&nothing, &["remote", "adb", "mini/Pixel"]);
    assert_eq!(fwd.result["adb_connected"], false);
    let port = fwd.port();
    echoes(
        &mut TcpStream::connect(("127.0.0.1", port)).unwrap(),
        b"no adb needed",
    );
    assert_eq!(fwd.interrupt(), Some(0));
}

#[test]
fn a_local_device_a_phone_a_stopped_device_and_an_unknown_one_are_refused() {
    let rig = rig();
    // This computer's own device: use adb directly.
    let e = rig.client.fail(&["remote", "adb", "Pixel"], 2);
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("is on this computer; use adb directly"),
        "{e}"
    );

    // A USB phone of the server.
    set_rules(
        &rig.server.studio().join(format!(
            "platform-tools/adb{}",
            std::env::consts::EXE_SUFFIX
        )),
        &json!([{ "args": ["devices"], "stdout": PHONE_LINE }, { "stdout": "ok\n" }]),
    )
    .unwrap();
    let e = rig
        .client
        .fail(&["remote", "adb", &format!("mini/{PHONE}")], 2);
    assert!(e["message"].as_str().unwrap().contains("USB phone"), "{e}");

    // A device that isn't running and one that doesn't exist; `--host` names
    // a host that isn't saved.
    rig.server
        .ok(&["device", "create", "Stopped", "--image", "35"]);
    rig.client.fail(&["remote", "adb", "mini/Stopped"], 3);
    rig.client.fail(&["remote", "adb", "mini/Nope"], 3);
    rig.client
        .fail(&["--host", "elsewhere", "remote", "adb", "Pixel"], 3);
}
