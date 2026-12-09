//! Screen streams of USB phones (#140, D53): `target: "physical"`.
//!
//! As D46 has it, the screen is `adb exec-out screencap` in a loop, now run
//! by the daemon: each PNG is decoded, fitted into the stream's box and sent
//! as JPEG like an emulator's frames, always upright (`screencap` already
//! gives the screen as shown, so the quarter is 0). Input goes through the
//! gesture rule to `physical.tap`, `physical.swipe`, `physical.key` and
//! `physical.text`, called as any client's `physical.*` command.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use jidr_adb::Adb;
use jidr_backend::{InputSink, RawFrame};
use jidr_core::provider::{CallCtx, CommandProvider, DaemonContext};
use jidr_core::shot;
use jidr_core::{JidrError, JidrResult};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_stream::wrappers::ReceiverStream;

use super::gesture::{Gesture, gesture_sink};
use super::{Captured, Frames, Shown};
use crate::state::State;

/// The most frames a second a phone's screen stream sends (GAPS RA-5): one
/// `screencap` every 250 ms at most.
pub(super) const PHONE_FPS_MAX: u32 = 4;
/// How long one `screencap` may take.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the loop waits after a failed capture before the next one.
const RETRY: Duration = Duration::from_secs(2);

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
        let size = shot::png_size(&png)
            .filter(|(w, h)| *w > 0 && *h > 0)
            .ok_or_else(|| JidrError::unexpected(format!("{serial}'s screencap has no size")))?;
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
    /// size). A failed capture waits [`RETRY`] and the loop goes on: the
    /// stream stays open. It stops once the frames are dropped.
    pub(super) fn frames(&self, max: (u32, u32)) -> Frames {
        let (tx, rx) = mpsc::channel(1);
        let mut first = self.first.lock().unwrap_or_else(|e| e.into_inner()).take();
        let (adb, period, serial) = (self.adb.clone(), self.period, self.serial.clone());
        tokio::spawn(async move {
            loop {
                let started = Instant::now();
                let png = match first.take() {
                    Some(png) => Ok(png),
                    None => tokio::select! {
                        () = tx.closed() => return,
                        png = adb.screencap_png() => png,
                    },
                };
                let frame = match png {
                    Ok(png) => tokio::task::spawn_blocking(move || captured(&png, max))
                        .await
                        .unwrap_or_else(|e| {
                            Err(JidrError::unexpected(format!("decoding a capture: {e}")))
                        }),
                    Err(e) => Err(e),
                };
                let next = match frame {
                    Ok(frame) => {
                        if tx.send(Ok(frame)).await.is_err() {
                            return;
                        }
                        started + period
                    }
                    Err(e) => {
                        tracing::debug!(%serial, "phone screen capture failed, again in 2 s: {e}");
                        Instant::now() + RETRY
                    }
                };
                tokio::select! {
                    () = tx.closed() => return,
                    () = tokio::time::sleep_until(next) => {}
                }
            }
        });
        Box::pin(ReceiverStream::new(rx))
    }

    /// The stream's input: gestures become `physical.*` commands, run one
    /// after the other; a command that fails is logged and skipped.
    pub(super) fn input(&self, shown: watch::Receiver<Option<Shown>>) -> InputSink {
        let (sink, mut gestures) = gesture_sink(shown);
        let (serial, commands) = (self.serial.clone(), self.commands.clone());
        let ctx = CallCtx::new(self.daemon.clone());
        tokio::spawn(async move {
            let mut dropped = false;
            while let Some(gesture) = gestures.recv().await {
                let Some((method, params)) = command(&serial, gesture, &mut dropped) else {
                    continue;
                };
                if let Err(e) = commands.call(&ctx, method, params).await {
                    tracing::debug!(%serial, "{method} from a screen stream: {e}");
                }
            }
        });
        sink
    }
}

/// A capture as a frame fitted into `max`, with the screen's own size.
fn captured(png: &[u8], max: (u32, u32)) -> JidrResult<Captured> {
    let (rgba, width, height) = shot::png_rgba(png)?;
    let (rgba, w, h) = shot::fit_rgba(rgba, (width, height), max);
    Ok(Captured {
        frame: RawFrame {
            rgba,
            width: w,
            height: h,
            quarter: 0,
        },
        device: (width, height),
    })
}

/// The `physical.*` command that does `gesture` on phone `serial`, `None`
/// when it does nothing there: a key with no Android equivalent, or text
/// with nothing left once the characters `adb input text` can't type are
/// dropped (logged the first time, `dropped`; GAPS RA-11).
fn command(serial: &str, gesture: Gesture, dropped: &mut bool) -> Option<(&'static str, Value)> {
    Some(match gesture {
        Gesture::Tap { x, y } => ("physical.tap", json!({ "device": serial, "x": x, "y": y })),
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
        Gesture::Text(text) => {
            let typable: String = text
                .chars()
                .filter(|c| c.is_ascii() && !c.is_ascii_control())
                .collect();
            if typable.len() != text.len() && !*dropped {
                *dropped = true;
                tracing::info!(
                    %serial,
                    "a phone's screen stream types printable ASCII only (adb input text): other characters are dropped"
                );
            }
            if typable.is_empty() {
                return None;
            }
            (
                "physical.text",
                json!({ "device": serial, "text": typable }),
            )
        }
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

    #[test]
    fn screen_phone_gestures_become_physical_commands() {
        let mut dropped = false;
        assert_eq!(
            command("S1", Gesture::Tap { x: 5, y: 6 }, &mut dropped),
            Some(("physical.tap", json!({ "device": "S1", "x": 5, "y": 6 })))
        );
        let swipe = Gesture::Swipe {
            x1: 1,
            y1: 2,
            x2: 3,
            y2: 4,
            duration_ms: 250,
        };
        assert_eq!(
            command("S1", swipe, &mut dropped),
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
                command("S1", Gesture::Key(w3c.into()), &mut dropped),
                Some(("physical.key", json!({ "device": "S1", "key": android })))
            );
        }
        assert_eq!(command("S1", Gesture::Key("F5".into()), &mut dropped), None);
        assert_eq!(command("S1", Gesture::Key("a".into()), &mut dropped), None);
        assert!(!dropped);
    }

    #[test]
    fn screen_phone_text_keeps_printable_ascii() {
        let mut dropped = false;
        assert_eq!(
            command("S1", Gesture::Text("hi there".into()), &mut dropped),
            Some((
                "physical.text",
                json!({ "device": "S1", "text": "hi there" })
            ))
        );
        assert!(!dropped);
        assert_eq!(
            command("S1", Gesture::Text("café\n".into()), &mut dropped),
            Some(("physical.text", json!({ "device": "S1", "text": "caf" })))
        );
        assert!(dropped);
        assert_eq!(command("S1", Gesture::Text("✓".into()), &mut dropped), None);
    }

    #[test]
    fn screen_phone_captures_are_fitted_and_keep_the_screen_size() {
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, 40, 80);
            enc.set_color(png::ColorType::Rgb);
            let mut wr = enc.write_header().unwrap();
            wr.write_image_data(&[90u8; 40 * 80 * 3]).unwrap();
        }
        let c = captured(&png, (20, 1000)).unwrap();
        assert_eq!(
            (c.frame.width, c.frame.height, c.frame.quarter),
            (20, 40, 0)
        );
        assert_eq!(c.frame.rgba.len(), 20 * 40 * 4);
        assert_eq!(c.device, (40, 80));
        assert_eq!(captured(&png, (0, 0)).unwrap().frame.width, 40);
        assert!(captured(b"\x89PNG broken", (0, 0)).is_err());
    }
}
