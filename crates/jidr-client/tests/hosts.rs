//! `hosts.json`, host targets (D53, D57), host/device names and
//! `Client::require_command` (D53).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use jidr_client::hosts::{Hosts, SshTarget, Target};
use jidr_client::resolve::Resolved;
use jidr_client::{Client, first_release, pair_host};
use jidr_core::{ErrorCode, JidrPaths};
use jidr_daemon::testing::TestDaemon;

fn paths(tmp: &tempfile::TempDir) -> JidrPaths {
    JidrPaths::under(tmp.path())
}

#[test]
fn hosts_round_trip_through_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let p = paths(&tmp);
    assert!(
        Hosts::load(&p).unwrap().list().is_empty(),
        "missing file is empty"
    );

    let mut h = Hosts::default();
    h.add("mini", "ssh://me@mini.local").unwrap();
    h.add("aws", "ssh://ubuntu@10.0.0.7:2222").unwrap();
    h.save(&p).unwrap();

    let back = Hosts::load(&p).unwrap();
    assert_eq!(back, h);
    let names: Vec<_> = back.list().iter().map(|h| h.name.as_str()).collect();
    assert_eq!(names, ["mini", "aws"]);
    assert!(
        !p.hosts_file().with_extension("json.tmp").exists(),
        "no temporary file is left behind"
    );

    let mut back = back;
    assert_eq!(back.remove("mini").unwrap().url, "ssh://me@mini.local");
    assert_eq!(back.remove("mini").unwrap_err().code, ErrorCode::NotFound);
    back.save(&p).unwrap();
    assert_eq!(Hosts::load(&p).unwrap().list().len(), 1);
}

#[test]
fn bad_names_urls_and_duplicates_are_refused() {
    let mut h = Hosts::default();
    h.add("mini", "ssh://me@mini").unwrap();
    for (name, url) in [
        ("mini", "ssh://me@other"),
        ("", "ssh://me@x"),
        ("a/b", "ssh://me@x"),
        ("a:b", "ssh://me@x"),
        ("-x", "ssh://me@x"),
        ("ok", "http://me@x"),
        ("ok", "me@x"),
        ("ok", "ssh://"),
        ("ok", "ssh://me@"),
        ("ok", "ssh://me@x:0"),
        ("ok", "ssh://me@x:99999"),
        ("ok", "ssh://me@x:abc"),
        ("ok", "ssh://-oProxyCommand=x"),
        ("ok", "ssh://me@x/path"),
    ] {
        let e = h.add(name, url).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "{name:?} {url:?}");
    }
    assert_eq!(h.list().len(), 1, "nothing was added");
}

/// `any` and `local` are reserved for new hosts (D58), whatever the case,
/// and the refusal says what each one means.
#[test]
fn reserved_names_are_refused_by_add() {
    let mut h = Hosts::default();
    for (name, means) in [
        ("any", "any host"),
        ("Any", "any host"),
        ("ANY", "any host"),
        ("local", "this machine"),
        ("Local", "this machine"),
    ] {
        let e = h.add(name, "ssh://me@x").unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "{name}");
        assert!(e.message.contains("reserved"), "{}", e.message);
        assert!(e.message.contains(means), "{name}: {}", e.message);
    }
    assert!(h.list().is_empty());
    h.add("anywhere", "ssh://me@x").unwrap();
}

/// A paired `jidr://` host can't take a reserved name either (D57, D58), and
/// `pair_host` refuses one before it connects or reads the token.
#[tokio::test]
async fn reserved_names_are_refused_for_paired_hosts() {
    let tmp = tempfile::tempdir().unwrap();
    let p = paths(&tmp);
    let pin = jidr_tls::Pin::parse(&format!("sha256:{}", "ab".repeat(32))).unwrap();
    let mut h = Hosts::default();
    for name in ["any", "Local"] {
        let e = h
            .add_paired(name, "jidr://10.0.0.7:7444", &pin)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "{name}");
        assert!(e.message.contains("reserved"), "{}", e.message);
        let e = pair_host(&p, name, "jidr://127.0.0.1:1", "not-a-token", None)
            .await
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "{name}");
        assert!(e.message.contains("reserved"), "{}", e.message);
    }
    assert!(h.list().is_empty());
    assert!(!p.hosts_file().exists(), "nothing was saved");
}

/// A `hosts.json` written before the names were reserved still loads.
#[test]
fn an_existing_reserved_name_still_loads() {
    let tmp = tempfile::tempdir().unwrap();
    let p = paths(&tmp);
    std::fs::create_dir_all(&p.data).unwrap();
    std::fs::write(
        p.hosts_file(),
        r#"{"hosts":[{"name":"any","url":"ssh://me@x","added_at":"2026-01-01T00:00:00Z"}]}"#,
    )
    .unwrap();
    let h = Hosts::load(&p).unwrap();
    assert_eq!(h.list()[0].name, "any");
}

#[test]
fn a_hand_edited_bad_file_is_an_error_and_is_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let p = paths(&tmp);
    std::fs::create_dir_all(&p.data).unwrap();
    for text in [
        "not json",
        r#"{"hosts":[{"name":"a","url":"http://x","added_at":"2026-01-01T00:00:00Z"}]}"#,
        r#"{"hosts":[
            {"name":"a","url":"ssh://x","added_at":"2026-01-01T00:00:00Z"},
            {"name":"a","url":"ssh://y","added_at":"2026-01-01T00:00:00Z"}]}"#,
    ] {
        std::fs::write(p.hosts_file(), text).unwrap();
        let e = Hosts::load(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "{text}");
        assert_eq!(std::fs::read_to_string(p.hosts_file()).unwrap(), text);
    }
}

#[test]
fn ssh_targets_parse() {
    let t = SshTarget::parse("ssh://ubuntu@10.0.0.7:2222").unwrap();
    assert_eq!(t.user.as_deref(), Some("ubuntu"));
    assert_eq!((t.host.as_str(), t.port), ("10.0.0.7", Some(2222)));
    assert_eq!(t.destination(), "ubuntu@10.0.0.7");
    let t = SshTarget::parse("ssh://mini").unwrap();
    assert_eq!((t.user, t.port), (None, None));
}

#[test]
fn host_targets_parse() {
    let tls = |host: &str, port| Target::Tls {
        host: host.to_owned(),
        port,
    };
    assert_eq!(
        Target::parse("ssh://ubuntu@10.0.0.7:2222").unwrap(),
        Target::Ssh(SshTarget::parse("ssh://ubuntu@10.0.0.7:2222").unwrap())
    );
    for (url, want) in [
        ("jidr://mini.local:7445", tls("mini.local", 7445)),
        ("jidr://10.0.0.7:1", tls("10.0.0.7", 1)),
        ("jidr://mini", tls("mini", 7444)),
        ("jidr://[::1]:7444", tls("::1", 7444)),
        ("jidr://[fe80::1]", tls("fe80::1", 7444)),
    ] {
        assert_eq!(Target::parse(url).unwrap(), want, "{url}");
    }
    for bad in [
        "jidr://",
        "jidr://:7444",
        "jidr://mini:",
        "jidr://mini:0",
        "jidr://mini:99999",
        "jidr://mini:abc",
        "jidr://::1:7444",
        "jidr://[::1",
        "jidr://[mini]:7444",
        "jidr://[::1]7444",
        "jidr://[::1]:",
        "jidr://me@mini",
        "jidr://mini/path",
        "jidr://mini:7444/",
        "jidr://-x",
        "http://mini",
        "mini:7444",
    ] {
        let e = Target::parse(bad).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "{bad}");
    }
}

#[test]
fn a_phase_1_file_loads_and_saves_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let p = paths(&tmp);
    std::fs::create_dir_all(&p.data).unwrap();
    let text = r#"{"hosts":[
        {"name":"mini","url":"ssh://me@mini.local","added_at":"2026-01-01T00:00:00Z"},
        {"name":"aws","url":"ssh://ubuntu@10.0.0.7:2222","added_at":"2026-01-02T00:00:00Z"}]}"#;
    std::fs::write(p.hosts_file(), text).unwrap();
    let hosts = Hosts::load(&p).unwrap();
    assert!(hosts.list().iter().all(|h| h.pin.is_none()));
    assert!(matches!(
        hosts.get("aws").unwrap().target().unwrap(),
        Target::Ssh(_)
    ));
    hosts.save(&p).unwrap();
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(p.hosts_file()).unwrap()).unwrap();
    let before: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(saved, before, "no `pin` key is written for ssh:// hosts");
}

#[test]
fn a_jidr_host_needs_a_valid_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let p = paths(&tmp);
    std::fs::create_dir_all(&p.data).unwrap();
    let pin = format!("sha256:{}", "ab".repeat(32));
    let entry = |pin: Option<&str>| {
        let mut h = serde_json::json!({
            "name": "lab", "url": "jidr://10.0.0.7:7444", "added_at": "2026-01-01T00:00:00Z"
        });
        if let Some(pin) = pin {
            h["pin"] = pin.into();
        }
        serde_json::json!({ "hosts": [h] }).to_string()
    };
    for bad in [
        None,
        Some(""),
        Some("ab"),
        Some("sha256:abc"),
        Some(&*format!("sha1:{}", "ab".repeat(32))),
    ] {
        let text = entry(bad);
        std::fs::write(p.hosts_file(), &text).unwrap();
        let e = Hosts::load(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "{text}");
        assert_eq!(std::fs::read_to_string(p.hosts_file()).unwrap(), text);
    }

    std::fs::write(p.hosts_file(), entry(Some(&pin))).unwrap();
    let hosts = Hosts::load(&p).unwrap();
    let lab = hosts.get("lab").unwrap();
    assert_eq!(lab.pin.as_deref(), Some(pin.as_str()));
    assert_eq!(
        lab.target().unwrap(),
        Target::Tls {
            host: "10.0.0.7".into(),
            port: 7444
        }
    );

    // `add` takes no pin, so it can't save a jidr:// host.
    let mut h = Hosts::default();
    assert_eq!(
        h.add("lab", "jidr://10.0.0.7:7444").unwrap_err().code,
        ErrorCode::Usage
    );
    assert!(h.list().is_empty());
}

/// `connect_host` dials a saved `jidr://` host over TLS (D57): with nothing
/// listening it fails at once with `data.tls: "unreachable"` and the host.
#[tokio::test]
async fn connect_host_dials_a_jidr_host() {
    let tmp = tempfile::tempdir().unwrap();
    let p = paths(&tmp);
    std::fs::create_dir_all(&p.data).unwrap();
    // A port nothing listens on: reserved, then let go.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let text = serde_json::json!({ "hosts": [{
        "name": "lab",
        "url": format!("jidr://127.0.0.1:{port}"),
        "added_at": "2026-01-01T00:00:00Z",
        "pin": format!("sha256:{}", "ab".repeat(32)),
    }]});
    std::fs::write(p.hosts_file(), text.to_string()).unwrap();
    let e = Client::connect_host(&p, "lab", "test").await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Unexpected, "{e:?}");
    let data = e.data.clone().unwrap_or_default();
    assert_eq!(data["tls"], "unreachable", "{e:?}");
    assert_eq!(data["host"], "lab", "{e:?}");
}

#[test]
fn names_resolve_only_against_known_hosts() {
    let mut hosts = Hosts::default();
    assert_eq!(
        hosts.resolve("mini/Pixel").unwrap(),
        Resolved::Local("mini/Pixel"),
        "no host named mini: the name stays local"
    );

    hosts.add("mini", "ssh://me@mini").unwrap();
    match hosts.resolve("mini/Pixel").unwrap() {
        Resolved::Remote { host, device } => {
            assert_eq!((host.name.as_str(), device), ("mini", "Pixel"));
        }
        other => panic!("{other:?}"),
    }
    // Only the first slash splits.
    assert!(matches!(
        hosts.resolve("mini/a/b").unwrap(),
        Resolved::Remote { device: "a/b", .. }
    ));
    // Other names and adb serials stay local.
    for local in [
        "Pixel",
        "mini",
        "other/Pixel",
        "emulator-5554",
        "192.168.1.5:5555",
    ] {
        assert_eq!(hosts.resolve(local).unwrap(), Resolved::Local(local));
    }
    // `host:device` and `host/` are usage errors.
    for bad in ["mini:Pixel", "mini/"] {
        assert_eq!(
            hosts.resolve(bad).unwrap_err().code,
            ErrorCode::Usage,
            "{bad}"
        );
    }
}

#[tokio::test]
async fn require_command_checks_commands_list() {
    let tmp = tempfile::tempdir().unwrap();
    let d = TestDaemon::start(tmp.path()).await.unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();

    c.require_command("device.list").await.unwrap();

    let e = c.require_command("nope.nothing").await.unwrap_err();
    assert_eq!(e.code, ErrorCode::DaemonStale);
    let data = e.data.unwrap();
    assert_eq!(data["remote"], true);
    assert_eq!(data["command"], "nope.nothing");
    assert_eq!(data["server_version"], jidr_client::VERSION);
    assert!(data["needs_version"].is_null());
}

#[test]
fn the_version_table_names_the_first_release() {
    assert_eq!(first_release("ui.dump"), Some("0.11.0"));
    assert_eq!(first_release("transfer.upload"), Some("0.12.0"));
    assert_eq!(first_release("simulator.renew"), Some("0.12.0"));
    assert_eq!(first_release("stream.open"), Some("0.12.0"));
    assert_eq!(first_release("device.list"), None);
}
