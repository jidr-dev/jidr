//! Remote syncs (D53, #136): `file.sync.start` without `local` on a `dial`
//! connection syncs a staging folder in the transfers folder, which belongs
//! to that connection and goes away with the sync.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{Conn, Harness};
use jidr_testkit::install_fake;
use serde_json::{Value, json};

const DIAL: &str = r#"{"jsonrpc":"2.0","method":"dial","params":{"ssh_client":"10.0.0.2 5000 22","ssh_connection":"10.0.0.2 5000 10.0.0.1 22"}}"#;

/// A connection that sent `dial` and then `hello`.
async fn remote(h: &Harness) -> Conn {
    let mut c = h.conn().await;
    c.send_raw(DIAL).await;
    let r = c
        .call(
            "hello",
            json!({ "version": jidr_daemon::VERSION, "protocol": "0.1", "client": "test" }),
        )
        .await;
    assert!(r.get("result").is_some(), "{r}");
    c
}

/// Replaces the fake SDK's adb with one that logs its arguments.
fn logging_adb(h: &Harness) -> PathBuf {
    let log = h.tmp.path().join("adb.log");
    install_fake(
        &h.tmp.path().join("studio/platform-tools"),
        "adb",
        &json!([{ "log_args_to": log, "stdout": "ok\n" }]),
    )
    .unwrap();
    log
}

fn adb_log(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

async fn running_device(c: &mut Conn, name: &str) {
    c.ok("device.create", json!({ "name": name, "image": "35" }))
        .await;
    c.run("device.start", json!({ "device": name })).await;
}

/// Reads events until `pick` returns something, for at most 15 s.
async fn wait_for<T>(sub: &mut Conn, mut pick: impl FnMut(&str, &Value) -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let v = sub.read().await;
            if v["method"] == "event"
                && let Some(t) = pick(
                    v["params"]["topic"].as_str().unwrap_or_default(),
                    &v["params"]["data"],
                )
            {
                return t;
            }
        }
    })
    .await
    .expect("event never came")
}

async fn synced(sub: &mut Conn, id: &Value, ok: impl Fn(&Value) -> bool) -> Value {
    wait_for(sub, |topic, d| {
        (topic == "file.sync.synced" && &d["id"] == id && ok(d)).then(|| d.clone())
    })
    .await
}

/// Waits for sync `id`'s `file.sync.stopped` and returns its reason.
async fn stopped(sub: &mut Conn, id: &Value) -> Value {
    wait_for(sub, |topic, d| {
        (topic == "file.sync.stopped" && &d["id"] == id).then(|| d["reason"].clone())
    })
    .await
}

/// A remote sync's staging folder, checked to be `<transfers>/sync/<id>`.
fn staging_of(h: &Harness, s: &Value) -> PathBuf {
    let root = std::fs::canonicalize(h.paths.transfers_dir()).unwrap();
    let staging = PathBuf::from(s["staging"].as_str().expect("a staging folder"));
    assert_eq!(
        staging,
        root.join("sync").join(s["id"].as_str().unwrap()),
        "{s}"
    );
    assert_eq!(s["local"], s["staging"], "{s}");
    assert!(staging.is_dir(), "{s}");
    staging
}

async fn subscribed(h: &Harness) -> Conn {
    let mut sub = h.client().await;
    sub.ok("events.subscribe", json!({ "topics": ["file.sync."] }))
        .await;
    sub
}

#[tokio::test]
async fn a_remote_sync_pushes_its_staging_folder_and_ends_with_its_connection() {
    let h = Harness::start().await;
    let log = logging_adb(&h);
    let mut local = h.client().await;
    let mut sub = subscribed(&h).await;
    running_device(&mut local, "P").await;
    let mut c = remote(&h).await;

    let s = c
        .ok(
            "file.sync.start",
            json!({ "device": "P", "remote": "/sdcard/Download/site" }),
        )
        .await;
    let id = s["id"].clone();
    let staging = staging_of(&h, &s);
    assert_eq!(s["remote"], "/sdcard/Download/site");
    synced(&mut sub, &id, |_| true).await;

    // A file the client puts into staging reaches the device.
    std::fs::write(staging.join("index.html"), "<h1>hi</h1>").unwrap();
    synced(&mut sub, &id, |d| d["pushed"] == 1).await;
    let l = adb_log(&log);
    assert!(
        l.contains(&format!(
            "push {} /sdcard/Download/site/",
            staging.join("index.html").display()
        )),
        "{l}"
    );

    // Listed with its staging folder; a local sync has none.
    let list = local.ok("file.sync.list", json!({})).await;
    assert_eq!(list[0]["staging"], s["staging"], "{list}");

    drop(c);
    assert_eq!(stopped(&mut sub, &id).await, "client_gone");
    assert!(!staging.exists());
    assert_eq!(local.ok("file.sync.list", json!({})).await, json!([]));
    h.stop().await;
}

#[tokio::test]
async fn stop_and_replace_end_a_remote_sync_and_delete_its_staging() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    let mut sub = subscribed(&h).await;
    running_device(&mut local, "P").await;
    let mut first = remote(&h).await;
    let params = json!({ "device": "P", "remote": "/sdcard/Download/site" });

    // `file.sync.stop`, from any connection.
    let s = first.ok("file.sync.start", params.clone()).await;
    let staging = staging_of(&h, &s);
    local.ok("file.sync.stop", json!({ "id": s["id"] })).await;
    assert_eq!(stopped(&mut sub, &s["id"]).await, "requested");
    assert!(!staging.exists());

    // A reconnected client replaces its old sync while the old connection
    // is still open.
    let old = first.ok("file.sync.start", params.clone()).await;
    let old_staging = staging_of(&h, &old);
    let mut second = remote(&h).await;
    let mut again = params.clone();
    again["replace"] = old["id"].clone();
    let new = second.ok("file.sync.start", again).await;
    assert_eq!(stopped(&mut sub, &old["id"]).await, "requested");
    assert!(!old_staging.exists());
    let new_staging = staging_of(&h, &new);

    // The old connection closing leaves the new sync alone.
    drop(first);
    let list = local.ok("file.sync.list", json!({})).await;
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["id"], new["id"], "{list}");
    assert!(new_staging.is_dir());

    // An id that names no sync is ignored.
    let other = second
        .ok(
            "file.sync.start",
            json!({
                "device": "P",
                "remote": "/sdcard/Download/other",
                "replace": "00000000-0000-4000-8000-000000000000",
            }),
        )
        .await;
    staging_of(&h, &other);

    // A sync of a local folder can't be replaced.
    let dir = h.tmp.path().join("mine");
    std::fs::create_dir_all(&dir).unwrap();
    let mine = local
        .ok("file.sync.start", json!({ "device": "P", "local": dir }))
        .await;
    let e = second
        .err(
            "file.sync.start",
            json!({ "device": "P", "remote": "/sdcard/Download/x", "replace": mine["id"] }),
        )
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(
        e["message"].as_str().unwrap().contains("not a remote sync"),
        "{e}"
    );
    h.stop().await;
}

#[tokio::test]
async fn local_and_remote_are_each_required_where_they_apply() {
    let h = Harness::start().await;
    logging_adb(&h);
    let mut local = h.client().await;
    running_device(&mut local, "P").await;
    let mut c = remote(&h).await;
    let dir = h.tmp.path().join("mine");
    std::fs::create_dir_all(&dir).unwrap();

    // A local connection still names its folder.
    let e = local.err("file.sync.start", json!({ "device": "P" })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("local"), "{e}");
    // `replace` is for remote syncs only.
    let e = local
        .err(
            "file.sync.start",
            json!({ "device": "P", "local": dir, "replace": "00000000-0000-4000-8000-000000000000" }),
        )
        .await;
    assert_eq!(e["data"]["code"], "usage", "{e}");

    // A remote connection names the device folder instead.
    let e = c.err("file.sync.start", json!({ "device": "P" })).await;
    assert_eq!(e["data"]["code"], "usage", "{e}");
    assert!(e["message"].as_str().unwrap().contains("remote"), "{e}");
    // A `local: null` is the same as none.
    let s = c
        .ok(
            "file.sync.start",
            json!({ "device": "P", "local": null, "remote": "/sdcard/Download/site" }),
        )
        .await;
    staging_of(&h, &s);
    // Nothing was left behind by the refused calls.
    let staged = std::fs::read_dir(h.paths.transfers_dir().join("sync"))
        .unwrap()
        .count();
    assert_eq!(staged, 1);
    h.stop().await;
}
