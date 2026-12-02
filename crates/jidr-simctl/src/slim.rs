//! Slim simulators (D51): the launchd services a test simulator doesn't
//! need, turned off so one Mac runs more simulators.
//!
//! The allowlist and its categories are ported from simslim
//! (<https://github.com/MobAI-App/simslim>, `profiles.go`), Copyright (c) 2026
//! Interlap, MIT License; see `NOTICE` and `docs/clean-room.md`. Only the
//! public method is used: `simctl spawn <udid> launchctl disable
//! system/<label>`, a reboot, then `launchctl print-disabled` to check.

use std::collections::BTreeSet;

/// A group of launchd labels with one purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Category {
    pub id: &'static str,
    pub labels: &'static [&'static str],
}

/// Every label slimming may touch, by category. A label can sit in more
/// than one category (simslim lists it under each feature that needs it).
/// simslim's always-enabled services (`gamed` for XCUITest launches,
/// `sharingd` for share sheets, `assistantd` for dictation) aren't here.
pub const CATEGORIES: &[Category] = &[
    Category {
        id: "widgets",
        labels: &[
            "com.apple.PosterBoard",
            "com.apple.chronod",
            "com.apple.liveactivitiesd",
            "com.apple.navd",
        ],
    },
    Category {
        id: "siri",
        labels: &[
            "com.apple.assistant_cdmd",
            "com.apple.assistant_service",
            "com.apple.siriactionsd",
            "com.apple.siriinferenced",
            "com.apple.siriknowledged",
            "com.apple.sirittsd",
            "com.apple.siri.context.service",
            "com.apple.siri.acousticsignature",
            "com.apple.corespeechd",
            "com.apple.voiced",
            "com.apple.voicebankingd",
            "com.apple.speechmodeltrainingd",
            "com.apple.intelligenceplatformd",
            "com.apple.intelligencecontextd",
            "com.apple.intelligenceflowd",
            "com.apple.intelligencetasksd",
            "com.apple.generativeexperiencesd",
            "com.apple.knowledgeconstructiond",
            "com.apple.naturallanguaged",
            "com.apple.textunderstandingd",
            "com.apple.modelcatalogd",
            "com.apple.modelmanagerd",
            "com.apple.mlhostd",
            "com.apple.mlruntimed",
            "com.apple.suggestd",
            "com.apple.parsecd",
            "com.apple.parsec-fbf",
            "com.apple.proactiveeventtrackerd",
        ],
    },
    Category {
        id: "search",
        labels: &[
            "com.apple.searchd",
            "com.apple.searchtoold",
            "com.apple.spotlightknowledged",
            "com.apple.spotlightknowledged.updater",
            "com.apple.corespotlightservice",
        ],
    },
    Category {
        id: "icloud",
        labels: &[
            "com.apple.appleaccountd",
            "com.apple.appleaccounttransparencyd",
            "com.apple.appleidsetupd",
            "com.apple.akd",
            "com.apple.amsaccountsd",
            "com.apple.amsengagementd",
            "com.apple.amsondevicestoraged",
            "com.apple.cloudd",
            "com.apple.cloudphotod",
            "com.apple.ckdiscretionaryd",
            "com.apple.cloudsettingssyncagent",
            "com.apple.bird",
            "com.apple.syncdefaultsd",
            "com.apple.cdpd",
            "com.apple.sosd",
            "com.apple.SecureBackupDaemon",
            "com.apple.TrustedPeersHelper",
            "com.apple.protectedcloudstorage.protectedcloudkeysyncing",
            "com.apple.icloudmailagent",
            "com.apple.icloudsubscriptionoptimizerd",
            "com.apple.communicationtrustd",
        ],
    },
    Category {
        id: "store",
        labels: &[
            "com.apple.appstored",
            "com.apple.appstorecomponentsd",
            "com.apple.apsd",
            "com.apple.itunescloudd",
            "com.apple.itunesstored",
            "com.apple.storekitd",
            "com.apple.amsaccountsd",
            "com.apple.amsengagementd",
            "com.apple.amsondevicestoraged",
            "com.apple.passd",
            "com.apple.financed",
            "com.apple.videosubscriptionsd",
            "com.apple.assetsubscriptiond",
            "com.apple.musicd",
        ],
    },
    Category {
        id: "pim",
        labels: &[
            "com.apple.email.maild",
            "com.apple.exchangesyncd",
            "com.apple.dataaccess.dataaccessd",
            "com.apple.calaccessd",
            "com.apple.remindd",
            "com.apple.contactsd",
            "com.apple.contacts.postersyncd",
            "com.apple.peopled",
        ],
    },
    Category {
        id: "web",
        labels: &[
            "com.apple.SafariBookmarksSyncAgent",
            "com.apple.Safari.History",
            "com.apple.Safari.passwordbreachd",
            "com.apple.Safari.SafeBrowsing.Service",
            "com.apple.safarifetcherd",
            "com.apple.WebBookmarks.webbookmarksd",
            "com.apple.webkit.adattributiond",
            "com.apple.webkit.webpushd",
            "com.apple.webprivacyd",
            "com.apple.swcd",
        ],
    },
    Category {
        id: "family",
        labels: &[
            "com.apple.familycircled",
            "com.apple.FamilyControlsAgent",
            "com.apple.familynotification",
            "com.apple.askpermissiond",
            "com.apple.asktod",
            "com.apple.ScreenTimeAgent",
            "com.apple.ScreenTimeSettingsAgent",
            "com.apple.UsageTrackingAgent",
        ],
    },
    Category {
        id: "health",
        labels: &[
            "com.apple.healthd",
            "com.apple.healthappd",
            "com.apple.healthcontentd",
            "com.apple.healtheventsd",
            "com.apple.healthrecordsd",
            "com.apple.finhealthd",
            "com.apple.homed",
            "com.apple.homeeventsd",
            "com.apple.fitcore",
            "com.apple.fitcore.session",
            "com.apple.fitnesscoachingd",
            "com.apple.fitnessintelligenced",
            "com.apple.activityawardsd",
            "com.apple.activitysharingd",
        ],
    },
    Category {
        id: "photos",
        labels: &[
            "com.apple.photoanalysisd",
            "com.apple.photosface",
            "com.apple.mediaanalysisd",
            "com.apple.mediaanalysisd.service",
            "com.apple.mediastream.mstreamd",
            "com.apple.medialibraryd",
            "com.apple.assetsd",
            "com.apple.assetsd.nebulad",
        ],
    },
    Category {
        id: "apps",
        labels: &[
            "com.apple.newsd",
            "com.apple.weatherd",
            "com.apple.Maps.mapssyncd",
            "com.apple.Maps.mapspushd",
            "com.apple.Maps.geocorrectiond",
            "com.apple.maps.destinationd",
            "com.apple.MapKit.SnapshotService",
            "com.apple.jetpackassetd",
            "com.apple.tipsd",
            "com.apple.gamesaved",
            "com.apple.GameController.gamecontrollerd",
        ],
    },
    Category {
        id: "messaging",
        labels: &[
            "com.apple.identityservicesd",
            "com.apple.ids_simd",
            "com.apple.imautomatichistorydeletionagent",
            "com.apple.imcore.imtransferagent",
            "com.apple.imdpersistence.IMDPersistenceAgent",
            "com.apple.facetimemessagestored",
            "com.apple.telephonyutilities.callservicesd",
        ],
    },
    Category {
        id: "connectivity",
        labels: &[
            "com.apple.rapportd",
            "com.apple.companiond",
            "com.apple.carkitd",
            "com.apple.wcd",
            "com.apple.tvremoted",
            "com.apple.avatarsd",
            "com.apple.stickersd",
            "com.apple.sociallayerd",
            "com.apple.announced",
            "com.apple.navd",
            "com.apple.findmy.findmylocated",
        ],
    },
    Category {
        id: "telemetry",
        labels: &[
            "com.apple.ap.adprivacyd",
            "com.apple.ap.promotedcontentd",
            "com.apple.diagnosticextensionsd",
            "com.apple.feedbackd",
            "com.apple.rtcreportingd",
            "com.apple.securityuploadd",
            "com.apple.geoanalyticsd",
            "com.apple.triald",
            "com.apple.followupd",
            "com.apple.purplebuddy.budd",
            "com.apple.devicecheckd",
        ],
    },
    Category {
        id: "mdm",
        labels: &[
            "com.apple.remotemanagementd",
            "com.apple.RemoteManagementAgent",
            "com.apple.managedassetsd",
        ],
    },
    Category {
        id: "other",
        labels: &[
            "com.apple.financed",
            "com.apple.passd",
            "com.apple.merchantd",
            "com.apple.coreidvd",
            "com.apple.businessservicesd",
            "com.apple.deviceaccessd",
            "com.apple.replicatord",
            "com.apple.linkd",
            "com.apple.ind",
            "com.apple.storagedatad",
            "com.apple.StatusKitAgent",
            "com.apple.countryd",
            "com.apple.mobileassetd",
            "com.apple.managedconfiguration.passcodenagd",
            "com.apple.accessibility.axassetsd",
            "com.apple.ClipServices.clipserviced",
        ],
    },
];

/// Labels in [`CATEGORIES`] that a Jidr slim simulator keeps on, because a
/// `simulator.*` command needs them (checked on iOS 26.1): `assetsd` for
/// `add_media` (without it Photos import fails with error 3301), `swcd` for
/// universal links through `open_url`.
pub const KEEP: &[&str] = &["com.apple.assetsd", "com.apple.swcd"];

/// The oldest iOS that keeps launchd's disable overrides across a reboot
/// (simslim found 17.x and 18.3 come back stock).
pub const MIN_IOS: &str = "18.5";

/// Every label slimming may change (unslim turns all of them back on).
pub fn managed() -> BTreeSet<&'static str> {
    CATEGORIES
        .iter()
        .flat_map(|c| c.labels.iter().copied())
        .collect()
}

/// What a slim simulator has turned off: [`managed`] minus [`KEEP`].
pub fn profile() -> BTreeSet<&'static str> {
    let mut p = managed();
    for k in KEEP {
        p.remove(k);
    }
    p
}

/// Whether slimming lasts on this runtime: iOS 18.5 or later.
pub fn supported(platform: &str, version: &str) -> bool {
    platform.eq_ignore_ascii_case("iOS")
        && crate::parse::version_key(version) >= crate::parse::version_key(MIN_IOS)
}

/// Whether `disabled` (from `print-disabled`) is slim: every label of the
/// profile is off.
pub fn is_slim(disabled: &BTreeSet<String>) -> bool {
    profile().iter().all(|l| disabled.contains(*l))
}

/// The `launchctl` changes from `disabled` to slim (or to stock): labels to
/// disable, then labels to enable. Only managed labels are touched; a label
/// someone else disabled stays as it is.
pub fn changes(disabled: &BTreeSet<String>, slim: bool) -> (Vec<&'static str>, Vec<&'static str>) {
    let want = if slim { profile() } else { BTreeSet::new() };
    let off = want
        .iter()
        .copied()
        .filter(|l| !disabled.contains(*l))
        .collect();
    let on = managed()
        .into_iter()
        .filter(|l| disabled.contains(*l) && !want.contains(l))
        .collect();
    (off, on)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(labels: &[&str]) -> BTreeSet<String> {
        labels.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn the_allowlist_is_simslims_less_what_jidr_needs() {
        let m = managed();
        assert_eq!(m.len(), 173, "simslim's labels, shared ones once");
        let p = profile();
        assert_eq!(p.len(), 171);
        for k in KEEP {
            assert!(m.contains(k) && !p.contains(k), "{k}");
        }
        for always in [
            "com.apple.gamed",
            "com.apple.sharingd",
            "com.apple.assistantd",
        ] {
            assert!(!m.contains(always), "{always} stays on");
        }
    }

    #[test]
    fn only_ios_18_5_and_later() {
        assert!(supported("iOS", "18.5"));
        assert!(supported("iOS", "26.1"));
        assert!(supported("iOS", "27.1"));
        assert!(supported("iOS", "19"));
        assert!(!supported("iOS", "18.4"));
        assert!(!supported("iOS", "17.5"));
        assert!(!supported("iOS", ""));
        assert!(!supported("tvOS", "26.1"));
        assert!(!supported("watchOS", "26.1"));
    }

    #[test]
    fn changes_touch_only_managed_labels() {
        let stock = set(&["com.example.other"]);
        let (off, on) = changes(&stock, true);
        assert_eq!(off.len(), 171);
        assert!(on.is_empty());
        assert!(!is_slim(&stock));

        // simslim's own profile also turned swcd off: Jidr's slim turns it
        // back on and leaves the unmanaged label alone.
        let mut slim: BTreeSet<String> = profile().iter().map(|l| l.to_string()).collect();
        slim.insert("com.apple.swcd".into());
        slim.insert("com.example.other".into());
        assert!(is_slim(&slim));
        let (off, on) = changes(&slim, true);
        assert!(off.is_empty());
        assert_eq!(on, ["com.apple.swcd"]);

        let (off, on) = changes(&slim, false);
        assert!(off.is_empty());
        assert_eq!(on.len(), 172, "everything managed that's off");
        assert!(!on.contains(&"com.example.other"));
    }
}
