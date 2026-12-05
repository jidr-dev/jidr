//! `jidr doctor`: can this computer run Jidr's devices? Local checks only,
//! so it works without the daemon and before anything is installed.

use std::path::{Path, PathBuf};

use jidr_core::JidrPaths;
use jidr_sdk::{SdkSet, host};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// `macosx`, `linux` or `windows`, as the SDK repository names them.
    pub os: &'static str,
    pub arch: &'static str,
    /// The Windows build (`22631`); absent elsewhere.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_build: Option<u32>,
    /// The emulator Jidr would launch, if any is installed.
    pub emulator: Option<PathBuf>,
    pub emulator_version: Option<String>,
    pub hypervisor: bool,
    /// Why hardware virtualization doesn't work and how to fix it.
    pub hypervisor_problem: Option<String>,
    /// Advice Jidr can't check (Windows: the version, Defender).
    pub tips: Vec<String>,
}

pub fn run(paths: &JidrPaths) -> Report {
    let sdks = SdkSet::discover(paths);
    let tools = sdks.tools().ok();
    let emulator = tools.map(|s| s.emulator());
    let windows_build = host::windows_build();
    Report {
        os: host::host_os(),
        arch: host::host_arch(),
        windows_build,
        emulator_version: tools.and_then(|s| s.emulator_version()),
        hypervisor: host::hypervisor_available(emulator.as_deref()),
        hypervisor_problem: host::hypervisor_problem(emulator.as_deref()),
        tips: if cfg!(windows) {
            windows_tips(windows_build, &[&paths.data, &paths.cache])
        } else {
            Vec::new()
        },
        emulator,
    }
}

/// Windows advice: a note below Windows 11, and the Defender tip for Jidr's
/// folders (D54).
pub fn windows_tips(build: Option<u32>, jidr_dirs: &[&Path]) -> Vec<String> {
    build
        .and_then(host::windows_version_note)
        .into_iter()
        .chain([host::defender_tip(jidr_dirs)])
        .collect()
}

pub fn text(r: &Report) -> String {
    let mut lines = vec![match r.windows_build {
        Some(b) => format!("Host: {} {} (build {b})", r.os, r.arch),
        None => format!("Host: {} {}", r.os, r.arch),
    }];
    lines.push(match (&r.emulator, &r.emulator_version) {
        (Some(e), Some(v)) => format!("Emulator: {} ({v})", e.display()),
        (Some(e), None) => format!("Emulator: {}", e.display()),
        (None, _) => "Emulator: not installed (`jidr sdk install` or `jidr image install`)".into(),
    });
    lines.push(
        if r.hypervisor {
            "Hypervisor: ready"
        } else {
            "Hypervisor: not usable"
        }
        .into(),
    );
    if let Some(p) = &r.hypervisor_problem {
        lines.push(format!("  {p}"));
    }
    lines.extend(r.tips.iter().map(|t| format!("Tip: {t}")));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_tips_note_old_builds_and_defender() {
        let dirs = [Path::new(r"C:\Users\me\AppData\Local\Jidr")];
        let win10 = windows_tips(Some(19045), &dirs);
        assert_eq!(win10.len(), 2, "{win10:?}");
        assert!(win10[0].contains("Windows 10"), "{win10:?}");
        assert!(win10[1].contains("Defender"), "{win10:?}");
        assert!(
            win10[1].contains(r"C:\Users\me\AppData\Local\Jidr"),
            "{win10:?}"
        );
        let win11 = windows_tips(Some(22631), &dirs);
        assert_eq!(win11.len(), 1, "no version note on Windows 11: {win11:?}");
        assert_eq!(windows_tips(None, &dirs).len(), 1);
    }

    #[test]
    fn text_shows_the_fix() {
        let r = Report {
            os: "windows",
            arch: "x64",
            windows_build: Some(22631),
            emulator: None,
            emulator_version: None,
            hypervisor: false,
            hypervisor_problem: Some(host::whpx_advice()),
            tips: vec!["add an exclusion".into()],
        };
        let t = text(&r);
        assert!(t.starts_with("Host: windows x64 (build 22631)"), "{t}");
        assert!(t.contains("Emulator: not installed"), "{t}");
        assert!(t.contains("Hypervisor: not usable\n  turn on"), "{t}");
        assert!(t.ends_with("Tip: add an exclusion"), "{t}");
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["windows_build"], 22631);
    }
}
