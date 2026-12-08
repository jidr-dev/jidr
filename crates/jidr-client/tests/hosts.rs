//! `hosts.json`, host/device names and `Client::require_command` (D53).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use jidr_client::hosts::{Hosts, SshTarget};
use jidr_client::resolve::Resolved;
use jidr_client::{Client, first_release};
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
