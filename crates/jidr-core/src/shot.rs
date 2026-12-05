//! Screenshots returned in a command's answer (`inline: true`) instead of
//! a file on the daemon's machine (D53), shared by `media.screenshot`,
//! `physical.screenshot` and `simulator.screenshot`.

use base64::Engine;
use serde_json::{Value, json};

use crate::{JidrError, JidrResult};

/// The largest PNG a command returns inline: 3 MiB, about 4 MiB once
/// base64-encoded, the protocol's line limit.
pub const INLINE_MAX_BYTES: usize = 3 * 1024 * 1024;

/// The smallest `max_size` a screenshot command takes.
pub const MIN_MAX_SIZE: u32 = 16;

/// Checks the shared screenshot params: `inline` and `path` exclude each
/// other, and `max_size` is at least [`MIN_MAX_SIZE`].
pub fn check_params(inline: bool, has_path: bool, max_size: Option<u32>) -> JidrResult<()> {
    if inline && has_path {
        return Err(JidrError::usage(
            "inline returns the PNG in the answer; leave out path",
        ));
    }
    if max_size.is_some_and(|m| m < MIN_MAX_SIZE) {
        return Err(JidrError::usage(format!(
            "max_size must be at least {MIN_MAX_SIZE}"
        )));
    }
    Ok(())
}

/// The answer of an inline screenshot: `{png, width, height, screen?}`,
/// `png` base64, `screen` the screen's own size in pixels when the image was
/// scaled down. `usage` when the PNG is too large to send.
pub fn inline_answer(png: &[u8], screen: Option<(u32, u32)>) -> JidrResult<Value> {
    if png.len() > INLINE_MAX_BYTES {
        return Err(JidrError::usage(format!(
            "the screenshot is {} KB, more than an answer can carry ({} KB); pass max_size",
            png.len() / 1024,
            INLINE_MAX_BYTES / 1024
        )));
    }
    let (w, h) = png_size(png).unwrap_or((0, 0));
    let mut v = json!({
        "png": base64::engine::general_purpose::STANDARD.encode(png),
        "width": w,
        "height": h,
    });
    if let Some((sw, sh)) = screen {
        v["screen"] = json!({ "width": sw, "height": sh });
    }
    Ok(v)
}

/// Width and height from a PNG's IHDR chunk.
pub fn png_size(png: &[u8]) -> Option<(u32, u32)> {
    if png.get(..8)? != b"\x89PNG\r\n\x1a\n" || png.get(12..16)? != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(png.get(16..20)?.try_into().ok()?);
    let h = u32::from_be_bytes(png.get(20..24)?.try_into().ok()?);
    Some((w, h))
}

/// Scales a PNG down to fit a `max`×`max` box (box filter), as the
/// emulator does for its gRPC screenshots; returns (png, width, height).
/// Smaller images come back as they are.
pub fn fit_png(png: &[u8], max: u32) -> JidrResult<(Vec<u8>, u32, u32)> {
    let bad = |e: &dyn std::fmt::Display| JidrError::unexpected(format!("screenshot PNG: {e}"));
    let mut dec = png::Decoder::new(std::io::Cursor::new(png));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info().map_err(|e| bad(&e))?;
    let mut buf = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or_else(|| bad(&"too large"))?
    ];
    let info = reader.next_frame(&mut buf).map_err(|e| bad(&e))?;
    let (w, h) = (info.width, info.height);
    let channels = info.color_type.samples();
    let k = (f64::from(max) / f64::from(w.max(h).max(1))).min(1.0);
    if k >= 1.0 {
        return Ok((png.to_vec(), w, h));
    }
    let (nw, nh) = (
        ((f64::from(w) * k).round() as u32).max(1),
        ((f64::from(h) * k).round() as u32).max(1),
    );
    let mut out = Vec::with_capacity((nw * nh * 3) as usize);
    for y in 0..nh {
        let (y0, y1) = (y * h / nh, ((y + 1) * h / nh).max(y * h / nh + 1));
        for x in 0..nw {
            let (x0, x1) = (x * w / nw, ((x + 1) * w / nw).max(x * w / nw + 1));
            let mut sum = [0u32; 3];
            let mut n = 0;
            for sy in y0..y1.min(h) {
                for sx in x0..x1.min(w) {
                    let i = (sy * w + sx) as usize * channels;
                    for (c, s) in sum.iter_mut().enumerate() {
                        // Grey images repeat their one channel.
                        *s += u32::from(buf.get(i + c.min(channels - 1)).copied().unwrap_or(0));
                    }
                    n += 1;
                }
            }
            out.extend(sum.iter().map(|s| (s / n.max(1)) as u8));
        }
    }
    let mut png_out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_out, nw, nh);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc.write_header().map_err(|e| bad(&e))?;
        wr.write_image_data(&out).map_err(|e| bad(&e))?;
    }
    Ok((png_out, nw, nh))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba_png(w: u32, h: u32) -> Vec<u8> {
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, w, h);
            enc.set_color(png::ColorType::Rgba);
            let mut wr = enc.write_header().unwrap();
            wr.write_image_data(&vec![200u8; (w * h * 4) as usize])
                .unwrap();
        }
        png
    }

    #[test]
    fn screenshots_are_fitted_in_the_box() {
        let png = rgba_png(40, 100);
        let (out, w, h) = fit_png(&png, 50).unwrap();
        assert_eq!((w, h), (20, 50));
        assert_eq!(png_size(&out), Some((20, 50)));
        let (same, w, h) = fit_png(&png, 1024).unwrap();
        assert_eq!(
            (w, h, same == png),
            (40, 100, true),
            "small screens stay as they are"
        );
    }

    #[test]
    fn png_header() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend(461u32.to_be_bytes());
        png.extend(1024u32.to_be_bytes());
        assert_eq!(png_size(&png), Some((461, 1024)));
        assert_eq!(png_size(b"GIF89a"), None);
    }

    #[test]
    fn inline_answers_carry_base64_and_sizes() {
        let png = rgba_png(4, 8);
        let v = inline_answer(&png, Some((1080, 2400))).unwrap();
        assert_eq!(v["width"], 4);
        assert_eq!(v["height"], 8);
        assert_eq!(v["screen"], json!({ "width": 1080, "height": 2400 }));
        let back = base64::engine::general_purpose::STANDARD
            .decode(v["png"].as_str().unwrap())
            .unwrap();
        assert_eq!(back, png);
        assert!(inline_answer(&png, None).unwrap().get("screen").is_none());
    }

    #[test]
    fn inline_answers_have_a_size_limit() {
        let big = vec![0u8; INLINE_MAX_BYTES + 1];
        let e = inline_answer(&big, None).unwrap_err();
        assert_eq!(e.code, crate::ErrorCode::Usage);
        assert!(e.message.contains("max_size"), "{}", e.message);
    }

    #[test]
    fn shared_params_are_checked() {
        assert!(check_params(false, true, None).is_ok());
        assert!(check_params(true, false, Some(1024)).is_ok());
        assert_eq!(
            check_params(true, true, None).unwrap_err().code,
            crate::ErrorCode::Usage
        );
        assert_eq!(
            check_params(false, false, Some(8)).unwrap_err().code,
            crate::ErrorCode::Usage
        );
    }
}
