//! Screen streams (D53) on a real emulator: 20 decodable JPEG frames at about
//! 400 px with the device's aspect ratio while Settings scrolls (a still
//! screen sends no new frames), a rotation through adb showing in the frames'
//! `quarter`, a swipe down from the top through the stream pulling the
//! notification shade (seen with `uiautomator dump`, not widgets commands:
//! the emulator harness registers core providers only), and the device
//! stopping closing the stream with `{}`.
#![cfg(feature = "emulator")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::emulator::{Emu, name};
use jidr_client::transport::{Reader, Writer, connect};
use jidr_core::stream::{ClosePayload, FrameType, ScreenFrameHeader, read_frame, write_frame};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;

/// The box the frames are fitted into.
const BOX: u32 = 400;

/// `adb -s <serial> ...` of the SDK the daemon uses.
#[derive(Clone)]
struct Adb {
    adb: PathBuf,
    serial: String,
}

impl Adb {
    fn run(&self, args: &[&str]) -> String {
        let o = Command::new(&self.adb)
            .args(["-s", &self.serial])
            .args(args)
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    }

    fn shell(&self, command: &str) -> String {
        self.run(&["shell", command])
    }

    /// The UI hierarchy as XML; empty when `uiautomator` could not dump (it
    /// fails now and then while the screen is still changing).
    fn dump(&self) -> String {
        const FILE: &str = "/data/local/tmp/jidr_screen_test.xml";
        self.shell(&format!("uiautomator dump {FILE} >/dev/null 2>&1"));
        let xml = self.shell(&format!("cat {FILE}"));
        if xml.contains("<hierarchy") {
            xml
        } else {
            String::new()
        }
    }
}

/// Swipes the screen up and down from another thread until dropped, so it
/// keeps drawing new frames (`streamScreenshot` sends one only when the
/// screen changes).
struct Scroller(Arc<AtomicBool>);

impl Scroller {
    /// Scrolls a `width` x `height` screen.
    fn start(adb: Adb, width: u64, height: u64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let x = width / 2;
        let (top, bottom) = (height * 3 / 10, height * 7 / 10);
        std::thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                adb.shell(&format!("input swipe {x} {bottom} {x} {top} 300"));
                adb.shell(&format!("input swipe {x} {top} {x} {bottom} 300"));
            }
        });
        Self(stop)
    }
}

impl Drop for Scroller {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Puts the screen back to the natural rotation however the test ends.
struct RestoreRotation<'a>(&'a Adb);

impl Drop for RestoreRotation<'_> {
    fn drop(&mut self) {
        self.0.shell("settings put system user_rotation 0");
        self.0.shell("settings put system accelerometer_rotation 0");
    }
}

/// Resource ids that only show while the notification shade or the quick
/// settings are pulled down. They are the names of the SystemUI views from
/// API 30 to 37: `quick_qs_panel`, `qs_frame`, `quick_settings_panel` and
/// `qs_footer` for the quick settings, `notification_stack_scroller` and
/// `notification_panel` for the shade itself (the last two exist on a closed
/// shade too on some releases, so the check compares with a dump taken before
/// the swipe).
const SHADE_IDS: [&str; 6] = [
    "quick_qs_panel",
    "qs_frame",
    "quick_settings_panel",
    "qs_footer",
    "notification_stack_scroller",
    "qs_container",
];

/// The shade ids `dump` shows as nodes of `com.android.systemui`.
fn shade_nodes(dump: &str) -> Vec<&'static str> {
    SHADE_IDS
        .into_iter()
        .filter(|id| dump.contains(&format!("com.android.systemui:id/{id}\"")))
        .collect()
}

/// One screen stream, read the way a client does: every data frame is
/// acknowledged right after it is read.
struct Screen {
    reader: BufReader<Reader>,
    writer: Writer,
}

impl Screen {
    async fn open(endpoint: &jidr_core::Endpoint, device: &str) -> (Self, Value) {
        let (r, writer) = connect(endpoint).await.unwrap();
        let mut s = Self {
            reader: BufReader::new(r),
            writer,
        };
        let hello = s
            .call(
                1,
                "hello",
                json!({ "version": jidr_daemon::VERSION, "client": "test" }),
            )
            .await;
        assert!(hello.get("result").is_some(), "{hello}");
        let open = s
            .call(
                2,
                "stream.open",
                json!({
                    "kind": "screen",
                    "target": "emulator",
                    "device": device,
                    "max_width": BOX,
                    "max_height": BOX,
                }),
            )
            .await;
        let result = open
            .get("result")
            .unwrap_or_else(|| panic!("stream.open failed: {open}"))
            .clone();
        (s, result)
    }

    async fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.writer
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(30), self.reader.read_line(&mut line))
            .await
            .expect("an answer line")
            .unwrap();
        serde_json::from_str(&line).unwrap()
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

    /// The next frame's header and the size its JPEG decodes to, acknowledged;
    /// `None` when none comes within `wait`.
    async fn next(&mut self, wait: Duration) -> Option<(ScreenFrameHeader, (usize, usize))> {
        let frame = tokio::time::timeout(wait, read_frame(&mut self.reader))
            .await
            .ok()?
            .unwrap()
            .expect("the stream ended");
        assert_eq!(
            frame.ty,
            FrameType::Data,
            "{:?}",
            ClosePayload::parse(&frame.payload)
        );
        let (header, jpeg) = ScreenFrameHeader::decode(&frame.payload).unwrap();
        let mut d = JpegDecoder::new(ZCursor::new(jpeg));
        d.decode().expect("a decodable JPEG");
        let size = d.dimensions().unwrap();
        self.input(json!({ "type": "ack", "seq": header.seq }))
            .await;
        Some((header, size))
    }

    /// Reads and acknowledges frames for `ms` milliseconds.
    async fn pump(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            self.next(left).await;
        }
    }

    async fn touch(&mut self, action: &str, x: f64, y: f64) {
        self.input(json!({ "type": "touch", "action": action, "pointer": 0, "x": x, "y": y }))
            .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_screen_stream_follows_rotation_and_a_swipe_pulls_the_shade() {
    let h = Emu::start().await;
    let mut c = h.client().await;
    let dev = name("screen");
    h.create(&mut c, &dev, "small-phone-5").await;
    c.run_long("device.start", json!({ "device": dev })).await;
    let info = c.ok("device.connect_info", json!({ "device": dev })).await;
    let adb = Adb {
        adb: PathBuf::from(info["adb_path"].as_str().unwrap()),
        serial: info["adb_serial"].as_str().unwrap().to_string(),
    };
    adb.shell("settings put system accelerometer_rotation 0");
    adb.shell("settings put system user_rotation 0");
    let _restore = RestoreRotation(&adb);

    let endpoint = h.paths.endpoint();
    let (mut screen, open) = Screen::open(&endpoint, &dev).await;
    let device_ratio = open["width"].as_f64().unwrap() / open["height"].as_f64().unwrap();

    // The first frame comes at once, whatever the screen does; after it a
    // frame comes only when the screen changes, so Settings scrolls while
    // 20 more are counted within 30 s. Each is a JPEG of the device's aspect
    // ratio that fits the box (sides rounded to even numbers).
    let first = screen
        .next(Duration::from_secs(10))
        .await
        .expect("no first frame within 10 s");
    adb.shell("am start -a android.settings.SETTINGS");
    let scroller = Scroller::start(
        adb.clone(),
        open["width"].as_u64().unwrap(),
        open["height"].as_u64().unwrap(),
    );
    let start = Instant::now();
    let mut frames = vec![first];
    while frames.len() < 21 {
        let left = Duration::from_secs(30).saturating_sub(start.elapsed());
        let frame = screen
            .next(left)
            .await
            .unwrap_or_else(|| panic!("only {} frames in 30 s of scrolling", frames.len() - 1));
        frames.push(frame);
    }
    drop(scroller);
    let mut first_quarter = None;
    for (header, size) in frames {
        assert_eq!(size, (header.width.into(), header.height.into()));
        assert!(
            u32::from(header.width) <= BOX && u32::from(header.height) <= BOX,
            "{header:?} is outside {BOX} x {BOX}"
        );
        let ratio = f64::from(header.width) / f64::from(header.height);
        assert!(
            (ratio - device_ratio).abs() < 0.02,
            "frame {ratio} vs device {device_ratio}: {header:?}"
        );
        first_quarter.get_or_insert(header.quarter);
    }
    let first_quarter = first_quarter.unwrap();

    // A rotation through adb shows in a later frame's header.
    adb.shell("settings put system user_rotation 1");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut quarter = first_quarter;
    while quarter == first_quarter && Instant::now() < deadline {
        if let Some((header, _)) = screen.next(Duration::from_secs(2)).await {
            quarter = header.quarter;
        }
    }
    assert_ne!(
        quarter, first_quarter,
        "no frame changed its quarter from {first_quarter} within 20 s of the rotation"
    );
    drop(_restore);
    adb.shell("settings put system user_rotation 0");
    let deadline = Instant::now() + Duration::from_secs(20);
    while quarter != first_quarter && Instant::now() < deadline {
        if let Some((header, _)) = screen.next(Duration::from_secs(2)).await {
            quarter = header.quarter;
        }
    }
    assert_eq!(quarter, first_quarter, "the screen did not turn back");
    let _restore = RestoreRotation(&adb);

    // Swipe down from the top centre through the stream.
    adb.shell("input keyevent KEYCODE_HOME");
    screen.pump(1500).await;
    let before = shade_nodes(&adb.dump());
    screen.touch("down", 0.5, 0.01).await;
    for step in 1..=5 {
        screen.pump(60).await;
        screen
            .touch("move", 0.5, 0.01 + 0.18 * f64::from(step))
            .await;
    }
    screen.pump(60).await;
    screen.touch("up", 0.5, 0.91).await;
    screen.pump(500).await;

    let start = Instant::now();
    let mut after = Vec::new();
    while after.is_empty() && start.elapsed() < Duration::from_secs(10) {
        screen.pump(500).await;
        after = shade_nodes(&adb.dump())
            .into_iter()
            .filter(|id| !before.contains(id))
            .collect();
    }
    adb.shell("cmd statusbar collapse");
    assert!(
        !after.is_empty(),
        "no new com.android.systemui shade node in `uiautomator dump` 10 s after the swipe \
         (before: {before:?})"
    );

    // The device stopping ends the stream with `{}`, not a capture error,
    // though its gRPC stream usually ends with an error status.
    c.ok("device.stop", json!({ "device": dev })).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let close = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let frame = tokio::time::timeout(left, read_frame(&mut screen.reader))
            .await
            .expect("a close frame within 30 s of device.stop")
            .unwrap()
            .expect("a close frame before the end of the stream");
        if frame.ty == FrameType::Close {
            break ClosePayload::parse(&frame.payload).unwrap();
        }
    };
    assert_eq!(
        close,
        ClosePayload::default(),
        "a stopped device closes with {{}}"
    );
    drop(screen);
    c.ok("device.delete", json!({ "device": dev })).await;
    h.stop().await;
}
