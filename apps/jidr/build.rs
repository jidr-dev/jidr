//! Windows gives the main thread a 1 MB stack, where Linux and macOS give 8 MB. Debug builds of
//! the CLI overflow it before printing anything (#50), so the `jidr` binary asks the MSVC linker
//! for 8 MB. Only the bins get the argument; test harnesses and other crates are untouched.
//!
//! What guards it: the `apps/jidr/tests/{cli,maintenance,shell}.rs` suites run the debug
//! `jidr.exe` through `assert_cmd` (`tests/common/mod.rs`) and fail on Windows if it overflows.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // Build scripts run on the host: read the target from the env, not from `cfg!`.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" && target_env == "msvc" {
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
    }
}
