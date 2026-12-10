//! Screen streams of iOS simulators (#140, D53): `target: "simulator"`.
//!
//! The screen is `simctl io <udid> screenshot` in a loop, run by the daemon
//! as a phone's `screencap` is ([`polled`]). Input goes through the gesture
//! rule to `simulator.tap` (with `duration_ms` for a long press),
//! `simulator.swipe`, `simulator.key` and `simulator.text`, called as any
//! client's `simulator.*` command: in
//! screenshot pixels, through the XCTest runner, which the first of them
//! builds (a minute or two). Gestures wait for it in the gesture rule's
//! queue, and frames keep coming meanwhile; those still waiting when the
//! stream ends are dropped. Like those commands, the stream is `sdk` off
//! macOS.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use jidr_backend::InputSink;
use jidr_core::JidrResult;
use jidr_core::provider::{CallCtx, CommandProvider, DaemonContext};
use jidr_simctl::Simctl;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::gesture::{Gesture, gesture_sink};
use super::{Frames, Shown, polled};
use crate::state::State;

/// The most frames a second a simulator's screen stream sends (GAPS RA-5).
pub(super) const SIM_FPS_MAX: u32 = 3;
/// The shortest time between two screenshots' starts, whatever the fps.
const MIN_PERIOD: Duration = Duration::from_millis(350);
/// How long one screenshot may take.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(15);

/// A booted simulator, resolved once when the stream opens.
pub(super) struct Simulator {
    udid: String,
    /// `simctl`, with [`CAPTURE_TIMEOUT`].
    simctl: Simctl,
    /// Between two screenshots' starts ([`period`]).
    period: Duration,
    /// The screenshot made at open to learn the screen's size: the first
    /// frame.
    first: Mutex<Option<Vec<u8>>>,
    /// The `simulator.*` commands' provider.
    commands: Arc<dyn CommandProvider>,
    daemon: Arc<dyn DaemonContext>,
}

impl Simulator {
    /// The booted simulator `selector` names, resolved as every
    /// `simulator.*` command resolves it (`sdk` off macOS; `not_found` when
    /// there is no such simulator or it isn't booted), and its screen's size
    /// in pixels as the first screenshot shows it.
    pub(super) async fn open(
        state: Arc<State>,
        commands: Arc<dyn CommandProvider>,
        selector: &str,
        fps: u32,
    ) -> JidrResult<(Self, (u32, u32))> {
        crate::simulator::supported()?;
        let (simctl, udid) = crate::simulator::booted_udid(state.clone(), selector).await?;
        let simctl = simctl.with_timeout(CAPTURE_TIMEOUT);
        let png = simctl.screenshot_png(&udid).await?;
        let size = polled::size(&png, &udid)?;
        let sim = Self {
            udid,
            simctl,
            period: period(fps),
            first: Mutex::new(Some(png)),
            commands,
            daemon: state,
        };
        Ok((sim, size))
    }

    /// The screenshot loop, its frames fitted into `max` (0 × 0: the
    /// screen's size). A failed screenshot is retried and the stream stays
    /// open ([`polled`]). It stops once the frames are dropped.
    pub(super) fn frames(&self, max: (u32, u32)) -> Frames {
        let first = self.first.lock().unwrap_or_else(|e| e.into_inner()).take();
        let (simctl, udid) = (self.simctl.clone(), self.udid.clone());
        let capture = move || {
            let (simctl, udid) = (simctl.clone(), udid.clone());
            async move { simctl.screenshot_png(&udid).await }
        };
        polled::frames(self.udid.clone(), capture, first, self.period, max)
    }

    /// The stream's input: gestures become `simulator.*` commands, run one
    /// after the other until the stream ends (the first may wait for the
    /// runner's build while later gestures queue up); a command that fails
    /// is logged (its method and error code only, so no typed text) and
    /// skipped.
    pub(super) fn input(&self, shown: watch::Receiver<Option<Shown>>) -> InputSink {
        let (sink, mut gestures) = gesture_sink(shown);
        let (udid, commands) = (self.udid.clone(), self.commands.clone());
        let ctx = CallCtx::new(self.daemon.clone());
        tokio::spawn(async move {
            while let Some(gesture) = gestures.next().await {
                let Some((method, params)) = command(&udid, gesture) else {
                    continue;
                };
                if let Err(e) = commands.call(&ctx, method, params).await {
                    tracing::debug!(%udid, code = %e.code, "{method} from a screen stream failed");
                }
            }
        });
        sink
    }
}

/// Between two screenshots' starts at `fps`: a second over it, at least
/// [`MIN_PERIOD`].
fn period(fps: u32) -> Duration {
    (Duration::from_secs(1) / fps.max(1)).max(MIN_PERIOD)
}

/// The `simulator.*` command that does `gesture` on simulator `udid`, `None`
/// for a key the runner doesn't have.
fn command(udid: &str, gesture: Gesture) -> Option<(&'static str, Value)> {
    Some(match gesture {
        Gesture::Tap { x, y } => ("simulator.tap", json!({ "device": udid, "x": x, "y": y })),
        Gesture::LongPress { x, y, duration_ms } => (
            "simulator.tap",
            json!({ "device": udid, "x": x, "y": y, "duration_ms": duration_ms }),
        ),
        Gesture::Swipe {
            x1,
            y1,
            x2,
            y2,
            duration_ms,
        } => (
            "simulator.swipe",
            json!({
                "device": udid,
                "x1": x1,
                "y1": y1,
                "x2": x2,
                "y2": y2,
                "duration_ms": duration_ms,
            }),
        ),
        Gesture::Key(key) => (
            "simulator.key",
            json!({ "device": udid, "key": simulator_key(&key)? }),
        ),
        Gesture::Text(text) => ("simulator.text", json!({ "device": udid, "text": text })),
    })
}

/// The `simulator.key` name of a W3C key the runner has. `Home` and `Delete`
/// aren't among them: on a keyboard they move the caret and delete forwards,
/// not the home button and backspace that `simulator.key` takes them for.
fn simulator_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "Enter" => "enter",
        "Backspace" => "backspace",
        "Tab" => "tab",
        "Escape" => "escape",
        "GoHome" => "home",
        "AudioVolumeUp" => "volume_up",
        "AudioVolumeDown" => "volume_down",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const UDID: &str = "AB23FDD0-7426-4825-836D-D15A7539267D";

    #[test]
    fn screen_simulator_gestures_become_simulator_commands_in_pixels() {
        assert_eq!(
            command(UDID, Gesture::Tap { x: 5, y: 6 }),
            Some(("simulator.tap", json!({ "device": UDID, "x": 5, "y": 6 })))
        );
        assert_eq!(
            command(
                UDID,
                Gesture::LongPress {
                    x: 5,
                    y: 6,
                    duration_ms: 700
                }
            ),
            Some((
                "simulator.tap",
                json!({ "device": UDID, "x": 5, "y": 6, "duration_ms": 700 })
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
            command(UDID, swipe),
            Some((
                "simulator.swipe",
                json!({ "device": UDID, "x1": 1, "y1": 2, "x2": 3, "y2": 4, "duration_ms": 250 })
            ))
        );
        // Any text: the runner types Unicode.
        assert_eq!(
            command(UDID, Gesture::Text("café ✓\n".into())),
            Some((
                "simulator.text",
                json!({ "device": UDID, "text": "café ✓\n" })
            ))
        );
    }

    #[test]
    fn screen_simulator_keys_are_the_ones_the_runner_has() {
        for (w3c, name) in [
            ("Enter", "enter"),
            ("Backspace", "backspace"),
            ("Tab", "tab"),
            ("Escape", "escape"),
            ("GoHome", "home"),
            ("AudioVolumeUp", "volume_up"),
            ("AudioVolumeDown", "volume_down"),
        ] {
            assert_eq!(
                command(UDID, Gesture::Key(w3c.into())),
                Some(("simulator.key", json!({ "device": UDID, "key": name })))
            );
            // `simulator.key` takes every name given to it.
            assert!(crate::sim_runner::key_action(name).is_some(), "{name}");
        }
        for other in ["Home", "Delete", "ArrowLeft", "F5", "a", ""] {
            assert_eq!(command(UDID, Gesture::Key(other.into())), None, "{other}");
        }
    }

    #[test]
    fn screen_simulator_captures_start_at_most_every_350_ms() {
        assert_eq!(period(SIM_FPS_MAX), MIN_PERIOD);
        assert_eq!(period(1), Duration::from_secs(1));
        assert_eq!(period(2), Duration::from_millis(500));
    }
}
