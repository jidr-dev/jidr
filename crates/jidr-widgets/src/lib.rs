//! `CommandProvider` for sensors, phone, network, dev tools, screenshots,
//! recording, microphone injection, snapshots, game controllers,
//! fingerprint scenarios and touch input (plan Phases 8a, 8b, 10a, 10b;
//! #70, #23, #22; D53). Registered in the daemon by Stream A through
//! [`provider`] (gap A1). Apache-2.0, no Slint.

use std::sync::Arc;

use async_trait::async_trait;
use jidr_core::provider::{CallCtx, CommandProvider, CommandSpec};
use jidr_core::{Device, JidrError, JidrResult};
use serde_json::Value;

pub mod apk;
pub mod apps;
pub mod audio;
pub mod battery;
pub mod device;
pub mod devtools;
pub mod extras;
pub mod fingerprint;
pub mod gamepad;
pub mod gps;
pub mod identity;
pub mod media;
pub mod network;
pub mod phone;
pub mod running;
pub mod sensors;
pub mod snapshots;
pub mod touch;

/// The widgets provider, ready to register with the daemon.
pub fn provider() -> Arc<dyn CommandProvider> {
    Arc::new(WidgetsProvider::default())
}

#[derive(Debug, Default)]
pub struct WidgetsProvider {
    routes: gps::Routes,
    recordings: media::Recordings,
    injections: audio::Injections,
    pads: gamepad::Pads,
}

#[async_trait]
impl CommandProvider for WidgetsProvider {
    fn name(&self) -> &str {
        "widgets"
    }

    fn commands(&self) -> Vec<CommandSpec> {
        let mut v = Vec::new();
        v.extend(apps::specs());
        v.extend(audio::specs());
        v.extend(battery::specs());
        v.extend(sensors::specs());
        v.extend(network::specs());
        v.extend(phone::specs());
        v.extend(devtools::specs());
        v.extend(extras::specs());
        v.extend(fingerprint::specs());
        v.extend(gamepad::specs());
        v.extend(gps::specs());
        v.extend(identity::specs());
        v.extend(media::specs());
        v.extend(snapshots::specs());
        v.extend(touch::specs());
        v
    }

    async fn call(&self, ctx: &CallCtx, method: &str, params: Value) -> JidrResult<Value> {
        match method.split('.').next().unwrap_or_default() {
            "app" => apps::call(ctx, method, params).await,
            "audio" => audio::call(ctx, &self.injections, method, params).await,
            "battery" => battery::call(ctx, method, params).await,
            "sensor" => sensors::call(ctx, method, params).await,
            "network" => network::call(ctx, method, params).await,
            "phone" => phone::call(ctx, method, params).await,
            "key" | "dev" | "clipboard" => devtools::call(ctx, method, params).await,
            "fingerprint" if method == "fingerprint.scenario" => {
                fingerprint::call(ctx, params).await
            }
            "fingerprint" | "camera" => extras::call(ctx, method, params).await,
            "gps" => gps::call(ctx, &self.routes, method, params).await,
            "input" if method.starts_with("input.gamepad.") => {
                gamepad::call(ctx, &self.pads, method, params).await
            }
            "input" | "ui" => touch::call(ctx, method, params).await,
            "identity" => identity::call(ctx, method, params).await,
            "media" => media::call(ctx, &self.recordings, method, params).await,
            "snapshot" => snapshots::call(ctx, method, params).await,
            _ => Err(JidrError::usage(format!("unknown method {method}"))),
        }
    }

    /// Re-applies the device's stored packet loss and bad DNS (#17). Runs
    /// after the root provider's hook, which restores `adb root`.
    async fn on_booted(&self, ctx: &CallCtx, device: &Device) -> JidrResult<()> {
        network::shaping::on_booted(ctx, device).await
    }
}
