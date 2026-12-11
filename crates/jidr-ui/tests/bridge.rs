//! The GUI's daemon bridges against in-process daemons: initial load,
//! event-driven reload, and reconnect after the daemon goes away, for the
//! local daemon and for a saved host behind the fake `ssh` (D53), and calls
//! that move files on a saved host.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// `JIDR_SSH` points the remote bridges at the fake `ssh`. It is set before
// the test starts any thread, and nextest runs each test in its own process.
#![allow(unsafe_code)]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use jidr_client::{Client, SpawnOptions};
use jidr_daemon::testing::TestDaemon;
use jidr_ui::bridge::{Bridges, Conn, HostKey, Update};
use serde_json::json;

fn wait_for(rx: &mpsc::Receiver<Update>, what: &str, f: impl Fn(&Update) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(u) = rx.recv_timeout(Duration::from_millis(200))
            && f(&u)
        {
            return;
        }
    }
    panic!("timed out waiting for {what}");
}

/// Spawn options that never start a daemon (the test runs its own).
fn no_spawn() -> SpawnOptions {
    SpawnOptions {
        program: Some("/nonexistent/jidr".into()),
        timeout: Some(Duration::from_millis(200)),
        ..Default::default()
    }
}

#[test]
fn loads_follows_events_and_reconnects() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let td = rt.block_on(TestDaemon::start(tmp.path())).unwrap();
    let paths = td.paths.clone();

    let (tx, rx) = mpsc::channel();
    let bridges = Bridges::new(paths.clone(), move |u| {
        let _ = tx.send(u);
    })
    .unwrap();
    bridges.connect_with(no_spawn());
    // No saved hosts: this machine only, as before hosts existed.
    assert_eq!(bridges.all().len(), 1);

    wait_for(&rx, "online", |u| {
        matches!(u, Update::Conn(HostKey::Local, Conn::Online))
    });
    wait_for(
        &rx,
        "empty device list with the RAM budget",
        |u| matches!(u, Update::Data(HostKey::Local, d) if d.devices.is_empty() && d.budget.is_some()),
    );

    // A device created by another client shows up through events.
    rt.block_on(async {
        let c = Client::connect(&paths.endpoint(), "test").await.unwrap();
        c.call(
            "device.create",
            json!({"name": "Pixel-ish 6.1", "image": "35"}),
        )
        .await
        .unwrap();
    });
    wait_for(
        &rx,
        "the new device",
        |u| matches!(u, Update::Data(HostKey::Local, d) if d.devices.iter().any(|i| i.device.name == "Pixel-ish 6.1")),
    );

    // The daemon goes away: the bridge notices and keeps retrying.
    rt.block_on(td.stop());
    wait_for(&rx, "reconnecting", |u| {
        matches!(u, Update::Conn(HostKey::Local, Conn::Reconnecting(_)))
    });

    // A new daemon on the same socket: back online with the same device.
    let td = rt.block_on(TestDaemon::start(tmp.path())).unwrap();
    wait_for(&rx, "online again", |u| {
        matches!(u, Update::Conn(HostKey::Local, Conn::Online))
    });
    wait_for(
        &rx,
        "the device after reconnect",
        |u| matches!(u, Update::Data(HostKey::Local, d) if d.devices.len() == 1),
    );
    rt.block_on(td.stop());
}

/// Locally a command that starts a job answers with the job: `call` doesn't
/// follow it (only a saved host's calls do, to move files).
#[test]
fn a_local_job_command_through_call_returns_the_job_at_once() {
    let tmp = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let td = rt.block_on(TestDaemon::start(tmp.path())).unwrap();
    rt.block_on(async {
        let c = Client::connect(&td.paths.endpoint(), "test").await.unwrap();
        c.call("device.create", json!({"name": "P", "image": "35"}))
            .await
            .unwrap();
    });

    let (tx, rx) = mpsc::channel();
    let bridges = Bridges::new(td.paths.clone(), move |u| {
        let _ = tx.send(u);
    })
    .unwrap();
    bridges.connect_with(no_spawn());
    wait_for(
        &rx,
        "the local data",
        |u| matches!(u, Update::Data(HostKey::Local, d) if d.devices.len() == 1),
    );

    let (done, answer) = mpsc::channel();
    bridges
        .local()
        .call("device.start", json!({"device": "P"}), move |r| {
            let _ = done.send(r);
        });
    let first = answer
        .recv_timeout(Duration::from_secs(20))
        .unwrap()
        .unwrap();
    assert!(
        jidr_client::pending_job(&first).is_some(),
        "the job itself, not its result: {first}"
    );
    drop(bridges);
    rt.block_on(td.stop());
}

#[cfg(unix)]
mod remote {
    use super::*;

    use std::sync::{Arc, Mutex};

    use jidr_client::hosts::Hosts;
    use jidr_core::{Endpoint, JidrPaths};
    use jidr_testkit::{FakeSsh, install_fake_fn, install_fake_ssh_hosts};

    /// What `jidr daemon dial` sends first: marks the connection remote.
    const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;
    const MINI: &str = "me@mini.test";
    const LOCKED: &str = "me@locked.test";
    const REFUSED: &str = "ssh: connect to host mini.test port 22: Connection refused\n";
    const DENIED: &str = "me@locked.test: Permission denied (publickey).\n";

    /// Updates from several bridges interleave: what a wait didn't match is
    /// kept for the next one.
    struct Waiter {
        rx: mpsc::Receiver<Update>,
        backlog: Vec<Update>,
    }

    impl Waiter {
        fn wait(&mut self, what: &str, f: impl Fn(&Update) -> bool) {
            if let Some(i) = self.backlog.iter().position(&f) {
                self.backlog.remove(i);
                return;
            }
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if let Ok(u) = self.rx.recv_timeout(Duration::from_millis(200)) {
                    if f(&u) {
                        return;
                    }
                    self.backlog.push(u);
                }
            }
            panic!("timed out waiting for {what}");
        }
    }

    fn is_mini(h: &HostKey) -> bool {
        *h == HostKey::Remote("mini".into())
    }

    /// The fake `ssh`: `mini` bridges to `socket` (or is refused when
    /// `broken`), `locked` refuses the key.
    fn install_ssh(
        bin: &std::path::Path,
        socket: &std::path::Path,
        stop: &std::path::Path,
        broken: bool,
    ) -> std::path::PathBuf {
        let mini = if broken {
            FakeSsh::Fail { stderr: REFUSED }
        } else {
            FakeSsh::Bridge {
                socket,
                first_line: Some(DIAL),
                stop_file: Some(stop),
            }
        };
        let locked = FakeSsh::Fail { stderr: DENIED };
        install_fake_ssh_hosts(bin, &[(MINI, mini), (LOCKED, locked)]).unwrap()
    }

    #[test]
    fn each_saved_host_has_its_own_bridge_that_reconnects() {
        let tmp = tempfile::tempdir().unwrap();
        // `TestDaemon::start(root)` serves `JidrPaths::under(root/j)`; the
        // fake goes in before any thread starts.
        let mini_root = tmp.path().join("mini");
        let Endpoint::Unix(socket) = JidrPaths::under(mini_root.join("j")).endpoint() else {
            panic!("a Unix socket");
        };
        let stop = tmp.path().join("stop-mini");
        let bin = tmp.path().join("bin");
        let ssh = install_ssh(&bin, &socket, &stop, false);
        // SAFETY: no other thread runs yet; see the file's note.
        unsafe { std::env::set_var("JIDR_SSH", &ssh) };

        let rt = tokio::runtime::Runtime::new().unwrap();
        let local = rt
            .block_on(TestDaemon::start(&tmp.path().join("local")))
            .unwrap();
        let mini = rt.block_on(TestDaemon::start(&mini_root)).unwrap();
        assert_eq!(mini.paths.endpoint(), Endpoint::Unix(socket.clone()));
        // Only mini has a device: each bridge loads its own host's data.
        rt.block_on(async {
            let c = Client::connect(&mini.paths.endpoint(), "test")
                .await
                .unwrap();
            c.call("device.create", json!({"name": "On mini", "image": "35"}))
                .await
                .unwrap();
        });
        let mut hosts = Hosts::default();
        hosts.add("mini", &format!("ssh://{MINI}")).unwrap();
        hosts.add("locked", &format!("ssh://{LOCKED}")).unwrap();
        hosts.save(&local.paths).unwrap();

        let (tx, rx) = mpsc::channel();
        let bridges = Bridges::new(local.paths.clone(), move |u| {
            let _ = tx.send(u);
        })
        .unwrap();
        bridges.connect_with(no_spawn());
        assert_eq!(bridges.all().len(), 3, "local, locked and mini");
        assert!(bridges.get(&HostKey::Remote("mini".into())).is_some());

        let mut rx = Waiter {
            rx,
            backlog: Vec::new(),
        };
        rx.wait("the local data", |u| {
            matches!(u, Update::Data(HostKey::Local, d)
                if d.devices.is_empty() && d.budget.is_some())
        });
        rx.wait("mini's data", |u| {
            matches!(u, Update::Data(h, d) if is_mini(h)
                && d.devices.iter().any(|i| i.device.name == "On mini")
                && d.budget.is_some())
        });
        rx.wait("locked needs attention", |u| {
            matches!(u, Update::Conn(HostKey::Remote(n), Conn::NeedsAttention(_))
                if n == "locked")
        });

        // Mini's side goes away (its `ssh` dies and can't come back yet):
        // reconnecting, then online with its data again once it can.
        install_ssh(&bin, &socket, &stop, true);
        rx.backlog.clear();
        std::fs::write(&stop, b"").unwrap();
        rx.wait(
            "mini reconnecting",
            |u| matches!(u, Update::Conn(h, Conn::Reconnecting(_)) if is_mini(h)),
        );
        install_ssh(&bin, &socket, &stop, false);
        rx.wait(
            "mini online again",
            |u| matches!(u, Update::Conn(h, Conn::Online) if is_mini(h)),
        );
        rx.wait(
            "mini's data after the reconnect",
            |u| matches!(u, Update::Data(h, d) if is_mini(h) && d.devices.len() == 1),
        );

        bridges.stop(&HostKey::Remote("locked".into()));
        assert!(bridges.get(&HostKey::Remote("locked".into())).is_none());
        bridges.stop(&HostKey::Local);
        assert_eq!(bridges.all().len(), 2, "the local bridge always runs");
        drop(bridges);
        rt.block_on(local.stop());
        rt.block_on(mini.stop());
    }

    /// What the remote daemon's fake `adb` saw: every call, and the bytes
    /// of the last `push`.
    #[derive(Default)]
    struct Adb {
        calls: Mutex<Vec<String>>,
        pushed: Mutex<Vec<u8>>,
    }

    #[test]
    fn a_remote_push_through_call_uploads_the_file_first() {
        let tmp = tempfile::tempdir().unwrap();
        let mini_root = tmp.path().join("mini");
        let Endpoint::Unix(socket) = JidrPaths::under(mini_root.join("j")).endpoint() else {
            panic!("a Unix socket");
        };
        let ssh = install_ssh(
            &tmp.path().join("bin"),
            &socket,
            &tmp.path().join("stop-mini"),
            false,
        );
        // SAFETY: no other thread runs yet; see the file's note.
        unsafe { std::env::set_var("JIDR_SSH", &ssh) };

        let rt = tokio::runtime::Runtime::new().unwrap();
        let local = rt
            .block_on(TestDaemon::start(&tmp.path().join("local")))
            .unwrap();
        let mini = rt.block_on(TestDaemon::start(&mini_root)).unwrap();
        // Mini has a running device whose `adb` keeps what it is pushed.
        rt.block_on(async {
            let c = Client::connect(&mini.paths.endpoint(), "test")
                .await
                .unwrap();
            c.call("device.create", json!({"name": "P", "image": "35"}))
                .await
                .unwrap();
            c.run("device.start", json!({"device": "P"}), |_| {})
                .await
                .unwrap();
        });
        let adb = Arc::new(Adb::default());
        let seen = adb.clone();
        install_fake_fn(
            &mini.studio.join("platform-tools"),
            "adb",
            move |call, reply| {
                seen.calls.lock().unwrap().push(call.line());
                if call.arg(0) == "push" {
                    *seen.pushed.lock().unwrap() = std::fs::read(call.arg(1)).unwrap();
                }
                reply.out("Success\n");
                0
            },
        )
        .unwrap();
        let mut hosts = Hosts::default();
        hosts.add("mini", &format!("ssh://{MINI}")).unwrap();
        hosts.save(&local.paths).unwrap();

        let (tx, rx) = mpsc::channel();
        let bridges = Bridges::new(local.paths.clone(), move |u| {
            let _ = tx.send(u);
        })
        .unwrap();
        bridges.connect_with(no_spawn());
        let mut rx = Waiter {
            rx,
            backlog: Vec::new(),
        };
        rx.wait(
            "mini's data",
            |u| matches!(u, Update::Data(h, d) if is_mini(h) && d.devices.len() == 1),
        );

        let file = tmp.path().join("notes.txt");
        std::fs::write(&file, b"from this machine").unwrap();
        let (done, answer) = mpsc::channel();
        bridges.get(&HostKey::Remote("mini".into())).unwrap().call(
            "file.push",
            json!({"device": "P", "local": file, "remote": "/sdcard/Download/notes.txt"}),
            move |r| {
                let _ = done.send(r);
            },
        );
        answer
            .recv_timeout(Duration::from_secs(30))
            .unwrap()
            .unwrap();

        let log = adb.calls.lock().unwrap().join("\n");
        let push = log.lines().find(|l| l.contains("push")).expect(&log);
        let inside = mini.paths.transfers_dir();
        assert!(push.contains(&*inside.to_string_lossy()), "{push}");
        assert!(!push.contains(&*file.to_string_lossy()), "{push}");
        assert_eq!(*adb.pushed.lock().unwrap(), b"from this machine");
        let left = std::fs::read_dir(&inside).map_or(0, |d| d.count());
        assert_eq!(left, 0, "the upload is removed after the command");

        drop(bridges);
        rt.block_on(local.stop());
        rt.block_on(mini.stop());
    }
}
