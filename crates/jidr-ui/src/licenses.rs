//! Google's SDK licenses before a download (D8): which packages a download
//! fetches, which licenses they still need, and accepting them. Shared by the
//! setup window and the New Device sheet (#120), so both ask for every
//! license the daemon's install will check.

use std::sync::Arc;

use jidr_core::{JidrError, JidrResult};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::bridge::Bridge;

/// The emulator and platform tools, fetched when no SDK has them yet.
pub const TOOLS: [&str; 2] = ["emulator", "platform-tools"];

/// One license still to accept (`sdk.licenses`).
#[derive(Debug, Clone, Deserialize)]
pub struct PendingLicense {
    pub id: String,
    pub sha256: String,
    pub text: String,
    #[serde(default)]
    pub packages: Vec<String>,
}

/// Every package an install fetches: the same list `image.install` builds
/// (the tools when no SDK has them, then the image), so the licenses asked
/// for are all the licenses it checks. Never empty: with nothing else to
/// fetch it is the tools (`sdk.install`).
pub fn install_packages(needs_tools: bool, image: Option<&str>) -> Vec<String> {
    let mut p: Vec<String> = Vec::new();
    if needs_tools {
        p.extend(TOOLS.map(String::from));
    }
    p.extend(image.map(String::from));
    if p.is_empty() {
        p.extend(TOOLS.map(String::from));
    }
    p
}

/// `sdk.status` reports no SDK with the emulator, so an install fetches it.
pub fn needs_tools(status: &Value) -> bool {
    status.get("tools_sdk").is_none_or(Value::is_null)
}

/// Parses an `sdk.licenses` result.
pub fn parse(v: Value) -> JidrResult<Vec<PendingLicense>> {
    serde_json::from_value(v).map_err(|e| JidrError::unexpected(e.to_string()))
}

/// Licenses the daemon still wants, from an install's "accept these licenses
/// first" error (`pending_licenses` in its data).
pub fn from_error(e: &JidrError) -> Vec<PendingLicense> {
    e.data
        .as_ref()
        .and_then(|d| d.get("pending_licenses"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default()
}

/// The heading over the license text (the first license's name).
pub fn title(lics: &[PendingLicense]) -> String {
    match lics.first().map(|l| l.id.as_str()) {
        Some("android-sdk-license") => "Android Software Development Kit License Agreement".into(),
        Some("android-sdk-preview-license") => "Android SDK Preview License Agreement".into(),
        Some(other) => other.replace('-', " "),
        None => String::new(),
    }
}

/// Every license's text, unchanged, one after the other.
pub fn text(lics: &[PendingLicense]) -> String {
    lics.iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Records consent for each license (by the hash the user was shown), in
/// order, then calls `done` on the IO thread: the first error, or `Ok`.
pub fn accept_all(
    bridge: Arc<Bridge>,
    lics: Vec<PendingLicense>,
    done: impl FnOnce(JidrResult<()>) + Send + 'static,
) {
    let b = bridge.clone();
    bridge.handle().spawn(async move {
        for l in &lics {
            let (tx, rx) = tokio::sync::oneshot::channel();
            b.call(
                "sdk.accept_license",
                json!({ "id": l.id, "sha256": l.sha256 }),
                move |r| {
                    let _ = tx.send(r);
                },
            );
            match rx.await {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => return done(Err(e)),
                Err(_) => return done(Err(JidrError::unexpected("not connected to the daemon"))),
            }
        }
        done(Ok(()));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: &str = "system-images;android-36;default;arm64-v8a";

    // #120: licenses were asked for the image alone while the install also
    // fetched the emulator and platform tools, so it failed on every retry.
    #[test]
    fn packages_are_everything_the_install_fetches() {
        assert_eq!(
            install_packages(true, Some(IMAGE)),
            ["emulator", "platform-tools", IMAGE]
        );
        assert_eq!(install_packages(false, Some(IMAGE)), [IMAGE]);
        assert_eq!(install_packages(true, None), TOOLS);
        assert_eq!(install_packages(false, None), TOOLS);
    }

    #[test]
    fn tools_are_needed_only_without_an_sdk_that_has_them() {
        assert!(needs_tools(&json!({ "tools_sdk": null })));
        assert!(needs_tools(&json!({})));
        assert!(!needs_tools(&json!({ "tools_sdk": "/sdk" })));
    }

    #[test]
    fn install_error_hands_back_the_pending_licenses() {
        let e = JidrError::sdk("accept these licenses first: b").with_data(json!({
            "pending_licenses": [
                { "id": "b", "sha256": "h", "text": "t", "packages": ["emulator"] }
            ]
        }));
        let pending = from_error(&e);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "b");
        assert!(from_error(&JidrError::sdk("disk full")).is_empty());
    }

    #[test]
    fn shows_every_license_text_under_the_first_ones_name() {
        let lic = |id: &str, text: &str| PendingLicense {
            id: id.into(),
            sha256: "h".into(),
            text: text.into(),
            packages: vec![],
        };
        let lics = [
            lic("android-sdk-license", "one"),
            lic("android-sdk-arm-dbt-license", "two"),
        ];
        assert_eq!(
            title(&lics),
            "Android Software Development Kit License Agreement"
        );
        assert_eq!(text(&lics), "one\n\ntwo");
        assert_eq!(title(&lics[1..]), "android sdk arm dbt license");
        assert_eq!(title(&[]), "");
    }
}
