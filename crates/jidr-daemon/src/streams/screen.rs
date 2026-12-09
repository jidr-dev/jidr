//! Screen streams (#140, D53): `stream.open` with `kind: "screen"`.
//!
//! The daemon keeps only the newest raw frame of the device's screen and
//! encodes it as JPEG when it is about to send it: a data frame is a
//! [`ScreenFrameHeader`] then the image. It sends while the client has fewer
//! than [`SCREEN_ACK_WINDOW`] frames unacknowledged (an `ack {seq}` input
//! acknowledges `seq` and every frame before it), and at most `fps` frames a
//! second, so a slow link lowers the frame rate instead of building a
//! backlog. A resize frame restarts the capture at the new size.
//!
//! Emulators only so far, through [`Backend::screen_frames`]. The seams for
//! the other targets: [`Source`] says where frames come from (a phone's or a
//! simulator's screenshot loop yields [`RawFrame`]s the same way), and `up`
//! in [`serve`] is where input events go to the device.

use std::borrow::Cow;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use jidr_backend::{Backend, FrameStream, InstanceInfo, RawFrame};
use jidr_core::Device;
use jidr_core::provider::DaemonContext;
use jidr_core::stream::{
    CODEC_JPEG, FLAG_KEYFRAME, Frame, FrameType, InputEvent, MAX_PAYLOAD, SCREEN_ACK_WINDOW,
    SCREEN_HEADER_LEN, ScreenFrameHeader, ScreenResize, StreamOpenParams, TARGET_EMULATOR,
    TARGET_PHYSICAL, TARGET_SIMULATOR, read_frame, write_frame,
};
use jidr_core::{JidrError, JidrResult};
use jpeg_encoder::{ColorType, Encoder};
use tokio::io::AsyncRead;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_stream::StreamExt;
use uuid::Uuid;

use super::{End, finish, race};
use crate::Daemon;
use crate::state::State;
use crate::transport::Writer;

/// The most frames a second a screen stream sends (GAPS RA-5).
pub(crate) const SCREEN_FPS_MAX: u32 = 30;
/// The JPEG quality of a frame (GAPS RA-5).
pub(crate) const SCREEN_JPEG_QUALITY: u8 = 70;
/// The lowest quality a frame over the payload limit is encoded at before it
/// is skipped.
const SCREEN_JPEG_QUALITY_MIN: u8 = 40;
/// How much lower each new try of a frame over the limit is.
const SCREEN_JPEG_QUALITY_STEP: u8 = 10;

/// Where a screen stream's frames come from.
enum Source {
    /// A running Jidr emulator, through its backend.
    Emulator {
        backend: Arc<dyn Backend>,
        instance: InstanceInfo,
    },
}

impl Source {
    /// Frames fitted into `width` × `height` (0 × 0: the device's size).
    async fn frames(&self, (width, height): (u32, u32)) -> JidrResult<FrameStream> {
        match self {
            Self::Emulator { backend, instance } => {
                backend.screen_frames(instance, width, height).await
            }
        }
    }
}

/// A screen stream that passed `stream.open`'s checks, its capture started.
pub(crate) struct Screen {
    source: Source,
    frames: FrameStream,
    /// The box the frames are fitted into.
    size: (u32, u32),
    fps: u32,
    /// When the stream opened: frames' `captured_ms` count from it.
    opened: Instant,
}

impl std::fmt::Debug for Screen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Screen")
            .field("size", &self.size)
            .field("fps", &self.fps)
            .finish_non_exhaustive()
    }
}

/// What `stream.open`'s result says about a screen stream.
pub(crate) struct ScreenInfo {
    pub(crate) codec: &'static str,
    /// The device's own size, in its natural orientation.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// The Jidr device, kept from auto-hibernating while the stream is open.
    pub(crate) device: Uuid,
}

impl Daemon {
    /// Checks a screen stream's params and starts its capture.
    pub(super) async fn screen_prepare(
        &self,
        p: &StreamOpenParams,
    ) -> JidrResult<(Screen, ScreenInfo)> {
        if p.command.is_some() || p.tty.is_some() || p.rows.is_some() || p.cols.is_some() {
            return Err(JidrError::usage(
                "command, tty, rows and cols are for pipes, not screen streams",
            ));
        }
        let codec = pick_codec(p.codecs.as_deref())?;
        let fps = match p.fps {
            None => SCREEN_FPS_MAX,
            Some(0) => return Err(JidrError::usage("fps must be at least 1")),
            Some(fps) => fps.min(SCREEN_FPS_MAX),
        };
        for (name, side) in [("max_width", p.max_width), ("max_height", p.max_height)] {
            if side == Some(0) {
                return Err(JidrError::usage(format!("{name} must be at least 1")));
            }
        }
        match p.target.as_str() {
            TARGET_EMULATOR => {}
            TARGET_PHYSICAL | TARGET_SIMULATOR => {
                return Err(JidrError::usage(format!(
                    "screen streams of target \"{}\" are not available yet",
                    p.target
                )));
            }
            other => {
                return Err(JidrError::usage(format!(
                    "unknown screen target \"{other}\"; use \"{TARGET_EMULATOR}\", \"{TARGET_PHYSICAL}\" or \"{TARGET_SIMULATOR}\""
                )));
            }
        }
        let device = self.state.device(&p.device).await?;
        let instance = self
            .state
            .instance(device.id)
            .ok_or_else(|| JidrError::not_found("device is not running; start it first"))?;
        self.state.touch(device.id);
        let (width, height) = device_size(&self.state, &device).ok_or_else(|| {
            JidrError::unexpected(format!("couldn't tell {}'s screen size", device.name))
        })?;
        let source = Source::Emulator {
            backend: self.state.backend.clone(),
            instance,
        };
        let size = frame_box(p.max_width, p.max_height, (width, height));
        let frames = source.frames(size).await?;
        Ok((
            Screen {
                source,
                frames,
                size,
                fps,
                opened: Instant::now(),
            },
            ScreenInfo {
                codec,
                width,
                height,
                device: device.id,
            },
        ))
    }
}

/// The first of the client's codecs the daemon produces; `None` is `["jpeg"]`.
fn pick_codec(codecs: Option<&[String]>) -> JidrResult<&'static str> {
    match codecs {
        None => Ok(CODEC_JPEG),
        Some(codecs) if codecs.iter().any(|c| c == CODEC_JPEG) => Ok(CODEC_JPEG),
        Some(_) => Err(JidrError::usage(format!(
            "none of codecs is one this daemon produces; it produces \"{CODEC_JPEG}\""
        ))),
    }
}

/// The device's own size, in its natural orientation: `hw.lcd.width` ×
/// `hw.lcd.height` in its `config.ini` (which `device.edit` changes), else
/// its hardware profile's (GAPS RA-15).
fn device_size(state: &State, device: &Device) -> Option<(u32, u32)> {
    let lcd = state.avds().config(&device.avd).ok().and_then(|c| {
        let side = |key| {
            c.get(key)
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|v| *v > 0)
        };
        Some((side("hw.lcd.width")?, side("hw.lcd.height")?))
    });
    lcd.or_else(|| {
        jidr_sdk::profiles::find(&device.profile)
            .ok()
            .map(|p| (p.width, p.height))
    })
}

/// The box frames are fitted into: the client's `max_width` × `max_height`,
/// a side it leaves out as long as the device's longer side (so only the
/// other one counts), and 0 × 0 (the device's size) when it gives neither.
fn frame_box(max_width: Option<u32>, max_height: Option<u32>, device: (u32, u32)) -> (u32, u32) {
    let long = device.0.max(device.1);
    match (max_width, max_height) {
        (None, None) => (0, 0),
        (w, h) => (w.unwrap_or(long), h.unwrap_or(long)),
    }
}

/// Runs a screen stream until either side ends it or the daemon stops.
pub(super) async fn serve<R: AsyncRead + Unpin>(
    screen: Screen,
    reader: &mut R,
    writer: &mut Writer,
    closing: &mut watch::Receiver<bool>,
) {
    let Screen {
        source,
        mut frames,
        size,
        fps,
        opened,
    } = screen;
    // The newest frame the client has acknowledged (frames start at 1).
    let (acks, mut acked) = watch::channel(0u32);
    let (resize, mut resized) = watch::channel(size);
    // Client to daemon: acks, resizes and input events.
    let up = async {
        loop {
            match read_frame(reader).await {
                Ok(Some(frame)) => match frame.ty {
                    FrameType::Input => match input_event(&frame) {
                        Ok(InputEvent::Ack { seq }) => {
                            acks.send_if_modified(|a| {
                                let newer = seq > *a;
                                if newer {
                                    *a = seq;
                                }
                                newer
                            });
                        }
                        // Touches, keys, text and the wheel don't reach the
                        // device yet; `keyframe` and unknown types are ignored.
                        Ok(_) => {}
                        Err(e) => return End::Invalid(e),
                    },
                    FrameType::Resize => match frame.parse_json::<ScreenResize>() {
                        Ok(r) if r.width > 0 && r.height > 0 => {
                            resize.send_if_modified(|s| {
                                let changed = *s != (r.width, r.height);
                                *s = (r.width, r.height);
                                changed
                            });
                        }
                        _ => {
                            return End::Invalid(
                                "a resize frame needs a width and a height above 0".into(),
                            );
                        }
                    },
                    FrameType::Close => return End::Client,
                    // A screen has no use for data from the client.
                    FrameType::Data => {}
                },
                Ok(None) => return End::Client,
                Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                    return End::Invalid(e.to_string());
                }
                Err(_) => return End::Client,
            }
        }
    };
    // Daemon to client: the newest frame, when the window and the fps cap
    // allow it. A frame in progress is finished before the stream stops (see
    // `race`).
    let (stop, mut stopped) = watch::channel(false);
    let down = async {
        let period = Duration::from_secs(1) / fps;
        let mut newest: Option<(RawFrame, Instant)> = None;
        // The seq of the last frame sent.
        let mut sent = 0u32;
        let mut next_at = Instant::now();
        loop {
            let ready = newest.is_some();
            tokio::select! {
                biased;
                // Not the `Ref` itself: the handlers below await, and it isn't `Send`.
                () = async { let _ = stopped.wait_for(|s| *s).await; } => return End::Client,
                Ok(()) = resized.changed() => {
                    let size = *resized.borrow_and_update();
                    newest = None;
                    frames = match source.frames(size).await {
                        Ok(f) => f,
                        Err(e) => return End::Failed(e.message),
                    };
                }
                item = frames.next() => match item {
                    Some(Ok(frame)) => newest = Some((frame, Instant::now())),
                    Some(Err(e)) => return End::Failed(e.message),
                    // The device stopped.
                    None => return End::Target(None),
                },
                () = may_send(&mut acked, sent, next_at), if ready => {
                    let Some((frame, at)) = newest.take() else {
                        continue;
                    };
                    let started = Instant::now();
                    let quarter = frame.quarter;
                    let limit = MAX_PAYLOAD - SCREEN_HEADER_LEN;
                    let jpeg = match tokio::task::spawn_blocking(move || encode(&frame, limit)).await {
                        Ok(Ok(Some(jpeg))) => jpeg,
                        Ok(Ok(None)) => {
                            tracing::debug!("skipped a screen frame: too small, or over 1 MiB as JPEG");
                            continue;
                        }
                        Ok(Err(e)) => return End::Failed(e.message),
                        Err(e) => return End::Failed(format!("encoding a frame: {e}")),
                    };
                    sent = sent.wrapping_add(1);
                    let header = ScreenFrameHeader {
                        version: 1,
                        flags: FLAG_KEYFRAME,
                        quarter,
                        width: jpeg.width,
                        height: jpeg.height,
                        seq: sent,
                        // Wraps after 49 days.
                        captured_ms: at.saturating_duration_since(opened).as_millis() as u32,
                    };
                    let mut payload = Vec::with_capacity(SCREEN_HEADER_LEN + jpeg.bytes.len());
                    payload.extend_from_slice(&header.encode());
                    payload.extend_from_slice(&jpeg.bytes);
                    if write_frame(writer, FrameType::Data, &payload).await.is_err() {
                        return End::ClientGone;
                    }
                    next_at = started + period;
                }
            }
        }
    };
    let end = race(up, down, stop, closing).await;
    if let Some(end) = end {
        finish(end, writer).await;
    }
}

/// An input frame's event, checked; the error says why the frame is refused.
fn input_event(frame: &Frame) -> Result<InputEvent, String> {
    let event: InputEvent = frame
        .parse_json()
        .map_err(|e| format!("bad input event: {e}"))?;
    event.check().map_err(|e| e.message)?;
    Ok(event)
}

/// Waits until fewer than [`SCREEN_ACK_WINDOW`] frames up to `sent` are
/// unacknowledged, then until `at` (the fps cap).
async fn may_send(acked: &mut watch::Receiver<u32>, sent: u32, at: Instant) {
    let open = acked
        .wait_for(|a| sent.saturating_sub(*a) < SCREEN_ACK_WINDOW)
        .await
        .is_ok();
    if !open {
        // The client side has ended; `race` stops this loop.
        std::future::pending::<()>().await;
    }
    tokio::time::sleep_until(at).await;
}

/// A frame encoded for the wire.
struct Jpeg {
    bytes: Vec<u8>,
    width: u16,
    height: u16,
}

/// Encodes `frame` as JPEG with even sides (an odd side loses its last row
/// or column), at [`SCREEN_JPEG_QUALITY`], then lower by steps down to
/// [`SCREEN_JPEG_QUALITY_MIN`] while it is over `limit` bytes. `None` when it
/// is still over, or the frame is smaller than 2 × 2.
fn encode(frame: &RawFrame, limit: usize) -> JidrResult<Option<Jpeg>> {
    let (w, h) = (frame.width & !1, frame.height & !1);
    let (Ok(width), Ok(height)) = (u16::try_from(w), u16::try_from(h)) else {
        return Err(JidrError::unexpected(format!(
            "a {}x{} frame is too large for a screen stream",
            frame.width, frame.height
        )));
    };
    if width == 0 || height == 0 {
        return Ok(None);
    }
    let (fw, rows, cols) = (frame.width as usize, h as usize, w as usize);
    if frame.rgba.len() < fw * frame.height as usize * 4 {
        return Err(JidrError::unexpected(format!(
            "a {}x{} frame of {} bytes",
            frame.width,
            frame.height,
            frame.rgba.len()
        )));
    }
    let rgba: Cow<'_, [u8]> = if cols == fw {
        Cow::Borrowed(&frame.rgba[..rows * cols * 4])
    } else {
        Cow::Owned(
            frame
                .rgba
                .chunks_exact(fw * 4)
                .take(rows)
                .flat_map(|row| &row[..cols * 4])
                .copied()
                .collect(),
        )
    };
    let mut quality = SCREEN_JPEG_QUALITY;
    loop {
        let mut bytes = Vec::new();
        Encoder::new(&mut bytes, quality)
            .encode(&rgba, width, height, ColorType::Rgba)
            .map_err(|e| JidrError::unexpected(format!("encoding a frame as JPEG: {e}")))?;
        if bytes.len() <= limit {
            return Ok(Some(Jpeg {
                bytes,
                width,
                height,
            }));
        }
        if quality <= SCREEN_JPEG_QUALITY_MIN {
            return Ok(None);
        }
        quality = quality
            .saturating_sub(SCREEN_JPEG_QUALITY_STEP)
            .max(SCREEN_JPEG_QUALITY_MIN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noise, so the JPEG is large.
    fn frame(width: u32, height: u32) -> RawFrame {
        let mut seed = 0x2545_f491_u32;
        let rgba = (0..width * height * 4)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        RawFrame {
            rgba,
            width,
            height,
            quarter: 0,
        }
    }

    fn decode(bytes: &[u8]) -> (usize, usize) {
        let mut d =
            zune_jpeg::JpegDecoder::new(zune_jpeg::zune_core::bytestream::ZCursor::new(bytes));
        d.decode().unwrap();
        d.dimensions().unwrap()
    }

    #[test]
    fn odd_sides_are_cut_to_even_ones() {
        let jpeg = encode(&frame(33, 21), MAX_PAYLOAD).unwrap().unwrap();
        assert_eq!((jpeg.width, jpeg.height), (32, 20));
        assert_eq!(decode(&jpeg.bytes), (32, 20));
        let jpeg = encode(&frame(40, 21), MAX_PAYLOAD).unwrap().unwrap();
        assert_eq!(decode(&jpeg.bytes), (40, 20));
        assert!(encode(&frame(1, 50), MAX_PAYLOAD).unwrap().is_none());
    }

    #[test]
    fn a_frame_over_the_limit_is_encoded_lower_then_skipped() {
        let f = frame(64, 64);
        let best = encode(&f, MAX_PAYLOAD).unwrap().unwrap().bytes.len();
        let lowest = {
            let mut bytes = Vec::new();
            Encoder::new(&mut bytes, SCREEN_JPEG_QUALITY_MIN)
                .encode(&f.rgba, 64, 64, ColorType::Rgba)
                .unwrap();
            bytes.len()
        };
        assert!(lowest < best);
        let lower = encode(&f, best - 1).unwrap().unwrap();
        assert!(lower.bytes.len() < best);
        assert_eq!(decode(&lower.bytes), (64, 64));
        assert!(encode(&f, lowest - 1).unwrap().is_none());
    }

    #[test]
    fn a_short_frame_is_an_error() {
        let mut f = frame(4, 4);
        f.rgba.truncate(10);
        assert!(encode(&f, MAX_PAYLOAD).is_err());
    }

    #[test]
    fn the_box_follows_the_sides_the_client_gives() {
        assert_eq!(frame_box(None, None, (720, 1280)), (0, 0));
        assert_eq!(frame_box(Some(400), None, (720, 1280)), (400, 1280));
        assert_eq!(frame_box(None, Some(300), (1280, 720)), (1280, 300));
        assert_eq!(frame_box(Some(400), Some(300), (720, 1280)), (400, 300));
    }

    #[test]
    fn jpeg_is_the_only_codec() {
        assert_eq!(pick_codec(None).unwrap(), CODEC_JPEG);
        let asked = ["h264".to_string(), "jpeg".to_string()];
        assert_eq!(pick_codec(Some(&asked)).unwrap(), CODEC_JPEG);
        assert!(pick_codec(Some(&["h264".to_string()])).is_err());
        assert!(pick_codec(Some(&[])).is_err());
    }
}
