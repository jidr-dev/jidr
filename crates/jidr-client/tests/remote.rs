//! `Client::connect_host`: the SSH transport through the fake `ssh` (D53).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(unix)]

use std::path::{Path, PathBuf};

use jidr_client::Client;
use jidr_client::hosts::Hosts;
use jidr_client::ssh::SshOptions;
use jidr_core::{Endpoint, ErrorCode, JidrPaths};
use jidr_daemon::testing::TestDaemon;
use jidr_testkit::{FakeSsh, install_fake, install_fake_ssh};
use serde_json::json;

const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

/// A client's own paths with one host, `mini`.
fn client_paths(tmp: &Path) -> JidrPaths {
    let paths = JidrPaths::under(tmp.join("client"));
    let mut hosts = Hosts::default();
    hosts.add("mini", "ssh://me@mini.local:2222").unwrap();
    hosts.save(&paths).unwrap();
    paths
}

fn opts(ssh: PathBuf) -> SshOptions {
    SshOptions { program: Some(ssh) }
}

#[tokio::test]
async fn connect_host_reaches_the_daemon_through_ssh() {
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
    let paths = client_paths(tmp.path());

    let c = Client::connect_host_with(&paths, "mini", "test", &opts(ssh))
        .await
        .unwrap();
    assert!(c.daemon().host.is_some(), "hello names the server's host");
    assert_eq!(c.call("device.list", json!({})).await.unwrap(), json!([]));

    // Under a long temp folder this is the `/tmp/jidr-<hash>` fallback.
    let control = jidr_client::ssh::control_dir(&paths);
    assert!(control.is_dir(), "the control socket folder is created");
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&control).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    drop(c);
    d.stop().await;
}

#[tokio::test]
async fn an_unknown_host_is_not_found() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = client_paths(tmp.path());
    let e = Client::connect_host(&paths, "nope", "test")
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn ssh_failures_become_typed_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = client_paths(tmp.path());
    let cases: [(&str, i32, Option<&str>); 13] = [
        ("Host key verification failed.\n", 255, Some("host_key")),
        (
            "@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@\nHost key verification failed.\n",
            255,
            Some("host_key"),
        ),
        (
            "me@mini.local: Permission denied (publickey,password).\n",
            255,
            Some("auth"),
        ),
        ("Too many authentication failures\n", 255, Some("auth")),
        ("bash: jidr: command not found\n", 127, Some("no_jidr")),
        ("sh: 1: jidr: not found\n", 127, Some("no_jidr")),
        ("zsh:1: command not found: jidr\n", 127, Some("no_jidr")),
        (
            "ssh: Could not resolve hostname mini.local: nodename nor servname provided\n",
            255,
            Some("unreachable"),
        ),
        (
            "ssh: connect to host mini.local port 2222: Connection refused\n",
            255,
            Some("unreachable"),
        ),
        (
            "ssh: connect to host mini.local port 2222: Connection timed out\n",
            255,
            Some("unreachable"),
        ),
        (
            "ssh: connect to host mini.local port 2222: Operation timed out\n",
            255,
            Some("unreachable"),
        ),
        (
            "ssh: connect to host mini.local port 2222: No route to host\n",
            255,
            Some("unreachable"),
        ),
        ("something nobody planned for\n", 255, None),
    ];
    for (stderr, exit, kind) in cases {
        let ssh = install_fake(
            &tmp.path().join("bin"),
            "ssh",
            &json!([{ "stderr": stderr, "exit": exit }]),
        )
        .unwrap();
        let e = Client::connect_host_with(&paths, "mini", "test", &opts(ssh))
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Unexpected, "{stderr}");
        let got = e
            .data
            .as_ref()
            .and_then(|d| d.get("ssh"))
            .and_then(|k| k.as_str());
        assert_eq!(got, kind, "{stderr}: {}", e.message);
        if kind.is_some() {
            assert!(e.message.contains("mini"), "{}", e.message);
        } else {
            assert!(e.message.contains("nobody planned"), "{}", e.message);
        }
    }
    let ssh = install_fake(
        &tmp.path().join("bin"),
        "ssh",
        &json!([{ "stderr": "Host key verification failed.\n", "exit": 255 }]),
    )
    .unwrap();
    let e = Client::connect_host_with(&paths, "mini", "test", &opts(ssh))
        .await
        .unwrap_err();
    assert!(
        e.message.contains("ssh -p 2222 me@mini.local"),
        "{}",
        e.message
    );
}

#[tokio::test]
async fn a_missing_ssh_program_is_unexpected() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = client_paths(tmp.path());
    let e = Client::connect_host_with(&paths, "mini", "test", &opts(tmp.path().join("no-ssh")))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Unexpected);
    assert!(e.message.contains("cannot run ssh"), "{}", e.message);
}
