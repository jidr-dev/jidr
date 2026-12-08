//! `placement::probe` against in-process daemons with their own RAM (D58).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use jidr_client::Client;
use jidr_client::placement::{Want, probe};
use jidr_daemon::testing::TestDaemon;
use jidr_sdk::host::HostMemory;
use serde_json::json;

async fn daemon_with_base(tmp: &tempfile::TempDir, total_mb: u64) -> (TestDaemon, Client) {
    let mem = HostMemory {
        total_mb,
        available_mb: total_mb / 2,
    };
    let d = TestDaemon::start_with_memory(tmp.path(), mem)
        .await
        .unwrap();
    let c = Client::connect(&d.paths.endpoint(), "test").await.unwrap();
    c.call(
        "device.create",
        json!({ "name": "Src", "image": "35", "profile": "agent-lean", "root_mode": "adb" }),
    )
    .await
    .unwrap();
    c.run("device.start", json!({ "device": "Src" }), |_| {})
        .await
        .unwrap();
    c.run(
        "base.create",
        json!({ "from_device": "Src", "name": "Base" }),
        |_| {},
    )
    .await
    .unwrap();
    (d, c)
}

fn pool(base: &str) -> Want {
    Want::Pool {
        base: base.to_owned(),
    }
}

#[tokio::test]
async fn probe_reports_free_room_and_need_then_skips_a_missing_base() {
    let tmp = tempfile::tempdir().unwrap();
    // 16 GB at 75%: a 12288 MB budget; agent-lean is 2048 MB plus 2048 MB.
    let (_d, c) = daemon_with_base(&tmp, 16384).await;

    let found = probe(&c, None, &pool("Base")).await;
    assert_eq!(found.host, None);
    assert_eq!(found.skipped, None, "{found:?}");
    let b = c.call("host.budget", json!({})).await.unwrap();
    let free = b["budget_mb"].as_u64().unwrap() - b["used_mb"].as_u64().unwrap();
    assert_eq!(b["budget_mb"], 12288, "{b}");
    assert_eq!(found.free_mb, Some(free));
    assert_eq!(found.need_mb, Some(4096));

    let missing = probe(&c, Some("mini"), &pool("Nope")).await;
    assert_eq!(missing.host.as_deref(), Some("mini"));
    assert_eq!(missing.skipped.as_deref(), Some("no_base"), "{missing:?}");
    assert_eq!(missing.free_mb, Some(free));
}
