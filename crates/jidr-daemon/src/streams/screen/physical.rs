//! Screen streams of USB phones (#140, D53): `target: "physical"`.
//!
//! As D46 has it, the screen is `adb exec-out screencap` in a loop, now run
//! by the daemon: each PNG is decoded, fitted into the stream's box and sent
//! as JPEG like an emulator's frames, always upright (`screencap` already
//! gives the screen as shown, so the quarter is 0). Input goes through the
//! gesture rule to `physical.tap`, `physical.swipe` (a long press too: a
//! swipe from the point to itself), `physical.key` and `physical.text`,
//! called as any client's `physical.*` command.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use jidr_adb::Adb;
use jidr_backend::InputSink;
use jidr_core::JidrResult;
use jidr_core::provider::{CallCtx, CommandProvider, DaemonContext};
use serde_json::{Value, json};
use tokio::sync::watch;

use super::gesture::{Gesture, gesture_sink};
use super::{Frames, Shown, polled};
use crate::state::State;

/// The most frames a second a phone's screen stream sends (GAPS RA-5): one
/// `screencap` every 250 ms at most.
pub(super) const PHONE_FPS_MAX: u32 = 4;
/// How long one `screencap` may take.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

/// A ready phone, resolved once when the stream opens.
pub(super) struct Phone {
    serial: String,
    /// `adb -s <serial>`, with [`CAPTURE_TIMEOUT`].
    adb: Adb,
    /// Between two captures' starts: a second over the stream's fps.
    period: Duration,
    /// The capture made at open to learn the screen's size: the first frame.
    first: Mutex<Option<Vec<u8>>>,
    /// The `physical.*` commands' provider.
    commands: Arc<dyn CommandProvider>,
    daemon: Arc<dyn DaemonContext>,
}

impl Phone {
    /// The ready phone `selector` names, resolved as every `physical.*`
    /// command resolves it (`not_found` when it isn't connected or ready),
    /// and its screen's size as the first capture shows it.
    pub(super) async fn open(
        state: Arc<State>,
        commands: Arc<dyn CommandProvider>,
        selector: &str,
        fps: u32,
    ) -> JidrResult<(Self, (u32, u32))> {
        let serial = crate::physical::ready_serial(state.clone(), selector).await?;
        let adb = Adb::new(state.adb_path()?)
            .device(serial.clone())
            .with_timeout(CAPTURE_TIMEOUT);
        let png = adb.screencap_png().await?;
        let size = polled::size(&png, &serial)?;
        let phone = Self {
            serial,
            adb,
            period: Duration::from_secs(1) / fps.max(1),
            first: Mutex::new(Some(png)),
            commands,
            daemon: state,
        };
        Ok((phone, size))
    }

    /// The capture loop, its frames fitted into `max` (0 × 0: the screen's
    /// size). A failed capture is retried and the stream stays open
    /// ([`polled`]). It stops once the frames are dropped.
    pub(super) fn frames(&self, max: (u32, u32)) -> Frames {
        let first = self.first.lock().unwrap_or_else(|e| e.into_inner()).take();
        let adb = self.adb.clone();
        let capture = move || {
            let adb = adb.clone();
            async move { adb.screencap_png().await }
        };
        polled::frames(self.serial.clone(), capture, first, self.period, max)
    }

    /// The stream's input: gestures become `physical.*` commands, run one
    /// after the other until the stream ends; a command that fails is logged
    /// (its method and error code only: a `physical.text` error quotes the
    /// typed text) and skipped.
    pub(super) fn input(&self, shown: watch::Receiver<Option<Shown>>) -> InputSink {
        let (sink, mut gestures) = gesture_sink(shown);
        let (serial, commands) = (self.serial.clone(), self.commands.clone());
        let ctx = CallCtx::new(self.daemon.clone());
        tokio::spawn(async move {
            let mut dropped = false;
            while let Some(gesture) = gestures.next().await {
                for (method, params) in commands_for(&serial, gesture, &mut dropped) {
                    if let Err(e) = commands.call(&ctx, method, params).await {
                        tracing::debug!(%serial, code = %e.code, "{method} from a screen stream failed");
                    }
                }
            }
        });
        sink
    }
}

/// The `physical.*` commands that do `gesture` on phone `serial`, in order;
/// none when it does nothing there: a key with no Android equivalent, or
/// text with nothing left once the characters `adb input text` can't type
/// are dropped (logged the first time, `dropped`; GAPS RA-11). A newline or
/// a tab in text is `physical.key` `enter` or `tab` between the
/// `physical.text` chunks around it.
fn commands_for(serial: &str, gesture: Gesture, dropped: &mut bool) -> Vec<(&'static str, Value)> {
    let Gesture::Text(text) = gesture else {
        return command(serial, gesture).into_iter().collect();
    };
    let mut out = Vec::new();
    let mut chunk = String::new();
    let mut lost = false;
    let flush = |chunk: &mut String, out: &mut Vec<(&'static str, Value)>| {
        if !chunk.is_empty() {
            let text = std::mem::take(chunk);
            out.push(("physical.text", json!({ "device": serial, "text": text })));
        }
    };
    for c in text.chars() {
        let key = match c {
            '\n' => "enter",
            '\t' => "tab",
            c if c.is_ascii() && !c.is_ascii_control() => {
                chunk.push(c);
                continue;
            }
            _ => {
                lost = true;
                continue;
            }
        };
        flush(&mut chunk, &mut out);
        out.push(("physical.key", json!({ "device": serial, "key": key })));
    }
    flush(&mut chunk, &mut out);
    if lost && !*dropped {
        *dropped = true;
        tracing::info!(
            %serial,
            "a phone's screen stream types printable ASCII, newlines and tabs only (adb input text): other characters are dropped"
        );
    }
    out
}

/// The `physical.*` command that does a gesture other than text on phone
/// `serial`, `None` for a key with no Android equivalent.
fn command(serial: &str, gesture: Gesture) -> Option<(&'static str, Value)> {
    Some(match gesture {
        Gesture::Tap { x, y } => ("physical.tap", json!({ "device": serial, "x": x, "y": y })),
        // A swipe that doesn't move: Android's long press.
        Gesture::LongPress { x, y, duration_ms } => (
            "physical.swipe",
            json!({
                "device": serial,
                "x1": x,
                "y1": y,
                "x2": x,
                "y2": y,
                "duration_ms": duration_ms,
            }),
        ),
        Gesture::Swipe {
            x1,
            y1,
            x2,
            y2,
            duration_ms,
        } => (
            "physical.swipe",
            json!({
                "device": serial,
                "x1": x1,
                "y1": y1,
                "x2": x2,
                "y2": y2,
                "duration_ms": duration_ms,
            }),
        ),
        Gesture::Key(key) => (
            "physical.key",
            json!({ "device": serial, "key": android_key(&key)? }),
        ),
        Gesture::Text(_) => return None,
    })
}

/// The `physical.key` name of a W3C key with an Android equivalent.
fn android_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "Enter" => "enter",
        "Backspace" => "delete",
        "Tab" => "tab",
        "ArrowUp" => "dpad_up",
        "ArrowDown" => "dpad_down",
        "ArrowLeft" => "dpad_left",
        "ArrowRight" => "dpad_right",
        "Escape" => "back",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one command a gesture other than text becomes.
    fn one(gesture: Gesture) -> Option<(&'static str, Value)> {
        let mut dropped = false;
        let mut all = commands_for("S1", gesture, &mut dropped);
        assert!(all.len() <= 1, "{all:?}");
        all.pop()
    }

    #[test]
    fn screen_phone_gestures_become_physical_commands() {
        assert_eq!(
            one(Gesture::Tap { x: 5, y: 6 }),
            Some(("physical.tap", json!({ "device": "S1", "x": 5, "y": 6 })))
        );
        // A long press is a swipe that doesn't move.
        assert_eq!(
            one(Gesture::LongPress {
                x: 5,
                y: 6,
                duration_ms: 800
            }),
            Some((
                "physical.swipe",
                json!({ "device": "S1", "x1": 5, "y1": 6, "x2": 5, "y2": 6, "duration_ms": 800 })
            ))
        );
        let swipe = Gesture::Swipe {
            x1: 1,
            y1: 2,
            x2: 3,
            y2: 4,
            duration_ms: 250,
        };
        assert_eq!(
            one(swipe),
            Some((
                "physical.swipe",
                json!({ "device": "S1", "x1": 1, "y1": 2, "x2": 3, "y2": 4, "duration_ms": 250 })
            ))
        );
        for (w3c, android) in [
            ("Enter", "enter"),
            ("Backspace", "delete"),
            ("Tab", "tab"),
            ("ArrowLeft", "dpad_left"),
            ("Escape", "back"),
        ] {
            assert_eq!(
                one(Gesture::Key(w3c.into())),
                Some(("physical.key", json!({ "device": "S1", "key": android })))
            );
        }
        assert_eq!(one(Gesture::Key("F5".into())), None);
        assert_eq!(one(Gesture::Key("a".into())), None);
    }

    #[test]
    fn screen_phone_text_keeps_printable_ascii() {
        let mut dropped = false;
        let text = |text: &str| ("physical.text", json!({ "device": "S1", "text": text }));
        assert_eq!(
            commands_for("S1", Gesture::Text("hi there".into()), &mut dropped),
            [text("hi there")]
        );
        assert!(!dropped);
        assert_eq!(
            commands_for("S1", Gesture::Text("café".into()), &mut dropped),
            [text("caf")]
        );
        assert!(dropped);
        assert!(commands_for("S1", Gesture::Text("✓\r".into()), &mut dropped).is_empty());
    }

    #[test]
    fn screen_phone_text_types_newlines_and_tabs_as_keys() {
        let mut dropped = false;
        let text = |text: &str| ("physical.text", json!({ "device": "S1", "text": text }));
        let key = |key: &str| ("physical.key", json!({ "device": "S1", "key": key }));
        assert_eq!(
            commands_for("S1", Gesture::Text("user\tpass\n".into()), &mut dropped),
            [text("user"), key("tab"), text("pass"), key("enter")]
        );
        assert_eq!(
            commands_for("S1", Gesture::Text("\n\nok".into()), &mut dropped),
            [key("enter"), key("enter"), text("ok")]
        );
        assert!(!dropped);
    }
}
