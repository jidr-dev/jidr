//! Screen frames and live input for a running device (#140, D53): the lower
//! half of the daemon's screen streams. [`Backend::screen_frames`] yields raw
//! RGBA frames, [`Backend::screen_input`] takes [`DeviceInput`]s in device
//! pixels, and [`map_touch`] turns a point of the frame as shown into device
//! pixels.
//!
//! The AOSP side uses the public `EmulatorController` proto only:
//! `streamScreenshot` for frames and `streamInputEvent` for input.
//!
//! [`Backend::screen_frames`]: crate::Backend::screen_frames
//! [`Backend::screen_input`]: crate::Backend::screen_input

use std::pin::Pin;

use jidr_core::stream::KeyAction;
use jidr_core::{JidrError, JidrResult};
use jidr_proto::Controller;
use jidr_proto::control as pb;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::{Stream, StreamExt};

use crate::grpc;

/// One raw frame of a device's screen, drawn upright for the viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFrame {
    /// `width * height` pixels, 4 bytes each (RGBA), top row first.
    pub rgba: Vec<u8>,
    /// The image's width in pixels, as shown.
    pub width: u32,
    /// The image's height in pixels, as shown.
    pub height: u32,
    /// How the device is turned, 0 to 3; see [`map_touch`] for the direction.
    pub quarter: u8,
}

/// The frames of a device's screen, newest last. It ends when the device
/// stops producing them (the emulator went away); an item is an error when
/// the source failed.
pub type FrameStream = Pin<Box<dyn Stream<Item = JidrResult<RawFrame>> + Send>>;

/// Live input for a device. Events reach the device in the order they are
/// sent; a send fails once the device's input channel is gone.
pub type InputSink = mpsc::Sender<DeviceInput>;

/// Events an [`InputSink`] buffers before a send waits.
pub const INPUT_QUEUE: usize = 64;

/// One input event in device pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceInput {
    /// A finger at panel pixel (`x`, `y`) (from [`map_touch`]); `down` false
    /// lifts it. `pointer` (0 to 9) tells fingers apart.
    Touch {
        pointer: u8,
        x: i32,
        y: i32,
        down: bool,
    },
    /// A key, by its W3C `KeyboardEvent.key` value (`Enter`, `ArrowLeft`, `a`).
    Key { key: String, action: KeyAction },
    /// Unicode text, typed as key presses.
    Text(String),
    /// The mouse wheel, in the emulator's units: 120 is one notch.
    Wheel { dx: i32, dy: i32 },
}

/// What a backend without screen streams answers.
pub fn unavailable() -> JidrError {
    JidrError::usage("screen streams aren't available on this backend")
}

/// A point of the frame as shown, `x` and `y` as fractions (0 to 1) of its
/// width and height, to a pixel of the device's panel.
///
/// `device_w` × `device_h` is the device's own size, in its natural
/// orientation (the panel, as `hw.lcd.width` × `hw.lcd.height`). `quarter`
/// is the frame's rotation: the emulator's `ImageFormat.rotation`
/// (`Rotation.SkinRotation`: 0 portrait, 1 landscape at 90°, 2 reverse
/// portrait, 3 reverse landscape at -90°), taken modulo 4.
///
/// The direction. `streamScreenshot` sends frames "properly oriented", ready
/// to show as they are, while `Touch.x`/`y` are "the physical location on
/// the screen": panel pixels, whatever the rotation. A quarter turn of 1 is
/// the device held turned a quarter turn counter-clockwise (Android's
/// `ROTATION_90`): the panel's top edge is on the viewer's left. The frame
/// shown is then the panel's image turned a quarter turn counter-clockwise,
/// `device_h` wide and `device_w` tall, and its top-left corner is the
/// panel's top-right corner. Each further quarter turns one more step the
/// same way: at 2 the frame's top-left is the panel's bottom-right, at 3 the
/// panel's bottom-left.
///
/// Fractions out of range are clamped to the frame's edge (NaN to 0),
/// and a point lands on a whole pixel, so the result is always on the panel.
pub fn map_touch(x: f32, y: f32, quarter: u8, device_w: u32, device_h: u32) -> (i32, i32) {
    let (pw, ph) = (device_w.max(1), device_h.max(1));
    let turned = quarter % 2 == 1;
    let (fw, fh) = if turned { (ph, pw) } else { (pw, ph) };
    let px = |f: f32, len: u32| -> u32 {
        let f = if f.is_nan() { 0.0 } else { f.clamp(0.0, 1.0) };
        ((f * len as f32) as u32).min(len - 1)
    };
    // A pixel of the frame as shown.
    let (fx, fy) = (px(x, fw), px(y, fh));
    // The same pixel on the panel: undo the frame's counter-clockwise turns.
    let (right, bottom) = (pw - 1, ph - 1);
    let (x, y) = match quarter % 4 {
        0 => (fx, fy),
        1 => (right - fy, fx),
        2 => (right - fx, bottom - fy),
        _ => (fy, bottom - fx),
    };
    (x as i32, y as i32)
}

/// Frames from the emulator's `streamScreenshot` in RGBA, scaled into
/// `width` × `height` with the device's aspect ratio. Both sides go to the
/// emulator (ADR-0001 rule 3: it ignores a width alone); 0 for either side
/// asks for the device's own size. The emulator never sends a frame larger
/// than the device and draws each one upright; its rotation is the frame's
/// [`RawFrame::quarter`]. Empty images (the display is off) are skipped.
pub async fn grpc_frames(
    mut controller: Controller,
    width: u32,
    height: u32,
) -> JidrResult<FrameStream> {
    let (width, height) = if width == 0 || height == 0 {
        (0, 0)
    } else {
        (width, height)
    };
    let format = pb::ImageFormat {
        format: pb::image_format::ImgFormat::Rgba8888 as i32,
        width,
        height,
        ..Default::default()
    };
    let frames = controller
        .stream_screenshot(format)
        .await
        .map_err(|s| grpc::status_error("streamScreenshot", s))?
        .into_inner();
    Ok(Box::pin(frames.filter_map(|item| match item {
        Ok(image) => raw_frame(image).map(Ok),
        Err(s) => Some(Err(grpc::status_error("streamScreenshot", s))),
    })))
}

/// The emulator's `Image` as a [`RawFrame`]; `None` for an empty image or
/// one with fewer bytes than its size says.
fn raw_frame(image: pb::Image) -> Option<RawFrame> {
    let format = image.format?;
    let (width, height) = (format.width, format.height);
    let len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if len == 0 || image.image.len() < len {
        return None;
    }
    let quarter = format
        .rotation
        .map_or(0, |r| r.rotation.rem_euclid(4) as u8);
    let mut rgba = image.image;
    rgba.truncate(len);
    Some(RawFrame {
        rgba,
        width,
        height,
        quarter,
    })
}

/// An [`InputSink`] feeding the emulator's `streamInputEvent`. The call runs
/// until the sink and its clones are dropped; when the emulator ends it, the
/// sink's sends fail.
pub fn grpc_input(mut controller: Controller) -> InputSink {
    let (tx, rx) = mpsc::channel(INPUT_QUEUE);
    let events = ReceiverStream::new(rx).map(input_event);
    tokio::spawn(async move {
        if let Err(s) = controller.stream_input_event(events).await {
            tracing::debug!("streamInputEvent ended: {}", s.message());
        }
    });
    tx
}

/// A [`DeviceInput`] as the emulator's `InputEvent`.
///
/// - A touch is a `TouchEvent` on the main display with the pointer as its
///   identifier and a pressure of 100, or 0 to lift it (the proto: a
///   completed touch must deliver a pressure of 0). Its expiration stays the
///   default, so a finger a dropped client never lifts is released by the
///   emulator after 120 s.
/// - A key is a `KeyboardEvent` with the W3C `key` (the emulator translates
///   it), and text is a `KeyboardEvent` with `text` (sent as key presses).
/// - The wheel is a `WheelEvent` on the main display.
fn input_event(input: DeviceInput) -> pb::InputEvent {
    use pb::input_event::Type;
    use pb::keyboard_event::{KeyCodeType, KeyEventType};
    let event = match input {
        DeviceInput::Touch {
            pointer,
            x,
            y,
            down,
        } => Type::TouchEvent(pb::TouchEvent {
            touches: vec![pb::Touch {
                x,
                y,
                identifier: i32::from(pointer),
                pressure: if down { 100 } else { 0 },
                ..Default::default()
            }],
            display: 0,
        }),
        DeviceInput::Key { key, action } => Type::KeyEvent(pb::KeyboardEvent {
            code_type: KeyCodeType::Usb as i32,
            event_type: match action {
                KeyAction::Down => KeyEventType::Keydown,
                KeyAction::Up => KeyEventType::Keyup,
                KeyAction::Press => KeyEventType::Keypress,
            } as i32,
            key,
            ..Default::default()
        }),
        DeviceInput::Text(text) => Type::KeyEvent(pb::KeyboardEvent {
            event_type: KeyEventType::Keypress as i32,
            text,
            ..Default::default()
        }),
        DeviceInput::Wheel { dx, dy } => Type::WheelEvent(pb::WheelEvent { dx, dy, display: 0 }),
    };
    pb::InputEvent {
        r#type: Some(event),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4×8 panel: every corner of the frame as shown, in every quarter.
    #[test]
    fn screen_map_touch_corners_in_every_quarter() {
        let (w, h) = (4, 8);
        // Frame corners as fractions: top-left, top-right, bottom-left, bottom-right.
        let corners = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)];
        let expect: [[(i32, i32); 4]; 4] = [
            // Upright: the panel's own corners.
            [(0, 0), (3, 0), (0, 7), (3, 7)],
            // A quarter counter-clockwise: the frame's top-left is the panel's top-right.
            [(3, 0), (3, 7), (0, 0), (0, 7)],
            // Upside down.
            [(3, 7), (0, 7), (3, 0), (0, 0)],
            // A quarter clockwise: the frame's top-left is the panel's bottom-left.
            [(0, 7), (0, 0), (3, 7), (3, 0)],
        ];
        for (q, row) in expect.iter().enumerate() {
            for ((x, y), want) in corners.iter().zip(row) {
                assert_eq!(map_touch(*x, *y, q as u8, w, h), *want, "q{q} ({x}, {y})");
            }
        }
    }

    #[test]
    fn screen_map_touch_inner_points_follow_the_turn() {
        // A 1080×2400 panel shown in landscape (quarter 1): the frame is
        // 2400 wide. A point a quarter of the way along the frame's top
        // edge is a quarter of the way down the panel's right edge.
        assert_eq!(map_touch(0.25, 0.0, 1, 1080, 2400), (1079, 600));
        // Quarter 3: the same point is a quarter of the way up the left edge.
        assert_eq!(map_touch(0.25, 0.0, 3, 1080, 2400), (0, 1799));
        // Upright and upside down, the centre stays the centre.
        assert_eq!(map_touch(0.5, 0.5, 0, 1080, 2400), (540, 1200));
        assert_eq!(map_touch(0.5, 0.5, 2, 1080, 2400), (539, 1199));
        // A frame's own quarter points, upright.
        assert_eq!(map_touch(0.25, 0.75, 0, 1080, 2400), (270, 1800));
    }

    #[test]
    fn screen_map_touch_clamps_and_wraps() {
        // Out of range and not finite: clamped onto the panel.
        assert_eq!(map_touch(-1.0, 2.0, 0, 100, 200), (0, 199));
        assert_eq!(map_touch(f32::NAN, f32::INFINITY, 0, 100, 200), (0, 199));
        // Quarters wrap modulo 4.
        assert_eq!(
            map_touch(0.1, 0.2, 5, 100, 200),
            map_touch(0.1, 0.2, 1, 100, 200)
        );
        // A zero-sized device doesn't underflow.
        assert_eq!(map_touch(1.0, 1.0, 3, 0, 0), (0, 0));
    }

    #[test]
    fn screen_touches_become_touch_events_with_pressure() {
        let down = input_event(DeviceInput::Touch {
            pointer: 3,
            x: 10,
            y: 20,
            down: true,
        });
        let Some(pb::input_event::Type::TouchEvent(t)) = down.r#type else {
            panic!("not a touch: {down:?}");
        };
        assert_eq!(t.display, 0);
        assert_eq!(t.touches.len(), 1);
        let touch = &t.touches[0];
        assert_eq!((touch.x, touch.y, touch.identifier), (10, 20, 3));
        assert_eq!(touch.pressure, 100);

        let up = input_event(DeviceInput::Touch {
            pointer: 3,
            x: 10,
            y: 20,
            down: false,
        });
        let Some(pb::input_event::Type::TouchEvent(t)) = up.r#type else {
            panic!("not a touch: {up:?}");
        };
        assert_eq!(t.touches[0].pressure, 0);
    }

    #[test]
    fn screen_keys_text_and_wheel_become_their_events() {
        use pb::keyboard_event::{KeyCodeType, KeyEventType};
        for (action, want) in [
            (KeyAction::Down, KeyEventType::Keydown),
            (KeyAction::Up, KeyEventType::Keyup),
            (KeyAction::Press, KeyEventType::Keypress),
        ] {
            let e = input_event(DeviceInput::Key {
                key: "Enter".into(),
                action,
            });
            let Some(pb::input_event::Type::KeyEvent(k)) = e.r#type else {
                panic!("not a key: {e:?}");
            };
            assert_eq!(k.key, "Enter");
            assert_eq!(k.event_type, want as i32);
            assert_eq!(k.code_type, KeyCodeType::Usb as i32);
            assert!(k.text.is_empty());
        }

        let e = input_event(DeviceInput::Text("héllo ✓".into()));
        let Some(pb::input_event::Type::KeyEvent(k)) = e.r#type else {
            panic!("not a key: {e:?}");
        };
        assert_eq!(k.text, "héllo ✓");
        assert!(k.key.is_empty());

        let e = input_event(DeviceInput::Wheel { dx: -120, dy: 240 });
        let Some(pb::input_event::Type::WheelEvent(w)) = e.r#type else {
            panic!("not a wheel: {e:?}");
        };
        assert_eq!((w.dx, w.dy, w.display), (-120, 240, 0));
    }

    fn image(width: u32, height: u32, rotation: Option<i32>, bytes: usize) -> pb::Image {
        pb::Image {
            format: Some(pb::ImageFormat {
                format: pb::image_format::ImgFormat::Rgba8888 as i32,
                width,
                height,
                rotation: rotation.map(|r| pb::Rotation {
                    rotation: r,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            image: vec![7; bytes],
            ..Default::default()
        }
    }

    #[test]
    fn screen_images_become_raw_frames_with_their_rotation() {
        let f = raw_frame(image(4, 2, Some(1), 4 * 2 * 4 + 3)).unwrap();
        assert_eq!((f.width, f.height, f.quarter), (4, 2, 1));
        // Trailing bytes are cut off.
        assert_eq!(f.rgba.len(), 32);
        assert_eq!(raw_frame(image(4, 2, None, 32)).unwrap().quarter, 0);
        assert_eq!(raw_frame(image(4, 2, Some(3), 32)).unwrap().quarter, 3);
        // Empty (display off), short, or without a format: skipped.
        assert!(raw_frame(image(0, 0, None, 0)).is_none());
        assert!(raw_frame(image(4, 2, None, 31)).is_none());
        assert!(
            raw_frame(pb::Image {
                image: vec![0; 32],
                ..Default::default()
            })
            .is_none()
        );
    }

    #[test]
    fn screen_unavailable_is_usage() {
        assert_eq!(unavailable().code, jidr_core::ErrorCode::Usage);
    }
}
