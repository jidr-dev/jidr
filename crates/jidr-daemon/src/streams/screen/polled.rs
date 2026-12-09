//! Frames of a device with no live screen feed (#140, D53): phones and
//! simulators. A capture (one PNG of the screen) is taken in a loop, at most
//! once a period, decoded, fitted into the stream's box and handed on as a
//! [`Captured`] frame, always upright (the PNG is the screen as shown, so the
//! quarter is 0). A capture that fails is retried after [`RETRY`]: the
//! stream stays open.

use std::future::Future;
use std::time::Duration;

use jidr_backend::RawFrame;
use jidr_core::shot;
use jidr_core::{JidrError, JidrResult};
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_stream::wrappers::ReceiverStream;

use super::{Captured, Frames};

/// How long the loop waits after a failed capture before the next one.
const RETRY: Duration = Duration::from_secs(2);

/// The capture loop of `device` (named in the debug log), its frames fitted
/// into `max` (0 × 0: the screen's size). `first` is a capture already made
/// (at open, to learn the screen's size), used as the first frame; then
/// `capture` starts at most once a `period`. It stops once the frames are
/// dropped.
pub(super) fn frames<C, F>(
    device: String,
    capture: C,
    first: Option<Vec<u8>>,
    period: Duration,
    max: (u32, u32),
) -> Frames
where
    C: Fn() -> F + Send + 'static,
    F: Future<Output = JidrResult<Vec<u8>>> + Send,
{
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        let mut first = first;
        loop {
            let started = Instant::now();
            let png = match first.take() {
                Some(png) => Ok(png),
                None => tokio::select! {
                    () = tx.closed() => return,
                    png = capture() => png,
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
                    tracing::debug!(%device, "screen capture failed, again in 2 s: {e}");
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

/// The size of a capture, `unexpected` when it has none (`device` names it).
pub(super) fn size(png: &[u8], device: &str) -> JidrResult<(u32, u32)> {
    shot::png_size(png)
        .filter(|(w, h)| *w > 0 && *h > 0)
        .ok_or_else(|| JidrError::unexpected(format!("{device}'s screen capture has no size")))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, width, height);
            enc.set_color(png::ColorType::Rgb);
            let mut wr = enc.write_header().unwrap();
            wr.write_image_data(&vec![90u8; (width * height * 3) as usize])
                .unwrap();
        }
        png
    }

    #[test]
    fn screen_polled_captures_are_fitted_and_keep_the_screen_size() {
        let png = png(40, 80);
        let c = captured(&png, (20, 1000)).unwrap();
        assert_eq!(
            (c.frame.width, c.frame.height, c.frame.quarter),
            (20, 40, 0)
        );
        assert_eq!(c.frame.rgba.len(), 20 * 40 * 4);
        assert_eq!(c.device, (40, 80));
        assert_eq!(captured(&png, (0, 0)).unwrap().frame.width, 40);
        assert!(captured(b"\x89PNG broken", (0, 0)).is_err());
        assert_eq!(size(&png, "S1").unwrap(), (40, 80));
        assert!(size(b"\x89PNG broken", "S1").is_err());
    }
}
