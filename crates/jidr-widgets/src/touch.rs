//! Touch input, text and the UI tree of a running emulator, through the
//! daemon (D53): what MCP and the CLI used to do with the device's adb
//! themselves. Coordinates are screen pixels with the current rotation
//! applied (`input.screen`), as `physical.tap` and `simulator.tap` take.
//! Taps, swipes and text go through `adb shell input`, which waits until the
//! event is delivered (gRPC `sendKey` text was flaky in the agent tests).

use std::time::Duration;

use jidr_core::provider::{CallCtx, CommandSpec, DeviceParams, parse_params};
use jidr_core::{JidrError, JidrResult};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::device::target;

/// One `input` or `wm` call.
const QUICK: Duration = Duration::from_secs(30);
/// `uiautomator dump` can take a while on a busy screen.
const DUMP: Duration = Duration::from_secs(60);
/// Where `ui.dump` writes on the device before reading it back.
const DUMP_FILE: &str = "/sdcard/jidr_ui.xml";

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TapParams {
    pub device: String,
    /// Screen pixels from the left.
    pub x: u32,
    /// Screen pixels from the top.
    pub y: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SwipeParams {
    pub device: String,
    pub x1: u32,
    pub y1: u32,
    pub x2: u32,
    pub y2: u32,
    /// How long the swipe takes (default 300 ms).
    #[serde(default)]
    pub duration_ms: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextParams {
    pub device: String,
    /// Printable ASCII (`adb shell input text`); set other text with
    /// `clipboard.set` and paste it.
    pub text: String,
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec::new::<TapParams>("input.tap", "Tap the screen (screen pixels)"),
        CommandSpec::new::<SwipeParams>("input.swipe", "Swipe on the screen (screen pixels)"),
        CommandSpec::new::<TextParams>("input.text", "Type text into the focused field"),
        CommandSpec::new::<DeviceParams>(
            "input.screen",
            "The screen size in pixels with the current rotation applied: the space input.tap and input.swipe use",
        ),
        CommandSpec::new::<DeviceParams>("ui.dump", "The UI hierarchy as uiautomator XML"),
    ]
}

/// Whether `input.text` can type it.
pub fn typeable(text: &str) -> bool {
    text.chars().all(|c| c.is_ascii() && !c.is_ascii_control())
}

pub async fn call(ctx: &CallCtx, method: &str, params: Value) -> JidrResult<Value> {
    match method {
        "input.tap" => {
            let p: TapParams = parse_params(params)?;
            let adb = target(ctx, &p.device).await?.adb().with_timeout(QUICK);
            adb.shell(&format!("input tap {} {}", p.x, p.y)).await?;
            Ok(json!({ "tapped": [p.x, p.y] }))
        }
        "input.swipe" => {
            let p: SwipeParams = parse_params(params)?;
            let ms = p.duration_ms.unwrap_or(300).clamp(1, 10_000);
            let adb = target(ctx, &p.device).await?.adb().with_timeout(QUICK);
            adb.shell(&format!(
                "input swipe {} {} {} {} {ms}",
                p.x1, p.y1, p.x2, p.y2
            ))
            .await?;
            Ok(json!({ "swiped": [p.x1, p.y1, p.x2, p.y2], "duration_ms": ms }))
        }
        "input.text" => {
            let p: TextParams = parse_params(params)?;
            if !typeable(&p.text) {
                return Err(JidrError::usage(
                    "input.text types printable ASCII only (adb input text); set other text with clipboard.set and paste it",
                ));
            }
            let adb = target(ctx, &p.device).await?.adb().with_timeout(QUICK);
            if !p.text.is_empty() {
                adb.shell(&jidr_adb::input_text_command(&p.text)).await?;
            }
            Ok(json!({ "typed": p.text.chars().count() }))
        }
        "input.screen" => {
            let p: DeviceParams = parse_params(params)?;
            let adb = target(ctx, &p.device).await?.adb().with_timeout(QUICK);
            let (w, h) = adb.screen_size().await?;
            Ok(json!({ "width": w, "height": h }))
        }
        "ui.dump" => {
            let p: DeviceParams = parse_params(params)?;
            let adb = target(ctx, &p.device).await?.adb().with_timeout(DUMP);
            Ok(json!({ "xml": adb.ui_dump(DUMP_FILE).await? }))
        }
        _ => Err(JidrError::usage(format!("unknown method {method}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_printable_ascii_is_typeable() {
        assert!(typeable("hello world 123 !?"));
        assert!(typeable(""));
        assert!(!typeable("héllo"));
        assert!(!typeable("line\nbreak"));
        assert!(!typeable("مرحبا"));
    }

    #[test]
    fn commands_are_listed() {
        let ids: Vec<_> = specs().into_iter().map(|s| s.id).collect();
        assert_eq!(
            ids,
            [
                "input.tap",
                "input.swipe",
                "input.text",
                "input.screen",
                "ui.dump"
            ]
        );
    }
}
