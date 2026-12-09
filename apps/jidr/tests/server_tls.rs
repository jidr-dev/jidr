//! `jidr server listen`, `pair` and `clients`, and `jidr remote add --pair`
//! (D57), with the real `jidr` binary and two homes: a server daemon that
//! listens on 127.0.0.1 and a client that pairs with it over TLS.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Env;
use serde_json::Value;

/// Starts the server's listener on a free loopback port; returns its URL.
fn listening(server: &Env) -> String {
    let listen = server.ok(&["server", "listen", "--addr", "127.0.0.1:0"]);
    assert_eq!(listen["listening"], true, "{listen}");
    let addr = listen["addr"].as_str().unwrap();
    assert!(
        addr.starts_with("127.0.0.1:") && !addr.ends_with(":0"),
        "{addr}"
    );
    assert!(listen["pin"].as_str().unwrap().starts_with("sha256:"));
    format!("jidr://{addr}")
}

fn names(clients: &Value) -> Vec<String> {
    clients
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn pair_use_list_and_revoke_a_client() {
    let server = Env::new_server();
    let url = listening(&server);

    let pair = server.ok(&["server", "pair", "--name", "laptop"]);
    let token = pair["token"].as_str().unwrap();
    assert_eq!(pair["url"], url.as_str());
    assert!(
        pair["command"]
            .as_str()
            .unwrap()
            .ends_with(&format!("{url} --pair {token}")),
        "{pair}"
    );
    assert!(pair["expires_at"].is_string(), "{pair}");

    let client = Env::new();
    let added = client.ok(&["remote", "add", "mini", &url, "--pair", token]);
    assert_eq!(added["host"]["transport"], "tls", "{added}");
    assert_eq!(added["host"]["url"], url.as_str());
    assert_eq!(added["host"]["pin"], pair["pin"]);
    assert_eq!(added["test"]["tls"], "ok", "{added}");

    assert_eq!(
        client.ok(&["--host", "mini", "device", "list"]),
        Value::Array(vec![])
    );
    let ls = client.ok(&["remote", "ls"]);
    assert_eq!(ls[0]["transport"], "tls", "{ls}");
    let text = String::from_utf8(client.jidr(&["remote", "ls"]).stdout).unwrap();
    assert!(text.contains("TRANSPORT") && text.contains("tls"), "{text}");
    let tested = client.ok(&["remote", "test", "mini"]);
    assert_eq!(tested["transport"], "tls", "{tested}");
    let text = String::from_utf8(client.jidr(&["remote", "test", "mini"]).stdout).unwrap();
    assert!(text.contains("mini: tls ok"), "{text}");

    let clients = server.ok(&["server", "clients"]);
    assert_eq!(names(&clients), ["laptop"]);
    let status = server.ok(&["server", "status"]);
    assert_eq!(status["listen"]["addr"], url.trim_start_matches("jidr://"));
    assert_eq!(status["paired_clients"], 1, "{status}");

    let removed = server.ok(&["server", "clients", "rm", "laptop"]);
    assert_eq!(removed["name"], "laptop");
    assert_eq!(server.ok(&["server", "clients"]), Value::Array(vec![]));

    let e = client.fail(&["--host", "mini", "device", "list"], 2);
    assert!(e["message"].as_str().unwrap().contains("not paired"), "{e}");
    assert_eq!(e["data"]["reason"], "not_paired", "{e}");
}

#[test]
fn a_pairing_without_a_name_is_named_after_the_key() {
    let server = Env::new_server();
    let url = listening(&server);
    let token = server.ok(&["server", "pair"])["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let client = Env::new();
    client.ok(&["remote", "add", "mini", &url, "--pair", &token]);
    let clients = server.ok(&["server", "clients"]);
    let name = &names(&clients)[0];
    let hex = name
        .strip_prefix("client-")
        .unwrap_or_else(|| panic!("{name}"));
    assert!(
        hex.len() == 8 && hex.chars().all(|c| c.is_ascii_hexdigit()),
        "{name}"
    );
}

#[test]
fn as_names_the_client_and_a_used_token_is_refused() {
    let server = Env::new_server();
    let url = listening(&server);
    let token = server.ok(&["server", "pair"])["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let client = Env::new();
    client.ok(&[
        "remote", "add", "mini", &url, "--pair", &token, "--as", "ci-box",
    ]);
    assert_eq!(names(&server.ok(&["server", "clients"])), ["ci-box"]);

    // Another install with the same token: it worked once.
    let other = Env::new();
    let e = other.fail(&["remote", "add", "mini", &url, "--pair", &token], 2);
    assert_eq!(e["data"]["reason"], "pair_refused", "{e}");
    assert!(
        e["message"].as_str().unwrap().contains("was not saved"),
        "{e}"
    );
    assert_eq!(other.ok(&["remote", "ls"]), Value::Array(vec![]));
}

/// CR-4: the server still trusts this machine's key, so a new token adds
/// the host again. TL-26: that token is spent all the same.
#[test]
fn pairing_again_after_removing_the_host_here_adds_it_back() {
    let server = Env::new_server();
    let url = listening(&server);
    let token = server.ok(&["server", "pair", "--name", "laptop"])["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let client = Env::new();
    client.ok(&["remote", "add", "mini", &url, "--pair", &token]);
    client.ok(&["remote", "rm", "mini"]);

    let token = server.ok(&["server", "pair"])["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let added = client.ok(&["remote", "add", "mini", &url, "--pair", &token]);
    assert_eq!(added["test"]["tls"], "ok", "{added}");
    assert_eq!(client.ok(&["remote", "ls"])[0]["name"], "mini");
    assert_eq!(names(&server.ok(&["server", "clients"])), ["laptop"]);

    // The token is spent: another install can't pair with it.
    let other = Env::new();
    let e = other.fail(&["remote", "add", "mini", &url, "--pair", &token], 2);
    assert_eq!(e["data"]["reason"], "pair_refused", "{e}");
    assert_eq!(names(&server.ok(&["server", "clients"])), ["laptop"]);
}

/// Contract P3-6: `server status` shows a saved address the daemon keeps
/// trying, as `server listen` does, not `off`.
#[test]
fn status_shows_an_address_the_daemon_keeps_trying() {
    let server = Env::new_server();
    // What a daemon that couldn't bind its saved address at start sees.
    let paths = jidr_core::JidrPaths::under(server.home.clone());
    std::fs::create_dir_all(paths.tls_dir()).unwrap();
    std::fs::write(paths.listen_file(), r#"{"addr":"127.0.0.1:9"}"#).unwrap();
    let status = server.ok(&["server", "status"]);
    assert_eq!(status["listen"], Value::Null, "{status}");
    assert_eq!(status["listen_trying"], "127.0.0.1:9", "{status}");
    let text = String::from_utf8(server.jidr(&["server", "status"]).stdout).unwrap();
    assert!(
        text.contains("TLS listener: not accepting yet (retrying 127.0.0.1:9)"),
        "{text}"
    );

    server.ok(&["server", "listen", "--off"]);
    let status = server.ok(&["server", "status"]);
    assert_eq!(status["listen_trying"], Value::Null, "{status}");
    let text = String::from_utf8(server.jidr(&["server", "status"]).stdout).unwrap();
    assert!(text.contains("TLS listener: off"), "{text}");
}

#[test]
fn pair_and_url_schemes_must_match() {
    let client = Env::new();
    let e = client.fail(
        &[
            "remote",
            "add",
            "mini",
            "ssh://me@mini",
            "--pair",
            "jidr-pair-1.x.y",
        ],
        2,
    );
    assert!(e["message"].as_str().unwrap().contains("--pair"), "{e}");
    let e = client.fail(&["remote", "add", "mini", "jidr://127.0.0.1:7444"], 2);
    assert!(
        e["message"].as_str().unwrap().contains("jidr server pair"),
        "{e}"
    );
    assert_eq!(client.ok(&["remote", "ls"]), Value::Array(vec![]));
}

#[test]
fn the_server_commands_refuse_a_host() {
    let mut env = Env::new_server();
    for args in [
        &[
            "--host",
            "mini",
            "server",
            "listen",
            "--addr",
            "127.0.0.1:0",
        ][..],
        &["--host", "mini", "server", "pair"],
        &["--host", "mini", "server", "clients"],
        &["--host", "mini", "server", "clients", "rm", "laptop"],
    ] {
        let e = env.fail(args, 2);
        assert!(
            e["message"].as_str().unwrap().contains("this machine only"),
            "{args:?}: {e}"
        );
    }
    env.set_env("JIDR_HOST", "mini");
    env.fail(&["server", "listen"], 2);
}

#[test]
fn listen_shows_and_stops_and_a_plain_daemon_refuses() {
    let server = Env::new_server();
    let off = server.ok(&["server", "listen"]);
    assert_eq!(off["listening"], false, "{off}");
    let text = String::from_utf8(server.jidr(&["server", "listen"]).stdout).unwrap();
    assert!(text.contains("is off"), "{text}");
    listening(&server);
    let stopped = server.ok(&["server", "listen", "--off"]);
    assert_eq!(stopped["listening"], false, "{stopped}");

    let plain = Env::new();
    let e = plain.fail(&["server", "listen", "--addr", "127.0.0.1:0"], 2);
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("jidr server install"),
        "{e}"
    );
}
