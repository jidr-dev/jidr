//! Screen streams of iOS simulators (#140, D53): `stream.open` with `kind:
//! "screen"` and `target: "simulator"`, against a fake `simctl`
//! (`JIDR_SIMCTL`) with one booted and one shut-down simulator, whose
//! `io <udid> screenshot --type=png <path>` writes a real PNG at `<path>`.
//! On macOS frames arrive as JPEG at the fitted size and a missing or
//! shut-down simulator is `not_found`, as for `simulator.screenshot`;
//! elsewhere every open is `sdk`, as the provider's input commands are.
//! There is no fake XCTest runner, so no test sends input (GAPS RA-12).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// `JIDR_SIMCTL` points the daemon at the fake. It is set before the daemon
// or the fake starts any thread, and nextest runs each test in its own
// process.
#![allow(unsafe_code)]

mod common;

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use common::Harness;
use jidr_client::transport::{Reader, Writer, connect};
use jidr_core::stream::{ClosePayload, Frame, FrameType, ScreenFrameHeader, read_frame};
use jidr_simctl::SIMCTL_ENV;
use jidr_testkit::{Call, Reply, install_fake_fn};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;

const BOOTED: &str = "AB23FDD0-7426-4825-836D-D15A7539267D";
const SHUT: &str = "7883BE7C-9443-46AF-A2AB-40AB0A0D6FE4";
/// The booted simulator's screen, in pixels.
const SCREEN: (u32, u32) = (300, 600);

/// A PNG of `width` × `height`, a gradient so it isn't flat.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgb);
        let mut wr = enc.write_header().unwrap();
        let pixels: Vec<u8> = (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [x as u8, y as u8, 128]))
            .collect();
        wr.write_image_data(&pixels).unwrap();
    }
    out
}

/// simctl as Xcode's set with `Probe` booted and `Spare` shut down
/// answers it; every call lands in `calls.log`.
fn answer(dir: &Path, call: &Call, reply: &mut Reply) -> i32 {
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("calls.log"))
        .unwrap();
    writeln!(log, "{}", call.line()).unwrap();
    match (call.arg(0), call.arg(1), call.arg(2)) {
        ("list", "devices", _) => reply.out(format!(
            r#"{{"devices":{{"com.apple.CoreSimulator.SimRuntime.iOS-26-1":[{{"udid":"{BOOTED}","name":"Probe","state":"Booted","isAvailable":true,"deviceTypeIdentifier":"com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro"}},{{"udid":"{SHUT}","name":"Spare","state":"Shutdown","isAvailable":true,"deviceTypeIdentifier":"com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro"}}]}}}}"#
        )),
        ("list", "runtimes", _) => reply.out(r#"{"runtimes":[]}"#),
        ("list", "devicetypes", _) => reply.out(r#"{"devicetypes":[]}"#),
        ("io", udid, "screenshot") if udid == BOOTED && call.arg(3) == "--type=png" => {
            std::fs::write(call.arg(4), png(SCREEN.0, SCREEN.1)).unwrap();
        }
        _ => {
            reply.err(format!("unknown call {}\n", call.line()));
            return 1;
        }
    }
    0
}

/// Points the daemon at a fake simctl in its own folder, then starts the
/// daemon; the folder holds `calls.log`.
async fn start() -> (Harness, tempfile::TempDir) {
    let fakes = tempfile::tempdir().unwrap();
    let exe = fakes
        .path()
        .join(format!("simctl{}", std::env::consts::EXE_SUFFIX));
    // SAFETY: no other thread exists yet; see the file's note.
    unsafe { std::env::set_var(SIMCTL_ENV, &exe) };
    let d = fakes.path().to_path_buf();
    let installed = install_fake_fn(&d.clone(), "simctl", move |call, reply| {
        answer(&d, call, reply)
    })
    .unwrap();
    assert_eq!(installed, exe);
    (Harness::start().await, fakes)
}

fn calls(dir: &tempfile::TempDir) -> String {
    std::fs::read_to_string(dir.path().join("calls.log")).unwrap_or_default()
}

/// A raw connection: JSON lines first, frames after `stream.open`.
struct Raw {
    reader: BufReader<Reader>,
    writer: Writer,
}

impl Raw {
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let req = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        self.writer
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        let mut l = String::new();
        tokio::time::timeout(Duration::from_secs(20), self.reader.read_line(&mut l))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str(&l).unwrap()
    }

    /// Opens the simulator's screen stream with `extra` params; the result.
    async fn open(h: &Harness, device: &str, extra: Value) -> (Self, Value) {
        let (r, w) = connect(&h.paths.endpoint()).await.unwrap();
        let mut c = Self {
            reader: BufReader::new(r),
            writer: w,
        };
        let r = c
            .call(
                "hello",
                json!({ "version": jidr_daemon::VERSION, "client": "test" }),
            )
            .await;
        assert!(r.get("result").is_some(), "{r}");
        let mut params = json!({ "kind": "screen", "target": "simulator", "device": device });
        params
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let r = c.call("stream.open", params).await;
        (c, r)
    }

    /// The next data frame's prefix, and the size its JPEG decodes to.
    async fn screen(&mut self) -> (ScreenFrameHeader, (usize, usize)) {
        let f: Frame = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut self.reader))
            .await
            .expect("a frame")
            .unwrap()
            .expect("a frame, not the end");
        assert_eq!(
            f.ty,
            FrameType::Data,
            "{:?}",
            ClosePayload::parse(&f.payload)
        );
        let (header, jpeg) = ScreenFrameHeader::decode(&f.payload).unwrap();
        let mut d = JpegDecoder::new(ZCursor::new(jpeg));
        d.decode().unwrap();
        (header, d.dimensions().unwrap())
    }
}

/// Off macOS a simulator's screen stream is `sdk`, as `simulator.tap` is.
fn assert_unsupported(r: &Value) {
    assert_eq!(r["error"]["data"]["code"], "sdk", "{r}");
    let message = r["error"]["message"].as_str().unwrap();
    assert!(message.contains("not supported on this platform"), "{r}");
}

#[tokio::test]
async fn screen_simulator_frames_are_jpeg_at_the_fitted_size() {
    let (h, dir) = start().await;
    let (mut c, r) = Raw::open(&h, BOOTED, json!({ "max_width": 100, "fps": 30 })).await;
    if !cfg!(target_os = "macos") {
        assert_unsupported(&r);
        let calls = calls(&dir);
        assert!(calls.is_empty(), "{calls}");
        h.stop().await;
        return;
    }
    let res = &r["result"];
    assert_eq!(res["target"], "simulator", "{r}");
    assert_eq!(res["codec"], "jpeg", "{r}");
    // The screen in pixels, as the first screenshot shows it.
    assert_eq!(
        (res["width"].as_u64(), res["height"].as_u64()),
        (Some(u64::from(SCREEN.0)), Some(u64::from(SCREEN.1)))
    );
    for seq in 1..=2 {
        let (header, size) = c.screen().await;
        assert_eq!(header.seq, seq);
        assert_eq!(header.quarter, 0, "a screenshot is already upright");
        assert_eq!((header.width, header.height), (100, 200));
        assert_eq!(size, (100, 200));
    }
    let calls = calls(&dir);
    assert!(
        calls.matches(&format!("io {BOOTED} screenshot")).count() >= 2,
        "{calls}"
    );
    h.stop().await;
}

#[tokio::test]
async fn screen_simulator_unknown_or_shut_down_simulators_are_not_found() {
    let (h, dir) = start().await;
    for device in ["NOPE", SHUT, "Spare"] {
        let (_, r) = Raw::open(&h, device, json!({})).await;
        if !cfg!(target_os = "macos") {
            assert_unsupported(&r);
            continue;
        }
        assert_eq!(r["error"]["data"]["code"], "not_found", "{device}: {r}");
        if device != "NOPE" {
            // The provider's answer for a simulator that isn't booted.
            assert_eq!(r["error"]["data"]["details"]["udid"], SHUT, "{r}");
            assert_eq!(r["error"]["data"]["details"]["state"], "shutdown", "{r}");
        }
    }
    let calls = calls(&dir);
    assert!(!calls.contains("screenshot"), "{calls}");
    h.stop().await;
}
