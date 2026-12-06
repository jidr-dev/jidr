//! `transfer.*` and the transfers folder (D53, decision 12), on the fake
//! backend.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::{Duration, SystemTime};

use base64::Engine;
use common::{Conn, Harness};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

async fn upload(c: &mut Conn, name: &str, bytes: &[u8]) -> Value {
    c.ok(
        "transfer.upload",
        json!({ "name": name, "size": bytes.len(), "sha256": sha(bytes) }),
    )
    .await
}

fn reason(e: &Value) -> &str {
    e["data"]["details"]["reason"].as_str().unwrap_or("")
}

fn code(e: &Value) -> &str {
    e["data"]["code"].as_str().unwrap_or("")
}

#[tokio::test]
async fn a_chunked_upload_finishes_with_the_right_hash_and_reads_back() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let bytes: Vec<u8> = (0..2500u32).map(|i| (i % 251) as u8).collect();
    let up = upload(&mut c, "app.bin", &bytes).await;
    assert_eq!(up["offset"], 0);
    assert_eq!(up["chunk_size"], 1024 * 1024);
    let id = up["id"].clone();
    let mut at = 0;
    for chunk in bytes.chunks(1000) {
        let r = c
            .ok(
                "transfer.write",
                json!({ "id": id, "offset": at, "data": b64(chunk) }),
            )
            .await;
        at += chunk.len();
        assert_eq!(r["offset"], at);
    }
    let done = c.ok("transfer.finish", json!({ "id": id })).await;
    assert_eq!(done["path"], up["path"]);
    assert_eq!(done["size"], 2500);
    let path = done["path"].as_str().unwrap();
    assert!(path.starts_with(h.paths.transfers_dir().to_str().unwrap()));
    assert_eq!(std::fs::read(path).unwrap(), bytes);

    let list = c.ok("transfer.list", json!({})).await;
    assert_eq!(list["files"][0]["path"], path);
    assert_eq!(list["files"][0]["sha256"], sha(&bytes));
    assert_eq!(list["uploads"], json!([]));

    // read in two parts: `len` is clamped, `eof` says when it ends.
    let r = c
        .ok(
            "transfer.read",
            json!({ "path": path, "offset": 0, "len": 2000 }),
        )
        .await;
    assert_eq!(r["eof"], false);
    let r2 = c
        .ok("transfer.read", json!({ "path": path, "offset": 2000 }))
        .await;
    assert_eq!(r2["eof"], true);
    let mut got = base64::engine::general_purpose::STANDARD
        .decode(r["data"].as_str().unwrap())
        .unwrap();
    got.extend(
        base64::engine::general_purpose::STANDARD
            .decode(r2["data"].as_str().unwrap())
            .unwrap(),
    );
    assert_eq!(got, bytes);
    h.stop().await;
}

#[tokio::test]
async fn a_wrong_hash_is_refused_and_leaves_nothing() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let up = c
        .ok(
            "transfer.upload",
            json!({ "name": "a.bin", "size": 3, "sha256": sha(b"abc") }),
        )
        .await;
    c.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 0, "data": b64(b"xyz") }),
    )
    .await;
    let e = c.err("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(code(&e), "usage", "{e}");
    assert_eq!(reason(&e), "hash_mismatch", "{e}");
    let list = c.ok("transfer.list", json!({})).await;
    assert_eq!(list["files"], json!([]));
    assert_eq!(list["uploads"], json!([]));
    h.stop().await;
}

#[tokio::test]
async fn an_interrupted_upload_resumes_from_its_offset() {
    let h = Harness::start().await;
    let bytes = b"0123456789abcdef".to_vec();
    let mut first = h.client().await;
    let up = upload(&mut first, "r.bin", &bytes).await;
    first
        .ok(
            "transfer.write",
            json!({ "id": up["id"], "offset": 0, "data": b64(&bytes[..6]) }),
        )
        .await;
    drop(first);

    let mut c = h.client().await;
    let up = upload(&mut c, "r.bin", &bytes).await;
    assert_eq!(up["offset"], 6);
    // A chunk at the wrong offset names the right one.
    let e = c
        .err(
            "transfer.write",
            json!({ "id": up["id"], "offset": 0, "data": b64(&bytes[..6]) }),
        )
        .await;
    assert_eq!(reason(&e), "offset_mismatch", "{e}");
    assert_eq!(e["data"]["details"]["offset"], 6);
    c.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 6, "data": b64(&bytes[6..]) }),
    )
    .await;
    let done = c.ok("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(
        std::fs::read(done["path"].as_str().unwrap()).unwrap(),
        bytes
    );
    h.stop().await;
}

#[tokio::test]
async fn a_known_hash_answers_offset_equal_to_size() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let bytes = b"known content";
    let up = upload(&mut c, "k.txt", bytes).await;
    c.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 0, "data": b64(bytes) }),
    )
    .await;
    c.ok("transfer.finish", json!({ "id": up["id"] })).await;

    let again = upload(&mut c, "k.txt", bytes).await;
    assert_eq!(again["offset"], bytes.len());
    let done = c.ok("transfer.finish", json!({ "id": again["id"] })).await;
    assert_eq!(done["path"], up["path"]);

    // Under another name the content is reused, not uploaded again.
    let other = upload(&mut c, "other.txt", bytes).await;
    assert_eq!(other["offset"], bytes.len());
    let done = c.ok("transfer.finish", json!({ "id": other["id"] })).await;
    assert_eq!(
        std::fs::read(done["path"].as_str().unwrap()).unwrap(),
        bytes
    );
    h.stop().await;
}

#[tokio::test]
async fn read_and_delete_refuse_paths_outside_the_folder() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let bytes = b"inside";
    let up = upload(&mut c, "in.txt", bytes).await;
    c.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 0, "data": b64(bytes) }),
    )
    .await;
    let done = c.ok("transfer.finish", json!({ "id": up["id"] })).await;
    let inside = done["path"].as_str().unwrap().to_string();

    let outside = h.tmp.path().join("secret.txt");
    std::fs::write(&outside, "secret").unwrap();
    let dir = h.paths.transfers_dir();
    let dotdot = format!("{}/../secret.txt", dir.display());
    let sibling = format!("{}-evil/secret.txt", dir.display());
    for method in ["transfer.read", "transfer.delete"] {
        for path in [
            outside.to_str().unwrap(),
            "/etc/hosts",
            "relative/file.txt",
            "",
            dotdot.as_str(),
            sibling.as_str(),
        ] {
            let e = c.err(method, json!({ "path": path })).await;
            assert_eq!(code(&e), "usage", "{method} {path}: {e}");
        }
    }
    assert!(outside.exists());
    assert!(std::path::Path::new(&inside).exists());

    // The folder itself can't be deleted.
    let e = c
        .err("transfer.delete", json!({ "path": dir.to_str().unwrap() }))
        .await;
    assert_eq!(code(&e), "usage", "{e}");

    // A file of the folder can, and its empty folder goes with it.
    c.ok("transfer.delete", json!({ "path": inside })).await;
    assert!(!std::path::Path::new(&inside).exists());
    assert!(!std::path::Path::new(&inside).parent().unwrap().exists());
    h.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_out_of_the_folder_is_refused() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let outside = h.tmp.path().join("secret.txt");
    std::fs::write(&outside, "secret").unwrap();
    let dir = h.paths.transfers_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let link = dir.join("link");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let dirlink = dir.join("dirlink");
    std::os::unix::fs::symlink(h.tmp.path(), &dirlink).unwrap();
    for path in [link, dirlink.join("secret.txt")] {
        for method in ["transfer.read", "transfer.delete"] {
            let e = c.err(method, json!({ "path": path })).await;
            assert_eq!(code(&e), "usage", "{method} {}: {e}", path.display());
        }
    }
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "secret");
    h.stop().await;
}

#[tokio::test]
async fn names_and_hashes_that_could_escape_are_usage_errors() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    for name in [
        "", ".", "..", "a/b", "../x", "a\\b", "a\nb", "C:x", "a:b", "x:stream", "a*b", "a?b",
    ] {
        let e = c
            .err(
                "transfer.upload",
                json!({ "name": name, "size": 1, "sha256": sha(b"x") }),
            )
            .await;
        assert_eq!(code(&e), "usage", "{name:?}: {e}");
    }
    for bad in ["", "abc", "../../etc", &"g".repeat(64)] {
        let e = c
            .err(
                "transfer.upload",
                json!({ "name": "x", "size": 1, "sha256": bad }),
            )
            .await;
        assert_eq!(code(&e), "usage", "{bad:?}: {e}");
    }
    h.stop().await;
}

#[tokio::test]
async fn an_upload_past_transfers_max_mb_is_refused() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    c.ok("settings.set", json!({ "transfers_max_mb": 1 })).await;
    let big = vec![7u8; 1024 * 1024 + 1];
    let e = c
        .err(
            "transfer.upload",
            json!({ "name": "big", "size": big.len(), "sha256": sha(&big) }),
        )
        .await;
    assert_eq!(code(&e), "usage", "{e}");
    assert_eq!(reason(&e), "transfers_full", "{e}");

    // Under the cap alone, but a lying client can't grow past what is left.
    let half = vec![1u8; 700 * 1024];
    let a = upload(&mut c, "a", &half).await;
    c.ok(
        "transfer.write",
        json!({ "id": a["id"], "offset": 0, "data": b64(&half) }),
    )
    .await;
    let other = vec![2u8; 700 * 1024];
    let e = c
        .err(
            "transfer.upload",
            json!({ "name": "b", "size": other.len(), "sha256": sha(&other) }),
        )
        .await;
    assert_eq!(reason(&e), "transfers_full", "{e}");
    h.stop().await;
}

#[tokio::test]
async fn a_fifth_open_upload_on_one_connection_is_refused() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    for i in 0..4 {
        upload(&mut c, "f", format!("content {i}").as_bytes()).await;
    }
    let e = c
        .err(
            "transfer.upload",
            json!({ "name": "f", "size": 9, "sha256": sha(b"content 4") }),
        )
        .await;
    assert_eq!(code(&e), "usage", "{e}");
    assert_eq!(reason(&e), "too_many_uploads", "{e}");
    // Resuming one of the four isn't a fifth.
    let again = upload(&mut c, "f", b"content 0").await;
    assert_eq!(again["offset"], 0);
    // Another connection has its own four.
    let mut d = h.client().await;
    upload(&mut d, "f", b"content 4").await;
    h.stop().await;
}

#[tokio::test]
async fn the_expiry_pass_removes_every_file_older_than_a_day() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let old = b"an old output";
    let up = upload(&mut c, "old.bin", old).await;
    c.ok(
        "transfer.write",
        json!({ "id": up["id"], "offset": 0, "data": b64(old) }),
    )
    .await;
    let done = c.ok("transfer.finish", json!({ "id": up["id"] })).await;
    let fresh = b"a fresh one";
    let kept = upload(&mut c, "fresh.bin", fresh).await;
    c.ok(
        "transfer.write",
        json!({ "id": kept["id"], "offset": 0, "data": b64(fresh) }),
    )
    .await;
    let kept = c.ok("transfer.finish", json!({ "id": kept["id"] })).await;
    // An unfinished upload goes too.
    let half = upload(&mut c, "half.bin", b"half of it").await;
    c.ok(
        "transfer.write",
        json!({ "id": half["id"], "offset": 0, "data": b64(b"half") }),
    )
    .await;

    let two_days = SystemTime::now() - Duration::from_secs(2 * 24 * 3600);
    let dir = h.paths.transfers_dir();
    let age = |p: &std::path::Path| {
        std::fs::OpenOptions::new()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(two_days)
            .unwrap();
    };
    age(std::path::Path::new(done["path"].as_str().unwrap()));
    age(&dir.join(format!("{}.part", sha(b"half of it"))));

    let removed = jidr_daemon::transfers::expire(&dir, SystemTime::now());
    assert_eq!(removed, 2);
    assert!(!std::path::Path::new(done["path"].as_str().unwrap()).exists());
    assert!(std::path::Path::new(kept["path"].as_str().unwrap()).exists());
    let list = c.ok("transfer.list", json!({})).await;
    assert_eq!(list["files"].as_array().unwrap().len(), 1);
    assert_eq!(list["uploads"], json!([]));
    // The folder an expired file sat in is gone with it.
    assert!(
        !std::path::Path::new(done["path"].as_str().unwrap())
            .parent()
            .unwrap()
            .exists()
    );
    // Its upload id is gone too: the client starts again.
    let e = c
        .err(
            "transfer.write",
            json!({ "id": half["id"], "offset": 4, "data": b64(b" of it") }),
        )
        .await;
    assert_eq!(code(&e), "not_found", "{e}");
    h.stop().await;
}

#[tokio::test]
async fn bad_chunks_are_usage_errors() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let up = upload(&mut c, "c", b"abcd").await;
    let e = c
        .err(
            "transfer.write",
            json!({ "id": up["id"], "offset": 0, "data": "not base64!" }),
        )
        .await;
    assert_eq!(code(&e), "usage", "{e}");
    let e = c
        .err(
            "transfer.write",
            json!({ "id": up["id"], "offset": 0, "data": b64(b"abcde") }),
        )
        .await;
    assert_eq!(reason(&e), "past_size", "{e}");
    let e = c.err("transfer.finish", json!({ "id": up["id"] })).await;
    assert_eq!(reason(&e), "incomplete", "{e}");
    let e = c
        .err(
            "transfer.write",
            json!({ "id": "00000000-0000-0000-0000-000000000000", "offset": 0, "data": "" }),
        )
        .await;
    assert_eq!(code(&e), "not_found", "{e}");
    h.stop().await;
}

#[tokio::test]
async fn a_planted_file_under_the_hash_folder_is_not_taken_for_the_content() {
    let h = Harness::start().await;
    let mut c = h.client().await;
    let bytes = b"the real bytes";
    let planted = h.paths.transfers_dir().join(sha(bytes));
    std::fs::create_dir_all(&planted).unwrap();
    std::fs::write(planted.join("x.apk"), b"xxxxxxxxxxxxxx").unwrap();
    for name in ["x.apk", "y.apk"] {
        let up = upload(&mut c, name, bytes).await;
        assert_eq!(up["offset"], 0, "{up}");
    }
    h.stop().await;
}

#[tokio::test]
async fn the_same_content_under_two_names_gets_two_ids_and_both_paths() {
    let h = Harness::start().await;
    let mut a = h.client().await;
    let mut b = h.client().await;
    let bytes = b"shared content";
    let up_a = upload(&mut a, "a.bin", bytes).await;
    let up_b = upload(&mut b, "b.bin", bytes).await;
    assert_ne!(up_a["id"], up_b["id"]);
    assert_ne!(up_a["path"], up_b["path"]);
    a.ok(
        "transfer.write",
        json!({ "id": up_a["id"], "offset": 0, "data": b64(bytes) }),
    )
    .await;
    let done = a.ok("transfer.finish", json!({ "id": up_a["id"] })).await;
    assert_eq!(
        std::fs::read(done["path"].as_str().unwrap()).unwrap(),
        bytes
    );
    // The second caller asks again: the content is known now, under a's name.
    let again = upload(&mut b, "b.bin", bytes).await;
    assert_eq!(again["offset"], bytes.len());
    let done = b.ok("transfer.finish", json!({ "id": again["id"] })).await;
    assert_eq!(done["path"], up_b["path"]);
    assert_eq!(
        std::fs::read(done["path"].as_str().unwrap()).unwrap(),
        bytes
    );
    h.stop().await;
}
