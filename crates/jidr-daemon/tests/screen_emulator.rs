//! Screen streams (D53) on a real emulator: 20 decodable JPEG frames at about
//! 400 px with the device's aspect ratio while Settings scrolls (a still
//! screen sends no new frames), the emulator turned through gRPC (as
//! `sensor.rotate` does) showing in the frames' `quarter`, a swipe down from the top through the stream pulling the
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
use jidr_core::stream::{
    ClosePayload, Frame, FrameType, ScreenFrameHeader, read_frame, write_frame,
};
use jidr_proto::Controller;
use jidr_proto::control as pb;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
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

/// Turns the emulator itself the way `sensor.rotate` does: gRPC
/// `setPhysicalModel` on the rotation, `degrees` counter-clockwise about z.
/// The frames' `quarter` follows this, not the guest's own rotation setting.
async fn rotate(grpc: &mut Controller, degrees: f32) -> Result<(), String> {
    grpc.set_physical_model(pb::PhysicalModelValue {
        target: pb::physical_model_value::PhysicalType::Rotation as i32,
        value: Some(pb::ParameterValue {
            data: vec![0.0, 0.0, degrees],
        }),
        ..Default::default()
    })
    .await
    .map(|_| ())
    .map_err(|s| format!("setPhysicalModel {degrees}°: {s}"))
}

/// Turns the emulator back upright however the test ends (best effort).
struct RestoreRotation(Controller);

impl Drop for RestoreRotation {
    fn drop(&mut self) {
        let mut grpc = self.0.clone();
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(5), rotate(&mut grpc, 0.0)).await;
            });
        });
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
/// acknowledged right after it is read. A task reads the frames into a
/// channel, so a wait that times out never drops half a frame
/// (`read_frame` is not cancel-safe).
struct Screen {
    frames: mpsc::UnboundedReceiver<std::io::Result<Option<Frame>>>,
    writer: Writer,
}

/// One request on a connection that has not opened a stream yet, and its answer.
async fn call(
    reader: &mut BufReader<Reader>,
    writer: &mut Writer,
    id: u64,
    method: &str,
    params: Value,
) -> Value {
    let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    writer
        .write_all(format!("{req}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(30), reader.read_line(&mut line))
        .await
        .expect("an answer line")
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

impl Screen {
    async fn open(endpoint: &jidr_core::Endpoint, device: &str) -> (Self, Value) {
        let (r, mut writer) = connect(endpoint).await.unwrap();
        let mut reader = BufReader::new(r);
        let hello = call(
            &mut reader,
            &mut writer,
            1,
            "hello",
            json!({ "version": jidr_daemon::VERSION, "client": "test" }),
        )
        .await;
        assert!(hello.get("result").is_some(), "{hello}");
        let open = call(
            &mut reader,
            &mut writer,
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
        // The reader keeps whatever it buffered past the answer line.
        let (tx, frames) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let frame = read_frame(&mut reader).await;
                let more = matches!(frame, Ok(Some(_)));
                if tx.send(frame).is_err() || !more {
                    break;
                }
            }
        });
        (Self { frames, writer }, result)
    }

    /// The next frame of any type, not acknowledged; `None` when none comes
    /// within `wait`.
    async fn frame(&mut self, wait: Duration) -> Option<Frame> {
        let frame = tokio::time::timeout(wait, self.frames.recv())
            .await
            .ok()?
            .expect("the frame reader stopped");
        Some(frame.unwrap().expect("the stream ended"))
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
        let frame = self.frame(wait).await?;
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

    /// Reads and acknowledges frames until one is turned `quarter`, for at
    /// most `wait`; the last frame's quarter, `None` when none came.
    async fn wait_quarter(&mut self, quarter: u8, wait: Duration) -> Option<u8> {
        let end = Instant::now() + wait;
        let mut seen = None;
        while seen != Some(quarter) {
            let Some(left) = end.checked_duration_since(Instant::now()) else {
                break;
            };
            if let Some((header, _)) = self.next(left).await {
                seen = Some(header.quarter);
            }
        }
        seen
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
    // The guest stays portrait whichever way the emulator is turned, so the
    // scroller's swipes stay on the screen.
    adb.shell("settings put system accelerometer_rotation 0");
    adb.shell("settings put system user_rotation 0");
    let (mut grpc, _) = jidr_backend::grpc::connect_port(
        u16::try_from(info["grpc_port"].as_u64().unwrap()).unwrap(),
        info["grpc_token"].as_str().unwrap(),
    )
    .await
    .unwrap();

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
    }

    // The emulator turned 90° counter-clockwise shows as quarter 1 in a later
    // frame's header (Settings scrolls on, so frames keep coming), and turned
    // back as quarter 0.
    let restore = RestoreRotation(grpc.clone());
    let scroller = Scroller::start(
        adb.clone(),
        open["width"].as_u64().unwrap(),
        open["height"].as_u64().unwrap(),
    );
    rotate(&mut grpc, 90.0).await.unwrap();
    let seen = screen.wait_quarter(1, Duration::from_secs(20)).await;
    assert_eq!(
        seen,
        Some(1),
        "no frame turned a quarter counter-clockwise within 20 s of turning the emulator 90°"
    );
    rotate(&mut grpc, 0.0).await.unwrap();
    let seen = screen.wait_quarter(0, Duration::from_secs(20)).await;
    assert_eq!(
        seen,
        Some(0),
        "no frame turned back upright within 20 s of turning the emulator back"
    );
    drop(scroller);
    drop(restore);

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
        let frame = screen
            .frame(left)
            .await
            .expect("a close frame within 30 s of device.stop");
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
