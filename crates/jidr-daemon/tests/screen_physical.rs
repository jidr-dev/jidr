//! Screen streams of USB phones (#140, D53): `stream.open` with `kind:
//! "screen"` and `target: "physical"`, against a fake `adb` whose
//! `screencap` is a real PNG of the size in `screen.txt`. Frames arrive as
//! JPEG at the fitted size; taps, swipes, keys and text reach adb as
//! `input …`; touches follow the screen when it rotates.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use common::Harness;
use jidr_client::transport::{Reader, Writer, connect};
use jidr_core::stream::{
    ClosePayload, Frame, FrameType, ScreenFrameHeader, read_frame, write_frame,
};
use jidr_testkit::{Call, Reply, install_fake_fn};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;

const PHONE: &str = "R5CT1234ABC";
const PHONES: &str = "List of devices attached\n\
R5CT1234ABC            device usb:1-1 product:shiba model:Pixel_8 device:shiba transport_id:3\n\
0A1B2C3D               unauthorized usb:2-1 transport_id:4\n\n";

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

/// adb as one ready phone answers it; every call lands in `calls.log`.
fn answer(dir: &Path, call: &Call, reply: &mut Reply) -> i32 {
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("calls.log"))
        .unwrap();
    writeln!(log, "{}", call.line()).unwrap();
    match call.arg(0) {
        "devices" => reply.out(PHONES),
        "track-devices" => {
            let body = PHONES
                .lines()
                .skip(1)
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>();
            let payload = format!("{}\n", body.join("\n"));
            reply.out(format!("{:04x}{payload}", payload.len()));
            reply.wait(Duration::from_secs(30));
        }
        "exec-out" if call.arg(1) == "screencap" => {
            let size = std::fs::read_to_string(dir.join("screen.txt")).unwrap();
            let (w, h) = size.trim().split_once('x').unwrap();
            reply.out(png(w.parse().unwrap(), h.parse().unwrap()));
        }
        "shell" => match call.arg(1) {
            "getprop" => reply.out(
                "[ro.product.model]: [Pixel 8]\n[ro.product.manufacturer]: [Google]\n\
                 [ro.build.version.sdk]: [34]\n",
            ),
            "dumpsys battery" => reply.out("  level: 87\n  scale: 100\n"),
            _ => {}
        },
        other => {
            reply.err(format!("unknown command {other}\n"));
            return 1;
        }
    }
    0
}

/// Installs the fake adb with the phone's screen `width` × `height`.
fn fake_adb(h: &Harness, width: u32, height: u32) -> PathBuf {
    let dir = h.tmp.path().join("studio/platform-tools");
    set_screen(&dir, width, height);
    let d = dir.clone();
    install_fake_fn(&dir, "adb", move |call, reply| answer(&d, call, reply)).unwrap();
    dir
}

fn set_screen(dir: &Path, width: u32, height: u32) {
    std::fs::write(dir.join("screen.txt"), format!("{width}x{height}")).unwrap();
}

/// Waits until adb has been called with `line` (the end of a call's line).
async fn called(dir: &Path, line: &str) {
    for _ in 0..200 {
        let calls = std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default();
        if calls.lines().any(|l| l.ends_with(line)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "adb never ran {line:?}:\n{}",
        std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default()
    );
}

/// A raw connection: JSON lines first, frames after `stream.open`.
struct Raw {
    reader: BufReader<Reader>,
    writer: Writer,
}

impl Raw {
    async fn hello(h: &Harness) -> Self {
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
        c
    }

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

    /// Opens the phone's screen stream with `extra` params; the result.
    async fn open(h: &Harness, device: &str, extra: Value) -> (Self, Value) {
        let mut c = Self::hello(h).await;
        let mut params = json!({ "kind": "screen", "target": "physical", "device": device });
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

    async fn input(&mut self, event: Value) {
        write_frame(
            &mut self.writer,
            FrameType::Input,
            event.to_string().as_bytes(),
        )
        .await
        .unwrap();
    }

    async fn touch(&mut self, action: &str, x: f32, y: f32) {
        self.input(json!({ "type": "touch", "action": action, "pointer": 0, "x": x, "y": y }))
            .await;
    }
}

#[tokio::test]
async fn screen_physical_frames_are_jpeg_at_the_fitted_size() {
    let h = Harness::start().await;
    fake_adb(&h, 200, 400);
    let (mut c, r) = Raw::open(&h, PHONE, json!({ "max_width": 100, "fps": 30 })).await;
    let res = &r["result"];
    assert_eq!(res["target"], "physical", "{r}");
    assert_eq!(res["codec"], "jpeg", "{r}");
    // The phone's screen as its first capture shows it.
    assert_eq!(
        (res["width"].as_u64(), res["height"].as_u64()),
        (Some(200), Some(400))
    );
    for seq in 1..=2 {
        let (header, size) = c.screen().await;
        assert_eq!(header.seq, seq);
        assert_eq!(header.quarter, 0, "screencap is already upright");
        assert_eq!((header.width, header.height), (100, 200));
        assert_eq!(size, (100, 200));
    }
    h.stop().await;
}

#[tokio::test]
async fn screen_physical_taps_swipes_keys_and_text_reach_adb() {
    let h = Harness::start().await;
    let dir = fake_adb(&h, 200, 400);
    let (mut c, r) = Raw::open(&h, "Pixel 8", json!({ "max_width": 100 })).await;
    assert!(r.get("result").is_some(), "{r}");
    c.screen().await;
    // A press and release in place: a tap, in the phone's pixels.
    c.touch("down", 0.25, 0.5).await;
    c.touch("up", 0.25, 0.5).await;
    called(&dir, "shell input tap 50 200").await;
    // Past the slop: a swipe from where it went down to where it was lifted.
    c.touch("down", 0.1, 0.1).await;
    c.touch("move", 0.5, 0.5).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    c.touch("up", 0.9, 0.9).await;
    let calls = async {
        for _ in 0..200 {
            let log = std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default();
            if let Some(line) = log.lines().find(|l| l.contains("shell input swipe ")) {
                return line.to_string();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no swipe reached adb");
    };
    let swipe = calls.await;
    let args: Vec<u32> = swipe
        .split("input swipe ")
        .nth(1)
        .unwrap()
        .split(' ')
        .map(|n| n.parse().unwrap())
        .collect();
    assert_eq!(args[..4], [20, 40, 180, 360], "{swipe}");
    assert!((50..=10_000).contains(&args[4]), "{swipe}");
    // Keys with an Android equivalent, Escape as back; others do nothing.
    c.input(json!({ "type": "key", "key": "F5", "action": "press" }))
        .await;
    c.input(json!({ "type": "key", "key": "Escape", "action": "down" }))
        .await;
    c.input(json!({ "type": "key", "key": "Escape", "action": "up" }))
        .await;
    called(&dir, "shell input keyevent 4").await;
    // Text: printable ASCII only.
    c.input(json!({ "type": "text", "text": "hé!" })).await;
    called(&dir, "shell input text 'h!'").await;
    let log = std::fs::read_to_string(dir.join("calls.log")).unwrap();
    assert_eq!(log.matches("input keyevent").count(), 1, "{log}");
    h.stop().await;
}

#[tokio::test]
async fn screen_physical_touches_follow_the_screen_when_it_rotates() {
    let h = Harness::start().await;
    let dir = fake_adb(&h, 200, 400);
    let (mut c, r) = Raw::open(&h, PHONE, json!({ "max_width": 100 })).await;
    assert!(r.get("result").is_some(), "{r}");
    let (first, size) = c.screen().await;
    assert_eq!(size, (100, 200));
    // The phone turns: screencap is landscape now.
    set_screen(&dir, 400, 200);
    let mut seq = first.seq;
    loop {
        write_frame(
            &mut c.writer,
            FrameType::Input,
            json!({ "type": "ack", "seq": seq }).to_string().as_bytes(),
        )
        .await
        .unwrap();
        let (header, size) = c.screen().await;
        seq = header.seq;
        if size == (100, 50) {
            break;
        }
        assert!(seq < 20, "the frames never turned");
    }
    // The middle of the landscape frame is the middle of a 400 x 200 screen.
    c.touch("down", 0.5, 0.5).await;
    c.touch("up", 0.5, 0.5).await;
    called(&dir, "shell input tap 200 100").await;
    h.stop().await;
}

#[tokio::test]
async fn screen_physical_unknown_or_unready_phones_are_not_found() {
    let h = Harness::start().await;
    let dir = fake_adb(&h, 200, 400);
    for device in ["NOPE", "0A1B2C3D"] {
        let (_, r) = Raw::open(&h, device, json!({})).await;
        assert_eq!(r["error"]["data"]["code"], "not_found", "{device}: {r}");
    }
    let calls = std::fs::read_to_string(dir.join("calls.log")).unwrap_or_default();
    assert!(!calls.contains("screencap"), "{calls}");
    h.stop().await;
}
