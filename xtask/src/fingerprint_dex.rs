//! `cargo xtask fingerprint-dex`: builds the fingerprint scenario injector
//! (D52, #22), a dex the daemon runs with `app_process` as the shell user.
//!
//! It needs a JDK (11 or later) and nothing from the Android SDK: the source
//! compiles against compile-only stubs of the three `android.os` classes it
//! names (`helpers/jidr-fingerprint/stubs`), and D8 comes from R8's own
//! release on Google's Maven repository (BSD-3-Clause), pinned by version
//! and SHA-256 and kept in `<target>/jidr-fingerprint`. `$JIDR_D8` names a
//! `d8` to use instead (an SDK's `build-tools/<v>/d8`, for offline builds).
//!
//! Output: `<target>/jidr-helper/jidr-fingerprint.dex`, next to the helper
//! builds, where the daemon looks for it (`jidr_helper::host::search_dirs`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

use crate::workspace_root;

const USAGE: &str = "\
usage: cargo xtask fingerprint-dex

Builds helpers/jidr-fingerprint into <target>/jidr-helper/jidr-fingerprint.dex.
Needs a JDK (javac and java on PATH or in $JAVA_HOME). Set JIDR_D8 to an
Android SDK's build-tools/<version>/d8 to skip downloading R8.";

/// The injector's source, relative to the workspace root.
pub const SOURCE: &str = "helpers/jidr-fingerprint";
/// The built dex's file name, in a `helper` folder of a bundle.
pub const FILE: &str = "jidr-fingerprint.dex";
/// The lowest API the injector runs on: the biometric test session arrived
/// in Android 12 (D52).
const MIN_API: &str = "31";
/// R8 (which contains D8), from Google's Maven repository.
const R8_VERSION: &str = "8.13.25";
const R8_SHA256: &str = "0d4f2f68c4fcbc9434eff122f41feb6fb1d98efd2faa530cec1abacab1cea03d";
/// Names a `d8` executable to use instead of the R8 jar.
const D8_ENV: &str = "JIDR_D8";

pub fn run(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        None => {}
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return Ok(());
        }
        Some(other) => bail!("unknown argument `{other}`\n{USAGE}"),
    }
    println!("xtask: fingerprint dex: {}", build()?.display());
    Ok(())
}

/// Builds the dex; returns where it is.
pub fn build() -> Result<PathBuf> {
    let root = workspace_root();
    let target_dir = crate::release::target_dir(&root);
    let work = target_dir.join("jidr-fingerprint");
    let (stubs, classes, dex) = (work.join("stubs"), work.join("classes"), work.join("dex"));
    for dir in [&stubs, &classes, &dex] {
        if dir.exists() {
            std::fs::remove_dir_all(dir).with_context(|| format!("clearing {}", dir.display()))?;
        }
        std::fs::create_dir_all(dir)?;
    }
    let source = root.join(SOURCE);
    let javac = java_tool("javac");

    let mut args = vec![
        "--release".into(),
        "11".into(),
        "-d".into(),
        stubs.clone().into(),
    ];
    args.extend(
        files_with_ext(&source.join("stubs"), "java")?
            .into_iter()
            .map(Into::into),
    );
    tool(&javac, &args)?;

    let mut args: Vec<OsString> = vec![
        "--release".into(),
        "11".into(),
        "-Xlint:all".into(),
        "-Werror".into(),
        "-cp".into(),
        stubs.clone().into(),
        "-d".into(),
        classes.clone().into(),
    ];
    args.extend(
        files_with_ext(&source.join("src"), "java")?
            .into_iter()
            .map(Into::into),
    );
    tool(&javac, &args)?;

    // Only our classes go into the dex; the stubs are its classpath, so the
    // device's own `android.os` classes are the ones that run.
    let mut d8_args: Vec<OsString> = vec![
        "--release".into(),
        "--min-api".into(),
        MIN_API.into(),
        "--classpath".into(),
        stubs.into(),
        "--output".into(),
        dex.clone().into(),
    ];
    d8_args.extend(
        files_with_ext(&classes, "class")?
            .into_iter()
            .map(Into::into),
    );
    match std::env::var_os(D8_ENV) {
        Some(d8) => tool(Path::new(&d8), &d8_args)?,
        None => {
            let jar = r8_jar(&work)?;
            let mut args: Vec<OsString> =
                vec!["-cp".into(), jar.into(), "com.android.tools.r8.D8".into()];
            args.extend(d8_args);
            tool(&java_tool("java"), &args)?;
        }
    }

    let out = output(&target_dir);
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let built = dex.join("classes.dex");
    std::fs::copy(&built, &out)
        .with_context(|| format!("copying {} to {}", built.display(), out.display()))?;
    Ok(out)
}

/// Where `cargo xtask fingerprint-dex` puts the dex.
pub fn output(target_dir: &Path) -> PathBuf {
    target_dir.join("jidr-helper").join(FILE)
}

/// `$JAVA_HOME/bin/<name>` when that exists, else `<name>` from `PATH`.
fn java_tool(name: &str) -> PathBuf {
    std::env::var_os("JAVA_HOME")
        .map(|home| Path::new(&home).join("bin").join(name))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn tool(program: &Path, args: &[OsString]) -> Result<()> {
    let shown: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
    println!("xtask: $ {} {}", program.display(), shown.join(" "));
    let status = Command::new(program)
        .args(args)
        .current_dir(workspace_root())
        .status()
        .with_context(|| format!("spawning {} (is a JDK installed?)", program.display()))?;
    if !status.success() {
        bail!("{} failed with {status}", program.display());
    }
    Ok(())
}

/// Every file under `dir` ending in `.<ext>`, sorted, so builds are stable.
fn files_with_ext(dir: &Path, ext: &str) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).with_context(|| format!("reading {}", d.display()))? {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == ext) {
                found.push(path);
            }
        }
    }
    found.sort();
    if found.is_empty() {
        bail!("no .{ext} files in {}", dir.display());
    }
    Ok(found)
}

/// The pinned R8 jar, downloaded once and checked by SHA-256.
fn r8_jar(work: &Path) -> Result<PathBuf> {
    let jar = work.join(format!("r8-{R8_VERSION}.jar"));
    if jar.is_file() && sha256(&jar)? == R8_SHA256 {
        return Ok(jar);
    }
    let url = format!(
        "https://dl.google.com/android/maven2/com/android/tools/r8/{R8_VERSION}/r8-{R8_VERSION}.jar"
    );
    let part = work.join(format!("r8-{R8_VERSION}.jar.part"));
    tool(
        Path::new("curl"),
        &[
            "-fsSL".into(),
            "--retry".into(),
            "3".into(),
            "-o".into(),
            part.clone().into(),
            url.into(),
        ],
    )?;
    let got = sha256(&part)?;
    if got != R8_SHA256 {
        std::fs::remove_file(&part).ok();
        bail!("R8 {R8_VERSION} has SHA-256 {got}, expected {R8_SHA256}");
    }
    std::fs::rename(&part, &jar)?;
    Ok(jar)
}

fn sha256(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dex_sits_next_to_the_helper_builds() {
        assert_eq!(
            output(Path::new("/t")),
            Path::new("/t/jidr-helper/jidr-fingerprint.dex")
        );
    }

    #[test]
    fn finds_sources_sorted_and_hashes_files() {
        let dir = std::env::temp_dir().join(format!("xtask-fp-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("b")).unwrap();
        std::fs::write(dir.join("b/Z.java"), "").unwrap();
        std::fs::write(dir.join("A.java"), "abc").unwrap();
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        let found = files_with_ext(&dir, "java").unwrap();
        assert_eq!(found, [dir.join("A.java"), dir.join("b/Z.java")]);
        assert!(files_with_ext(&dir, "class").is_err());
        assert_eq!(
            sha256(&dir.join("A.java")).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_injector_source_is_in_the_repo() {
        let source = workspace_root().join(SOURCE);
        assert!(source.join("src/dev/jidr/fingerprint/Main.java").is_file());
        assert!(source.join("stubs/android/os/Binder.java").is_file());
    }
}
