//! Windows-only build steps for `jidr-gui.exe`; inert on macOS and Linux targets.
//!
//! - Icon and version info: `winresource` compiles `assets/windows/jidr.ico` and the file and
//!   product version (taken from `CARGO_PKG_VERSION`) into the executable.
//! - Stack: Windows gives the main thread a 1 MB stack, where Linux and macOS give 8 MB, so the
//!   MSVC linker is asked for 8 MB, as `apps/jidr/build.rs` does (#50). Only the bins get it.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/windows/jidr.ico");
    // Build scripts run on the host: read the target from the env, not from `cfg!`.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" {
        return;
    }
    if target_env == "msvc" {
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/windows/jidr.ico")
        .set("ProductName", "Jidr")
        .set("FileDescription", "Jidr")
        .set("OriginalFilename", "jidr-gui.exe")
        .set(
            "LegalCopyright",
            "Copyright Jidr contributors. GPL-3.0-only.",
        );
    if let Err(e) = res.compile() {
        // Fail the build loudly: a Windows exe without its icon and version info is a bad release.
        eprintln!("could not embed the Windows icon and version info: {e}");
        std::process::exit(1);
    }
}
