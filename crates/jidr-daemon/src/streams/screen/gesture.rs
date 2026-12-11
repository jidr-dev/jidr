//! The gesture rule of screen streams whose device has no live touch input
//! (#140, D53): phones and simulators get one command per gesture instead
//! (`physical.tap`, `simulator.swipe`, …), since neither has a primitive for
//! a finger held down (GAPS RA-6).
//!
//! [`Gestures::feed`] turns the stream's [`DeviceInput`]s (touches already in
//! device pixels) into target-neutral [`Gesture`]s; each target turns those
//! into its own commands. Written for Jidr's daemon (GAPS RA-3).

use jidr_backend::screen::INPUT_QUEUE;
use jidr_backend::{DeviceInput, InputSink};
use jidr_core::stream::KeyAction;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::Shown;

/// A finger that moved less than this fraction of the frame between its
/// `down` and its `up` tapped; past it, it swiped.
const TAP_SLOP: f64 = 0.015;
/// A tap held at least this long, in milliseconds, is a long press (GAPS
/// RA-23).
pub(super) const LONG_PRESS_MS: u32 = 500;
/// The longest swipe, in milliseconds (`physical.swipe`'s own limit).
const SWIPE_MS_MAX: u32 = 10_000;
/// Gestures waiting for their commands; later ones are dropped (GAPS RA-6).
const GESTURE_QUEUE: usize = 8;

/// What a run of input events does, in device pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Gesture {
    /// A finger went down and up where it went down.
    Tap { x: u32, y: u32 },
    /// A tap held for `duration_ms` ([`LONG_PRESS_MS`] to [`SWIPE_MS_MAX`]).
    LongPress { x: u32, y: u32, duration_ms: u32 },
    /// A finger went down at (`x1`, `y1`) and up at (`x2`, `y2`),
    /// `duration_ms` later (1 to [`SWIPE_MS_MAX`]).
    Swipe {
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        duration_ms: u32,
    },
    /// A key pressed, by its W3C `KeyboardEvent.key` value; each target keeps
    /// the keys it has.
    Key(String),
    /// Text typed (never empty).
    Text(String),
}

/// The gesture rule's state: the finger down, if any.
#[derive(Debug, Default)]
pub(super) struct Gestures {
    held: Option<Held>,
}

#[derive(Debug)]
struct Held {
    pointer: u8,
    from: (i32, i32),
    at: Instant,
}

impl Gestures {
    /// What `input`, arriving at `now`, completes; `size` is the device's
    /// size in pixels as the newest frame shows it (what the touches are
    /// pixels of).
    ///
    /// - A touch pressing a finger while none is down starts a gesture.
    ///   Pressing it again (a `move`) starts nothing: the gesture ends where
    ///   the finger is lifted, so a move only moves the end point. Other
    ///   fingers are ignored (one finger at a time).
    /// - Lifting that finger ends it: a [`Gesture::Tap`] where it went down
    ///   when it moved less than [`TAP_SLOP`] of the frame (the distance in
    ///   fractions of its width and height), a [`Gesture::LongPress`] there
    ///   when it also stayed down [`LONG_PRESS_MS`] or longer, else a
    ///   [`Gesture::Swipe`] to where it was lifted. A long press and a swipe
    ///   last as long as the finger was down (clamped to 1 to
    ///   [`SWIPE_MS_MAX`] ms).
    /// - A key's `down` or `press` is a [`Gesture::Key`]; its `up` does
    ///   nothing, so a key sent as down and up counts once.
    /// - Text is [`Gesture::Text`]; the wheel does nothing.
    pub(super) fn feed(
        &mut self,
        input: DeviceInput,
        size: (u32, u32),
        now: Instant,
    ) -> Option<Gesture> {
        match input {
            DeviceInput::Touch {
                pointer,
                x,
                y,
                down: true,
            } => {
                if self.held.is_none() {
                    self.held = Some(Held {
                        pointer,
                        from: (x, y),
                        at: now,
                    });
                }
                None
            }
            DeviceInput::Touch {
                pointer,
                x,
                y,
                down: false,
            } => {
                let held = self.held.take_if(|h| h.pointer == pointer)?;
                let (x1, y1) = held.from;
                let dx = f64::from(x - x1) / f64::from(size.0.max(1));
                let dy = f64::from(y - y1) / f64::from(size.1.max(1));
                let ms = now.saturating_duration_since(held.at).as_millis();
                let duration_ms = u32::try_from(ms).unwrap_or(u32::MAX).clamp(1, SWIPE_MS_MAX);
                if dx.hypot(dy) < TAP_SLOP {
                    let (x, y) = (pixel(x1), pixel(y1));
                    return Some(if duration_ms >= LONG_PRESS_MS {
                        Gesture::LongPress { x, y, duration_ms }
                    } else {
                        Gesture::Tap { x, y }
                    });
                }
                Some(Gesture::Swipe {
                    x1: pixel(x1),
                    y1: pixel(y1),
                    x2: pixel(x),
                    y2: pixel(y),
                    duration_ms,
                })
            }
            DeviceInput::Key { key, action } => {
                (action != KeyAction::Up).then_some(Gesture::Key(key))
            }
            DeviceInput::Text(text) => (!text.is_empty()).then_some(Gesture::Text(text)),
            DeviceInput::Wheel { .. } => None,
        }
    }
}

/// A pixel coordinate (never negative after `map_touch`).
fn pixel(v: i32) -> u32 {
    u32::try_from(v).unwrap_or(0)
}

/// The gestures a stream completed, waiting for their commands.
pub(super) struct GestureQueue {
    gestures: mpsc::Receiver<Gesture>,
    /// The stream's newest frame: its sender goes when the stream ends.
    shown: watch::Receiver<Option<Shown>>,
}

impl GestureQueue {
    /// The next gesture, in order; `None` once the stream has ended, and the
    /// gestures still waiting then are dropped, not run: a closed stream
    /// stops acting on the device.
    pub(super) async fn next(&mut self) -> Option<Gesture> {
        let gesture = self.gestures.recv().await?;
        self.shown.has_changed().is_ok().then_some(gesture)
    }
}

/// An [`InputSink`] whose task applies the gesture rule, and the gestures it
/// completes, in order. The size each touch is measured against is the
/// newest frame sent (`shown`). At most [`GESTURE_QUEUE`] gestures wait for
/// the receiver; later ones are dropped, so the stream never stalls behind
/// slow commands. The queue ends once the sink is dropped or the stream
/// ends (`shown`'s sender is dropped).
pub(super) fn gesture_sink(shown: watch::Receiver<Option<Shown>>) -> (InputSink, GestureQueue) {
    let (sink, mut inputs) = mpsc::channel::<DeviceInput>(INPUT_QUEUE);
    let (out, gestures) = mpsc::channel(GESTURE_QUEUE);
    let queue = GestureQueue {
        gestures,
        shown: shown.clone(),
    };
    tokio::spawn(async move {
        let mut rule = Gestures::default();
        while let Some(input) = inputs.recv().await {
            let size = shown.borrow().map_or((0, 0), |s| s.device);
            if let Some(gesture) = rule.feed(input, size, Instant::now())
                && out.try_send(gesture).is_err()
            {
                tracing::debug!("dropped a screen gesture: {GESTURE_QUEUE} are waiting");
            }
        }
    });
    (sink, queue)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const SIZE: (u32, u32) = (1000, 2000);

    fn touch(pointer: u8, x: i32, y: i32, down: bool) -> DeviceInput {
        DeviceInput::Touch {
            pointer,
            x,
            y,
            down,
        }
    }

    #[test]
    fn screen_gesture_a_short_move_taps_where_the_finger_went_down() {
        let mut g = Gestures::default();
        let t0 = Instant::now();
        assert_eq!(g.feed(touch(0, 500, 1000, true), SIZE, t0), None);
        // 1% of the width and 0.5% of the height: under the slop.
        assert_eq!(g.feed(touch(0, 510, 1010, true), SIZE, t0), None);
        assert_eq!(
            g.feed(
                touch(0, 510, 1010, false),
                SIZE,
                t0 + Duration::from_millis(80)
            ),
            Some(Gesture::Tap { x: 500, y: 1000 })
        );
        // The finger is up: a second `up` does nothing.
        assert_eq!(g.feed(touch(0, 510, 1010, false), SIZE, t0), None);
    }

    #[test]
    fn screen_gesture_a_longer_move_swipes_for_as_long_as_the_finger_was_down() {
        let mut g = Gestures::default();
        let t0 = Instant::now();
        g.feed(touch(1, 100, 200, true), SIZE, t0);
        // A move only moves the end point; the start stays.
        g.feed(
            touch(1, 300, 900, true),
            SIZE,
            t0 + Duration::from_millis(100),
        );
        assert_eq!(
            g.feed(
                touch(1, 400, 1600, false),
                SIZE,
                t0 + Duration::from_millis(350)
            ),
            Some(Gesture::Swipe {
                x1: 100,
                y1: 200,
                x2: 400,
                y2: 1600,
                duration_ms: 350
            })
        );
        // Just past the slop (1.5% of 1000 is 15 px).
        g.feed(touch(0, 0, 0, true), SIZE, t0);
        assert!(matches!(
            g.feed(touch(0, 16, 0, false), SIZE, t0),
            Some(Gesture::Swipe { duration_ms: 1, .. })
        ));
    }

    #[test]
    fn screen_gesture_durations_are_clamped_and_the_slop_follows_the_frame() {
        let mut g = Gestures::default();
        let t0 = Instant::now();
        g.feed(touch(0, 0, 0, true), SIZE, t0);
        assert!(matches!(
            g.feed(touch(0, 0, 500, false), SIZE, t0 + Duration::from_secs(60)),
            Some(Gesture::Swipe {
                duration_ms: SWIPE_MS_MAX,
                ..
            })
        ));
        // 20 px is a swipe on a 1000 px wide frame and a tap on a 2000 px one.
        g.feed(touch(0, 0, 0, true), SIZE, t0);
        assert!(matches!(
            g.feed(touch(0, 20, 0, false), SIZE, t0),
            Some(Gesture::Swipe { .. })
        ));
        g.feed(touch(0, 0, 0, true), (2000, 1000), t0);
        assert_eq!(
            g.feed(touch(0, 20, 0, false), (2000, 1000), t0),
            Some(Gesture::Tap { x: 0, y: 0 })
        );
    }

    #[test]
    fn screen_gesture_follows_one_finger_at_a_time() {
        let mut g = Gestures::default();
        let t0 = Instant::now();
        g.feed(touch(0, 10, 10, true), SIZE, t0);
        // A second finger neither starts nor ends anything.
        assert_eq!(g.feed(touch(1, 900, 900, true), SIZE, t0), None);
        assert_eq!(g.feed(touch(1, 900, 900, false), SIZE, t0), None);
        assert_eq!(
            g.feed(touch(0, 10, 10, false), SIZE, t0),
            Some(Gesture::Tap { x: 10, y: 10 })
        );
        // An `up` with no finger down does nothing.
        assert_eq!(g.feed(touch(3, 1, 1, false), SIZE, t0), None);
    }

    #[test]
    fn screen_gesture_keys_count_once_text_passes_and_the_wheel_does_nothing() {
        let mut g = Gestures::default();
        let t0 = Instant::now();
        let key = |action| DeviceInput::Key {
            key: "Enter".into(),
            action,
        };
        assert_eq!(
            g.feed(key(KeyAction::Down), SIZE, t0),
            Some(Gesture::Key("Enter".into()))
        );
        assert_eq!(g.feed(key(KeyAction::Up), SIZE, t0), None);
        assert_eq!(
            g.feed(key(KeyAction::Press), SIZE, t0),
            Some(Gesture::Key("Enter".into()))
        );
        assert_eq!(
            g.feed(DeviceInput::Text("hi".into()), SIZE, t0),
            Some(Gesture::Text("hi".into()))
        );
        assert_eq!(g.feed(DeviceInput::Text(String::new()), SIZE, t0), None);
        assert_eq!(
            g.feed(DeviceInput::Wheel { dx: 0, dy: 120 }, SIZE, t0),
            None
        );
    }

    #[tokio::test]
    async fn screen_gesture_sink_measures_against_the_newest_frame_and_ends_with_it() {
        let (shown, seen) = watch::channel(Some(Shown {
            quarter: 0,
            device: (100, 100),
        }));
        let (sink, mut gestures) = gesture_sink(seen);
        sink.send(touch(0, 0, 0, true)).await.unwrap();
        sink.send(touch(0, 10, 0, false)).await.unwrap();
        // 10 px of a 100 px frame: a swipe.
        assert!(matches!(
            gestures.next().await,
            Some(Gesture::Swipe { x2: 10, .. })
        ));
        shown.send_replace(Some(Shown {
            quarter: 0,
            device: (1000, 1000),
        }));
        sink.send(touch(0, 0, 0, true)).await.unwrap();
        sink.send(touch(0, 10, 0, false)).await.unwrap();
        assert_eq!(gestures.next().await, Some(Gesture::Tap { x: 0, y: 0 }));
        drop(sink);
        assert_eq!(gestures.next().await, None);
    }

    #[test]
    fn screen_gesture_a_tap_held_500_ms_is_a_long_press() {
        let mut g = Gestures::default();
        let t0 = Instant::now();
        g.feed(touch(0, 500, 1000, true), SIZE, t0);
        assert_eq!(
            g.feed(
                touch(0, 505, 1000, false),
                SIZE,
                t0 + Duration::from_millis(499)
            ),
            Some(Gesture::Tap { x: 500, y: 1000 })
        );
        g.feed(touch(0, 500, 1000, true), SIZE, t0);
        g.feed(
            touch(0, 508, 1004, true),
            SIZE,
            t0 + Duration::from_millis(300),
        );
        assert_eq!(
            g.feed(
                touch(0, 508, 1004, false),
                SIZE,
                t0 + Duration::from_millis(1200)
            ),
            Some(Gesture::LongPress {
                x: 500,
                y: 1000,
                duration_ms: 1200
            })
        );
        // Held past the longest swipe: clamped.
        g.feed(touch(0, 1, 1, true), SIZE, t0);
        assert_eq!(
            g.feed(touch(0, 1, 1, false), SIZE, t0 + Duration::from_secs(60)),
            Some(Gesture::LongPress {
                x: 1,
                y: 1,
                duration_ms: SWIPE_MS_MAX
            })
        );
        // A finger that moved past the slop still swipes, however long.
        g.feed(touch(0, 0, 0, true), SIZE, t0);
        assert!(matches!(
            g.feed(touch(0, 0, 500, false), SIZE, t0 + Duration::from_secs(2)),
            Some(Gesture::Swipe {
                duration_ms: 2000,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn screen_gesture_queue_drops_what_waits_once_the_stream_ends() {
        let (shown, seen) = watch::channel(None);
        let (out, gestures) = mpsc::channel(GESTURE_QUEUE);
        let mut queue = GestureQueue {
            gestures,
            shown: seen,
        };
        out.try_send(Gesture::Tap { x: 1, y: 1 }).unwrap();
        assert_eq!(queue.next().await, Some(Gesture::Tap { x: 1, y: 1 }));
        out.try_send(Gesture::Tap { x: 2, y: 2 }).unwrap();
        out.try_send(Gesture::Key("Enter".into())).unwrap();
        // The stream ends with two gestures waiting: neither runs.
        drop(shown);
        assert_eq!(queue.next().await, None);
    }
}
