#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Slimming against a fake `simctl` that keeps launchd's overrides as files.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use jidr_simctl::{Simctl, slim};

const UDID: &str = "AB23FDD0-7426-4825-836D-D15A7539267D";

/// `spawn <udid> launchctl disable|enable system/<label>` and `print-disabled
/// system`. `com.apple.flaky` fails once, and the first `print-disabled`
/// answers launchd_sim's "tearing down" error, as right after a reboot.
fn fake(dir: &Path) -> Simctl {
    let script = dir.join("simctl");
    std::fs::create_dir_all(dir.join("off")).unwrap();
    std::fs::write(
        &script,
        r#"#!/bin/sh
d="$(dirname "$0")"
echo "$*" >> "$d/calls"
[ "$1" = spawn ] && [ "$3" = launchctl ] || exit 64
case "$4" in
  disable|enable)
    label="${5#system/}"
    if [ "$label" = com.apple.flaky ] && [ ! -e "$d/flaked" ]; then
      touch "$d/flaked"; echo "launchctl failed (code=124)" >&2; exit 1
    fi
    if [ "$4" = disable ]; then touch "$d/off/$label"; else rm -f "$d/off/$label"; fi
    echo "Warning: Please switch to user/foreground/$label service identifier (rdar://78126471)" >&2
    ;;
  print-disabled)
    if [ ! -e "$d/settled" ]; then
      touch "$d/settled"
      echo "An error was encountered processing the command (domain=com.apple.CoreSimulator.LaunchdSimError, code=124): Domain is tearing down" >&2
      exit 124
    fi
    printf '\n\tdisabled services = {\n'
    for f in "$d"/off/*; do [ -e "$f" ] && printf '\t\t"%s" => disabled\n' "$(basename "$f")"; done
    printf '\t\t"com.apple.tipsd" => enabled\n\t}\n'
    ;;
  *) exit 64 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    Simctl::new(script)
}

#[tokio::test]
async fn slims_reads_back_and_unslims() {
    let dir = tempfile::tempdir().unwrap();
    let simctl = fake(dir.path());

    let before = simctl.disabled_services(UDID).await.unwrap();
    assert!(before.is_empty(), "settles, then reads: {before:?}");

    let (off, on) = slim::changes(&before, true);
    let mut off = off;
    off.push("com.apple.flaky");
    let seen = AtomicUsize::new(0);
    simctl
        .set_services(UDID, &off, &on, &|done, total| {
            assert_eq!(total, off.len());
            seen.store(done, Ordering::SeqCst);
        })
        .await
        .unwrap();
    assert_eq!(
        seen.load(Ordering::SeqCst),
        off.len(),
        "the flaky one retried"
    );

    let after = simctl.disabled_services(UDID).await.unwrap();
    assert!(slim::is_slim(&after));
    assert!(!after.contains("com.apple.assetsd"), "kept for add_media");

    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(calls.contains(&format!(
        "spawn {UDID} launchctl disable system/com.apple.searchd"
    )));
    assert!(calls.contains(&format!("spawn {UDID} launchctl print-disabled system")));

    let (off, on) = slim::changes(&after, false);
    assert!(off.is_empty());
    simctl
        .set_services(UDID, &off, &on, &|_, _| {})
        .await
        .unwrap();
    let stock = simctl.disabled_services(UDID).await.unwrap();
    assert_eq!(
        stock.into_iter().collect::<Vec<_>>(),
        ["com.apple.flaky"],
        "unmanaged labels are left alone"
    );
}

#[tokio::test]
async fn a_change_that_keeps_failing_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("simctl");
    std::fs::write(&script, "#!/bin/sh\necho 'Invalid device: x' >&2\nexit 2\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let simctl = Simctl::new(script);
    let e = simctl
        .set_services(UDID, &["com.apple.searchd"], &[], &|_, _| {})
        .await
        .unwrap_err();
    assert!(e.message.contains("1 of 1 launchctl changes failed"), "{e}");
    let e = simctl.disabled_services(UDID).await.unwrap_err();
    assert_eq!(e.code, jidr_core::ErrorCode::NotFound, "not retried: {e}");
}
