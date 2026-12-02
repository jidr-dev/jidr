//! Phase 13a on a real emulator: the lean profile's footprint (D42).
#![cfg(feature = "emulator")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::time::{Duration, Instant};

use common::emulator::{Emu, name, test_image};
use serde_json::json;

/// The lean profile boots the test image (API 35 by default) and stays under
/// 4.5 GB of host memory (5 GB from Android 17); the daemon measures it and
/// keeps the peak.
#[tokio::test(flavor = "multi_thread")]
async fn budget_lean_footprint() {
    let h = Emu::start().await;
    let mut c = h.client().await;
    let lean = name("lean");
    h.create(&mut c, &lean, "agent-lean").await;
    let t = Instant::now();
    c.run_long("device.start", json!({ "device": lean })).await;
    println!("lean first boot: {:.0} s", t.elapsed().as_secs_f32());
    let mut peak = 0;
    for _ in 0..3 {
        h.daemon.state().sample_footprints().await;
        let b = c.ok("host.budget", json!({})).await;
        let mb = b["devices"][0]["measured_mb"].as_u64().unwrap_or(0);
        println!("lean footprint: {mb} MB (budget {b})");
        peak = peak.max(mb);
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
    let d = c.ok("device.stop", json!({ "device": lean })).await;
    println!(
        "lean peak footprint: {peak} MB; stored {}",
        d["footprint_mb"]
    );
    assert!(peak > 0, "the footprint was measured");
    // The daemon's own 30 s sampler may have caught a higher sample.
    let stored = d["footprint_mb"].as_u64().unwrap_or(0);
    assert!(stored >= peak, "stored {stored} < sampled {peak}");
    // Android 17 (API 37) peaked at 4.7–4.9 GB on CI's x86_64 KVM runners,
    // where API 35 stays under 4.5 GB (#123).
    let cap = if test_image().api >= 37 { 5120 } else { 4608 };
    assert!(stored <= cap, "lean device used {stored} MB (> {cap} MB)");
    c.ok("device.delete", json!({ "device": lean })).await;
    h.stop().await;
}
