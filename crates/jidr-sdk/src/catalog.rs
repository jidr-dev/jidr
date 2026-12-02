//! The system-image catalog shown to users: remote listings merged with what
//! is installed, filtered to the host ABI and the supported API range (D23).
//! Minor versions (`android-36.1`, `android-37.0`) and 16 KB page-size tags
//! (`google_apis_ps16k`) are listed like any image; previews (`-betaN`) and
//! SDK-extension builds (`-extN`) aren't (#123).

use std::collections::BTreeMap;

use jidr_core::{ImageRef, Support, SystemImage};

use crate::repo::Repository;
use crate::sdk::{Sdk, SdkSet};

#[derive(Debug, Clone)]
pub struct CatalogFilter {
    /// Only images with this ABI (the host ABI by default).
    pub abi: String,
    /// Include API 28 (best effort).
    pub include_best_effort: bool,
    /// Highest channel to include (0 = stable).
    pub max_channel: u32,
}

impl Default for CatalogFilter {
    fn default() -> Self {
        Self {
            abi: crate::host::host_abi().to_string(),
            include_best_effort: true,
            max_channel: 0,
        }
    }
}

impl CatalogFilter {
    fn accepts(&self, image: &ImageRef) -> bool {
        image.abi == self.abi
            && match image.support() {
                Support::Supported => true,
                Support::BestEffort => self.include_best_effort,
                Support::Unsupported => false,
            }
    }
}

/// Builds the catalog. `repo` may be empty (offline): installed images still show.
pub fn image_catalog(repo: &Repository, sdks: &SdkSet, filter: &CatalogFilter) -> Vec<SystemImage> {
    let mut by_ref: BTreeMap<ImageRef, SystemImage> = BTreeMap::new();
    for pkg in repo
        .packages
        .iter()
        .filter(|p| p.channel <= filter.max_channel)
    {
        let Some(image) = &pkg.image else { continue };
        if !filter.accepts(image) {
            continue;
        }
        let newer = by_ref.get(image).is_none_or(|cur| {
            crate::repo::Revision::parse(&cur.revision).is_none_or(|r| pkg.revision > r)
        });
        if newer {
            by_ref.insert(
                image.clone(),
                SystemImage {
                    image: image.clone(),
                    display: pkg.display.clone(),
                    revision: pkg.revision.to_string(),
                    support: image.support(),
                    size: pkg.archive_for_host().map(|a| a.size).unwrap_or(0),
                    license: pkg.license.clone(),
                    installed_in: None,
                    pristine_ramdisk_sha256: None,
                },
            );
        }
    }
    // Installed images, including ones no longer listed remotely.
    for sdk in std::iter::once(&sdks.private).chain(sdks.studio.as_ref()) {
        for image in sdk
            .installed_images()
            .into_iter()
            .filter(|i| filter.accepts(i))
        {
            let entry = by_ref.entry(image.clone()).or_insert_with(|| SystemImage {
                display: format!("Android API {} ({})", image.version(), image.tag),
                revision: String::new(),
                support: image.support(),
                size: 0,
                license: None,
                installed_in: None,
                pristine_ramdisk_sha256: None,
                image,
            });
            if entry.installed_in.is_none() {
                entry.installed_in = Some(sdk.root.clone());
                // G14: the SDK's ramdisk is never modified (the root engine
                // patches a per-device copy), so this is the pristine hash.
                entry.pristine_ramdisk_sha256 = ramdisk_sha256(sdk, &entry.image);
            }
        }
    }
    by_ref.into_values().rev().collect()
}

/// SHA-256 of `ramdisk.img` in `sdk`'s copy of `image`.
fn ramdisk_sha256(sdk: &Sdk, image: &ImageRef) -> Option<String> {
    crate::cache::sha256_file(&sdk.image_dir(image).join("ramdisk.img")).ok()
}

/// SHA-256 of the unmodified `ramdisk.img` of `image`, from the SDK that
/// holds it (private first, like a launch), or `None` when it isn't
/// installed (gap G14).
pub fn pristine_ramdisk_sha256(sdks: &SdkSet, image: &ImageRef) -> Option<String> {
    sdks.find_image(image)
        .and_then(|sdk| ramdisk_sha256(sdk, image))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sdk::Sdk;
    use jidr_core::JidrPaths;

    const XML: &str = r#"<r>
      <remotePackage path="system-images;android-35;google_apis;arm64-v8a"><revision><major>3</major></revision><archives/></remotePackage>
      <remotePackage path="system-images;android-35;google_apis;arm64-v8a"><revision><major>5</major></revision><archives/></remotePackage>
      <remotePackage path="system-images;android-35;google_apis;x86_64"><revision><major>5</major></revision><archives/></remotePackage>
      <remotePackage path="system-images;android-27;google_apis;arm64-v8a"><revision><major>1</major></revision><archives/></remotePackage>
      <remotePackage path="system-images;android-28;default;arm64-v8a"><revision><major>1</major></revision><archives/></remotePackage>
      <remotePackage path="system-images;android-36;google_apis;arm64-v8a"><revision><major>1</major></revision><channelRef ref="channel-2"/><archives/></remotePackage>
    </r>"#;

    #[test]
    fn filters_abi_api_channel_and_keeps_latest() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::parse(XML, "file:///x.xml").unwrap();
        let sdks = SdkSet {
            private: Sdk::private(&JidrPaths::under(dir.path())),
            studio: None,
        };
        let filter = CatalogFilter {
            abi: "arm64-v8a".into(),
            include_best_effort: true,
            max_channel: 0,
        };
        let cat = image_catalog(&repo, &sdks, &filter);
        let ids: Vec<(u32, &str)> = cat
            .iter()
            .map(|i| (i.image.api, i.revision.as_str()))
            .collect();
        assert_eq!(ids, vec![(35, "5.0.0"), (28, "1.0.0")]);

        let strict = CatalogFilter {
            include_best_effort: false,
            ..filter
        };
        assert_eq!(image_catalog(&repo, &sdks, &strict).len(), 1);
    }

    #[test]
    fn installed_images_show_offline() {
        let dir = tempfile::tempdir().unwrap();
        let studio = dir.path().join("studio");
        let img = ImageRef::new(31, "google_apis", "arm64-v8a");
        let d = studio.join(img.sysdir());
        std::fs::create_dir_all(&d).unwrap();
        for f in ["source.properties", "system.img", "ramdisk.img"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        let sdks = SdkSet {
            private: Sdk::private(&JidrPaths::under(dir.path().join("j"))),
            studio: Some(Sdk::read_only(&studio)),
        };
        let filter = CatalogFilter {
            abi: "arm64-v8a".into(),
            ..Default::default()
        };
        let cat = image_catalog(&Repository::default(), &sdks, &filter);
        assert_eq!(cat.len(), 1);
        assert_eq!(cat[0].installed_in.as_deref(), Some(studio.as_path()));
        // G14: the SDK's unmodified ramdisk.img ("x").
        assert_eq!(
            cat[0].pristine_ramdisk_sha256.as_deref(),
            Some("2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881")
        );
        assert_eq!(
            pristine_ramdisk_sha256(&sdks, &img).as_deref(),
            Some("2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881")
        );
        let missing = ImageRef { api: 30, ..img };
        assert_eq!(pristine_ramdisk_sha256(&sdks, &missing), None);
    }

    /// Regression (#123): Android 16 QPR2 (`android-36.1`) and Android 17
    /// (`android-37.0`) were dropped from the catalog. Package names as in
    /// Google's arm64 listings.
    #[test]
    fn keeps_minor_versions_and_drops_previews() {
        let pkg = |p: &str| {
            format!(
                r#"<remotePackage path="system-images;android-{p};arm64-v8a"><revision><major>1</major></revision><archives/></remotePackage>"#
            )
        };
        let xml = format!(
            "<r>{}</r>",
            [
                "36;google_apis",
                "36.1;google_apis",
                "36.1;google_apis_ps16k",
                "36-ext19;google_apis",
                "37.0;google_apis",
                "37.0;default",
                "37.1;google_apis_playstore_ps16k",
                "37.2;google_apis_ps16k",
                "37.2-beta3;google_apis_ps16k",
                "38.0;google_apis",
            ]
            .map(pkg)
            .join("")
        );
        let repo = Repository::parse(&xml, "file:///x.xml").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let sdks = SdkSet {
            private: Sdk::private(&JidrPaths::under(dir.path())),
            studio: None,
        };
        let filter = CatalogFilter {
            abi: "arm64-v8a".into(),
            include_best_effort: true,
            max_channel: 0,
        };
        let cat = image_catalog(&repo, &sdks, &filter);
        let listed: Vec<String> = cat
            .iter()
            .map(|i| format!("{};{}", i.image.version(), i.image.tag))
            .collect();
        assert_eq!(
            listed,
            [
                "37.2;google_apis_ps16k",
                "37.1;google_apis_playstore_ps16k",
                "37.0;google_apis",
                "37.0;default",
                "36.1;google_apis_ps16k",
                "36.1;google_apis",
                "36;google_apis",
            ]
        );
        assert!(cat.iter().all(|i| i.support == Support::Supported));
        // An installed preview isn't offered either.
        let beta = ImageRef::with_version("37.2-beta3", "google_apis_ps16k", "arm64-v8a").unwrap();
        let d = sdks.private.image_dir(&beta);
        std::fs::create_dir_all(&d).unwrap();
        for f in ["source.properties", "system.img", "ramdisk.img"] {
            std::fs::write(d.join(f), b"x").unwrap();
        }
        assert_eq!(sdks.private.installed_images(), [beta]);
        assert_eq!(image_catalog(&Repository::default(), &sdks, &filter), []);
    }
}
