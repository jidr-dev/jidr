//! `probe_host` through the fake `ssh` (D53, #140).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]
// `JIDR_SSH` points the client at the fake `ssh`. It is set before the test
// starts any thread, and nextest runs each test in its own process.
#![allow(unsafe_code)]

use jidr_client::hosts::Hosts;
use jidr_client::probe::probe_host;
use jidr_core::{Endpoint, ErrorCode, JidrPaths};
use jidr_daemon::testing::TestDaemon;
use jidr_testkit::{FakeSsh, install_fake_ssh};

const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

#[tokio::test]
async fn probe_host_reports_the_host_behind_the_fake_ssh() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let Endpoint::Unix(socket) = d.paths.endpoint() else {
        panic!("a Unix socket");
    };
    let ssh = install_fake_ssh(
        &tmp.path().join("bin"),
        FakeSsh::Bridge {
            socket: &socket,
            first_line: Some(DIAL),
            stop_file: None,
        },
    )
    .unwrap();
    // SAFETY: the fake `ssh` is only read when a connection dials; see the file's note.
    unsafe { std::env::set_var("JIDR_SSH", &ssh) };
    let paths = JidrPaths::under(tmp.path().join("client"));
    let mut hosts = Hosts::default();
    hosts.add("mini", "ssh://me@mini.local").unwrap();
    hosts.save(&paths).unwrap();

    let p = probe_host(&paths, "mini", "test").await.unwrap();
    assert_eq!(p.host, "mini");
    assert_eq!(p.transport, "ssh");
    assert_eq!(p.devices, 0);
    assert_eq!(p.running, 0);
    assert!(p.server.is_some());
    assert!(p.budget.is_some());
    assert_eq!(p.version, env!("CARGO_PKG_VERSION"));

    let err = probe_host(&paths, "nope", "test").await.unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    d.stop().await;
}
