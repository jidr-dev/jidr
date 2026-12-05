# Research: Linux and Windows support

- **Status:** research for [#50](https://github.com/jidr-dev/jidr/issues/50). Phase 1 (the Linux desktop) is decided as D52 in [the decisions log](../decisions/log.md); Windows (phases 2 and 3) is still open.
- **Date:** 2026-12-04
- **Question:** what would it take for Jidr to run on Linux as a full desktop app (not only the headless x86_64 tarball of D49) and on Windows, on x86_64 and arm64? In which order should it happen?

## Summary

- **Linux x86_64 is close.** The CLI, daemon, MCP, SDK installer, backend and root already ship and are tested there (D49, D28). The Slint GUI already builds on Linux in CI: `cargo xtask ci` and the emulator job build `jidr-ui`, and `player_emulator` runs on Linux KVM. What's missing is the desktop glue: about a dozen calls to `osascript`, `pbcopy`, `pbpaste`, `open` and `defaults` in `jidr-ui`, macOS window chrome (drawn traffic lights, ⌘ in shortcut labels), screen recording (VideoToolbox, D13), and packaging (AppImage, `.deb`).
- **Windows x86_64 is a port, not a build flag.** In a `cargo check --target x86_64-pc-windows-msvc` run on this Mac, `jidr-core`, `jidr-adb`, `jidr-proto` and `jidr-helper` compile. `jidr-client` fails on `tokio::net::UnixStream`, and `jidr-daemon` will fail the same way on `UnixListener`. tokio has no Unix sockets on Windows, so the daemon transport needs a Windows named pipe. Below that are a dozen shell-outs to `kill`, `pgrep`, `lsof`, `ps`, `top` and `cp`, SDK paths without `.exe`, Windows data in the roaming profile, and about 13 test files whose fake `adb`/`emulator`/`simctl` are `#!/bin/sh` scripts.
- **arm64 Linux and arm64 Windows aren't possible yet.** Google's newest SDK manifest (`repository2-4.xml`, checked 2026-12-04) has no Linux arm64 emulator in any channel. Windows arm64 exists only in the new dev-channel `emulators;*` preview packages, not in the stable `emulator` 37.3.10. Android Studio says neither host is supported.
- **Two dates and one deprecation matter now.**
  - The Android Emulator hypervisor driver (AEHD) ends on **December 31, 2026**, so WHPX is the only Windows hypervisor to support. HAXM is gone since emulator 36.2.
  - `-gpu swiftshader_indirect`, Jidr's off-macOS default (`jidr_backend::default_gpu`) and the GPU mode CI uses, has been **deprecated since emulator 36.4.9**. Its replacements are `swiftshader` and `software`.
- **CI:** GitHub's x64 Linux runners keep running every emulator test. The arm64 Linux runners have no `/dev/kvm`. The `windows-2025` image turns on Hyper-V and the Windows Hypervisor Platform "to improve Android emulator launch", but GitHub doesn't document emulator support there, so a spike has to show whether it boots.
- **What stays macOS-only:** iOS simulators (D50, D51) and VideoToolbox MP4 recording (D13) unless another encoder is chosen. USB phones (D46) work everywhere: adb is cross-platform, but Windows needs OEM USB drivers and Linux needs udev rules.
- **Recommendation:** Linux desktop first (size M): it reuses everything CI already proves. Then Windows headless (CLI, daemon, MCP; size M), then the Windows app and installer (size M). Drop arm64 hosts until Google ships stable builds. Before any of it, fix the deprecated `swiftshader_indirect` default on Linux. That's a small change that matters today.

## 1. What already works

From D49, CI (`.github/workflows/ci.yml`) and the code:

- `jidr` (CLI, daemon, MCP) ships as `jidr-<version>-x86_64-unknown-linux-gnu.tar.gz`, built on Ubuntu 22.04 (glibc 2.35), with the x86_64 on-device helper.
- Every crate's emulator tests run on Linux KVM with x86_64 images (API 30, 33, 35, 37.0), Full root included. That covers the daemon, root, cacerts, MCP, the player (`jidr-ui` `player_emulator`) and media.
- The GUI crates build on Linux: CI installs `libfontconfig1-dev libxkbcommon-dev` and builds the workspace with `--features emulator`.
- `jidr-sdk::host` already knows `linux` and `windows` hosts and arches for the SDK repository (`host_os`, `host_arch`), detects KVM with advice (`kvm_problem`, `kvm_advice`), reads memory on Linux (`/proc/meminfo`) and Windows (`Win32_OperatingSystem` through PowerShell), and measures emulator RSS on Linux (`/proc/<pid>/status`).
- `jidr_core::JidrPaths::discover` uses the `dirs` crate, so Linux gets XDG paths.
- `jidr-backend::discovery::discovery_dirs` already looks in `$XDG_RUNTIME_DIR/avd/running`, `/tmp/android-$USER/avd/running` and the temp dir.
- `jidr-sdk::cow` makes reflink clones on Linux (`cp --reflink=always`) and falls back to a full copy with a free-space check.
- The on-device helper (ADR-0003) is a static Linux/Android binary. It depends on the image's ABI, not the host OS.

## 2. The emulator on each host

Sources: [emulator acceleration](https://developer.android.com/studio/run/emulator-acceleration), [Studio install requirements](https://developer.android.com/studio/install), [emulator requirements](https://developer.android.com/studio/run/emulator), [SDK manifest](https://dl.google.com/android/repository/repository2-4.xml), [troubleshooting](https://developer.android.com/studio/run/emulator-troubleshooting).

| | Linux x86_64 | Linux arm64 | Windows x86_64 | Windows arm64 |
|---|---|---|---|---|
| Emulator build (stable `emulator` 37.3.10) | ✅ `linux x64` | ❌ none in any channel | ✅ `windows x64` | 🟡 only `emulators;*` preview (dev channel, 37.1.10) |
| Android Studio support | ✅ | ❌ "aren't currently supported" | ✅ | ❌ "aren't currently supported" |
| Hypervisor | KVM (`/dev/kvm`, user needs access) | KVM, if the emulator existed | WHPX (Windows 10 1803+; VT-x + EPT + Unrestricted Guest, or AMD SVM). AEHD ends 2026-12-31; HAXM removed in 36.2 | WHPX (preview only) |
| `emulator -accel-check` | `KVM (version 12) is installed and usable.` | — | `WHPX(10.0.22631) is installed and usable.` (or `AEHD`/`GVM`) | — |
| Native image ABI | `x86_64` (API 30+ images translate arm64-only apps) | `arm64-v8a` | `x86_64` | `arm64-v8a` (unconfirmed it boots) |
| Default Studio SDK | `~/Android/Sdk` | — | `%LOCALAPPDATA%\Android\Sdk` | — |
| AVD home (read-only, D3) | `~/.android/avd` (`ANDROID_AVD_HOME`, `ANDROID_USER_HOME`) | — | `%USERPROFILE%\.android\avd` | — |
| Minimums | 64-bit, glibc 2.31+, a GNOME, KDE or Unity desktop | — | 64-bit Windows 10+, Intel or AMD | — |

**GPU modes.** The [current list](https://developer.android.com/studio/run/emulator-acceleration#command-gpu) is `auto` (recommended), `host`, `software`, `lavapipe`, `swiftshader` and `swangle`. Deprecated: `mesa` (25.3.0), `angle` (27.0.2), `angle_indirect` (34.2.14), and `guest`, `swiftshader_indirect` and `swangle_indirect` (36.4.9). The docs give no per-OS advice. ADR-0001 measured only macOS, where `auto` falls back to software under `-no-window` and costs 2× CPU and 2–3× latency. For Linux and Windows desktops:

- `host` should work on desktops with real GL/Vulkan drivers (Mesa, NVIDIA, Windows WDDM). No official Wayland or NVIDIA caveats are documented. The emulator bundles its own `libxcb` (37.3.10), `libxkbcommon` and `libfreetype`.
- `swiftshader` (or `software`) is the fallback for machines without a usable GPU: servers, CI, remote desktops, broken drivers.
- The backend should start with `host` on a desktop and retry once with `swiftshader` when the emulator's log shows a GL/Vulkan failure. That needs a per-OS ADR-0001 spike (fps and latency of `host`, `auto` and `swiftshader` under `-no-window` on one Linux desktop and one Windows PC).
- The emulator troubleshooting page also says:
  - A `vulkan-1.dll` error means the emulator needs an update; `-feature -Vulkan` turns Vulkan off.
  - Under Chrome Remote Desktop, use `-gpu host` or `swiftshader`.
  - Windows N editions need the Media Feature Pack for `msvcp140*.dll`.

**gRPC, console, adb.** All three are TCP on `127.0.0.1` and work the same on every host. The console token is `~/.emulator_console_auth_token` (`%USERPROFILE%` on Windows), which `jidr_backend::console` already finds through `dirs::home_dir()`. The emulator writes its discovery file (`pid_<pid>.ini`) to the temp dir on Windows, which `discovery_dirs()` covers through `std::env::temp_dir()`. A spike should confirm the exact folder. One `platform-tools` archive per OS (no arch split) gives `adb` / `adb.exe`.

**Stopping the emulator.** Jidr stops it through gRPC `setVmState(SHUTDOWN)` and falls back to `kill -9`. Windows has no signals. `GenerateConsoleCtrlEvent` only reaches processes that share the caller's console ([docs](https://learn.microsoft.com/en-us/windows/console/generateconsolectrlevent)), so a windowless daemon can't use it. The fallbacks are the console's `kill` command, then `TerminateProcess` (through the `sysinfo` crate or `taskkill /F /T`).

## 3. Where the code assumes macOS or Unix

Checked by reading the code at `6f881de` and by `cargo check --target x86_64-pc-windows-msvc --workspace --keep-going` on this Mac. That check can't build the C dependencies (`aws-lc-sys`, `libz-sys`, `lz4-sys`, `liblzma-sys`) without MSVC. They build on a Windows runner, so they aren't a finding, but the crates behind them (`jidr-sdk`, `jidr-backend`, `jidr-cpio`, `jidr-root`, `jidr-daemon`, `jidr-widgets`, `jidr-mcp`, `jidr-ui`, `jidr`) weren't compiled for Windows. Their rows come from reading the code.

| Crate | Linux desktop | Windows | Where |
|---|---|---|---|
| `jidr-core` | ✅ XDG paths. Logs go under `data/logs` (could be `$XDG_STATE_HOME`) | 🟡 compiles. `dirs::data_dir()` is the **roaming** `%APPDATA%`: the SDK, AVDs and images (tens of GB) would roam with the profile. Use `dirs::data_local_dir()` (`%LOCALAPPDATA%\Jidr`). `socket()` returns a file path; Windows needs a pipe name derived from it, so `JIDR_HOME` still isolates tests | `paths.rs` `JidrPaths::discover`, `socket` |
| `jidr-proto`, `jidr-adb` | ✅ | ✅ compile. `Adb` takes the binary path it's given | — |
| `jidr-sdk` | 🟡 `default_gpu` is the deprecated `swiftshader_indirect` (in `jidr-backend`). Everything else works | ❌ `Sdk::emulator()` / `adb()` return `emulator/emulator` and `platform-tools/adb` without `.exe`, so `has_emulator()` is false. The Studio default is `~/Android/Sdk`, not `%LOCALAPPDATA%\Android\Sdk`. `hypervisor_available()` is `false` (no WHPX check: use `emulator -accel-check`). `footprint_of()` returns `None`. `process_tree()` runs `pgrep`. `avd::process_alive()` runs `kill -0`. `cow::reflink_tree()` returns `false` (full copies always; ReFS/Dev Drive block cloning is untried). `avd::allocated()` uses `len()` | `sdk.rs` `Sdk::studio`, `emulator`, `adb`; `host.rs` `hypervisor_available`, `process_tree`, `footprint_of`; `avd.rs` `process_alive`, `allocated`; `cow.rs` `reflink_tree` |
| `jidr-backend` | 🟡 `default_gpu()` → deprecated `swiftshader_indirect` on every non-macOS host, including desktops with a GPU | ❌ `process_alive()` and `kill()` run `kill`; `kill_tree()` relies on `pgrep`; `has_clients()` runs `lsof` (Windows: `netstat -ano` or `GetExtendedTcpTable`); `testing.rs` uses `ps`/`kill`. The tests' fake emulators are `#!/bin/sh` scripts | `lib.rs` `default_gpu`; `aosp.rs` `process_alive`, `kill`, `kill_tree`, `has_clients`; `discovery.rs` `discovery_dirs` |
| `jidr-daemon` | ✅ | ❌ `server.rs` `bind` and `handle_connection` take `tokio::net::UnixListener`/`UnixStream`, the stale-socket probe uses `std::os::unix::net`, and the socket gets mode 0600. `simulator.rs` already refuses off macOS | `server.rs`; `sync/plan.rs` (a test) |
| `jidr-client` | ✅ | ❌ **fails to compile**: `UnixStream`, `unix::OwnedWriteHalf`/`OwnedReadHalf`. `spawn_daemon` sets `process_group(0)` on Unix only; Windows needs `creation_flags(DETACHED_PROCESS \| CREATE_NEW_PROCESS_GROUP)` so the daemon outlives the CLI. `bundled_jidr` looks for `../Helpers/jidr` (macOS bundle) or `jidr` next to the exe: on Windows it must look for `jidr.exe` (`std::env::consts::EXE_SUFFIX`), and NTFS is case-insensitive, so a GUI named `Jidr.exe` next to `jidr.exe` is the same file. That's the APFS trap the comment describes | `lib.rs` `connect`, `spawn_daemon`, `bundled_jidr`, `same_file` |
| `jidr-root` | ✅ | 🟡 `magisk/env.rs` sets mode 0755 under `cfg(unix)` before `adb push`. On Windows, adb pushes files as 0644 (to check), so it needs an explicit `chmod` on the device. 4 test modules rely on `#!/bin/sh` fakes. The ramdisk patching itself is pure Rust (`jidr-cpio`) | `magisk/env.rs`; tests in `adb_ready.rs`, `magisk/grant.rs`, `cacerts/mod.rs` |
| `jidr-widgets` | ❌ recording: `media/mp4.rs` is AVFoundation, `media/mod.rs` refuses off macOS with a typed `sdk` error. 🟡 game controllers: `gamepad/host.rs` refuses off macOS though `gilrs` supports Linux (libudev) and Windows | 🟡 same as Linux | `Cargo.toml` `[target.'cfg(target_os = "macos")']`; `media/mod.rs`; `gamepad/host.rs` |
| `jidr-simctl`, `simulator.*` | stays macOS-only (typed `sdk` error, D50) | same | `lib.rs`, `footprint.rs`, `daemon/src/simulator.rs` |
| `jidr-mcp` | ✅ | ✅ nothing OS-specific | — |
| `apps/jidr` | 🟡 `uninstall::mcp_config_paths` uses `~/.config/Claude` off macOS. Claude Desktop has no official Linux build, so check it. `is_jidr_server` compares the command's file name to `jidr` | ❌ `shutdown_signal` only handles Ctrl-C (fine), but `uninstall.rs` runs `kill`. The Claude Desktop config is under `%APPDATA%\Claude` (`dirs::config_dir()` already gives that in `jidr-ui`). `is_jidr_server` must accept `jidr.exe` | `main.rs` `shutdown_signal`; `uninstall.rs` |
| `jidr-ui` (GPL) | ❌ see the next table | ❌ same, plus `windows_subsystem = "windows"` in `apps/jidr-gui` so no console window opens | below |
| `xtask` | 🟡 `release` builds only the tarball on Linux | ❌ `release`, `e2e-mac` and `sim-runner` refuse; `helper` cross-builds musl helpers (do it on Linux and download the artifact) | `release.rs` `run`, `run_linux`; `main.rs` `e2e_mac` |

**The GUI (`crates/jidr-ui`, `apps/jidr-gui`).** Slint itself is fine: winit with X11 or Wayland on Linux, and Windows 10/11 on x86-64 and aarch64 ([Linux](https://docs.slint.dev/latest/docs/slint/guide/platforms/desktop/linux/general/), [Windows](https://docs.slint.dev/latest/docs/slint/guide/platforms/desktop/windows/general/), [backends](https://docs.slint.dev/latest/docs/slint/guide/backends-and-renderers/backends_and_renderers/)). The gaps are Jidr's:

| What | Today (macOS) | Where | Linux / Windows |
|---|---|---|---|
| File and folder pickers | `osascript` `choose file` / `choose folder` | `widgets/gps.rs` `choose_file`, `widgets/sync.rs` `choose_folder`, `root/cacerts/mod.rs` `choose_file`, `phones.rs` `choose` | `rfd` (MIT; XDG portal or GTK on Linux, the common dialog on Windows) |
| Copy text / PNG, paste | `pbcopy`, `osascript` «class PNGf», `pbpaste` | `settings/mod.rs` `copy_text`, `recording.rs` `copy_image`, `player/session.rs` | `arboard` (MIT/Apache; X11 and Wayland, Windows) |
| Open a URL or reveal a file | `open` | `settings/mod.rs` `open_external` | `open` crate (MIT) or `xdg-open` / `explorer /select,` |
| "Open shell in Terminal" for phones | `osascript` → Terminal.app | `phones.rs` `in_terminal` | `x-terminal-emulator -e` / `$TERMINAL`; Windows Terminal `wt.exe` or `cmd /c start` |
| Dark mode, Reduce Motion | `defaults read` | `app.rs` `system_dark`, `system_reduce_motion` | Slint's `Palette.color-scheme`, or the XDG settings portal on Linux and the registry `AppsUseLightTheme` on Windows |
| Window chrome | transparent titlebar via `WindowAttributesExtMacOS`; off macOS `set_draw_lights(true)` **draws fake macOS traffic lights** | `app.rs` `select_backend`, `run`; `ui/components/base.slint` `TrafficLights`; `shell.slint`, `settings.slint`, `wizard.slint` | Native decorations above the tab bar (simplest), or frameless with Windows caption buttons on the right and GNOME-style buttons, plus `drag-window`. A design call (D41) |
| Shortcut labels | 35 `⌘` in `.slint`/`.rs` strings | `ui/*.slint` | Ctrl on Linux and Windows. Logic is already portable (Slint maps ⌘ to `control`) |
| Simulators section | `/usr/bin/open -a Simulator` | `simulators.rs` | Hide it off macOS |
| App icon, menu-bar art | `Jidr.icns`, `MenuBarTemplate*.png` | `apps/jidr-gui/assets/macos` | PNG set + `.desktop` file; `.ico` |
| Language | `sys-locale` (portable) | `i18n.rs` | ✅. `i18n.rs` `applescript` escaping goes away with `osascript` |

## 4. The daemon transport on Windows

The protocol (JSON-RPC 2.0 as NDJSON) doesn't change; only the byte stream under it does. tokio's `UnixStream`/`UnixListener` are "available on Unix only" ([docs](https://docs.rs/tokio/latest/tokio/net/index.html)). Windows AF_UNIX support in tokio (#2201), mio (#1610) and std (rust-lang/rust#147335) never landed.

| Option | How | For | Against |
|---|---|---|---|
| **A. Named pipe behind a small transport module** (recommended) | `tokio::net::windows::named_pipe` on Windows, today's Unix socket elsewhere; `jidr-client` and `jidr-daemon` see `AsyncRead + AsyncWrite` halves | No new dependency; Unix code untouched; `first_pipe_instance(true)` gives the "another daemon is listening" (`busy`) check for free; `reject_remote_clients` is on by default | The pipe's security descriptor must admit only the current user. That's a Win32 call: `unsafe` behind a commented local allow, or a crate that wraps it. Pipe name derived from the data dir (e.g. `\\.\pipe\jidr-<hash of data dir>`) so `JIDR_HOME` keeps tests apart |
| B. `interprocess` local sockets | One API: Unix sockets on Unix, named pipes on Windows ([docs](https://docs.rs/interprocess/latest/interprocess/)), tokio feature | Least `cfg` code | Replaces the proven Unix path too; one more dependency on the core path |
| C. TCP on loopback + token file | Like the emulator's gRPC token | Simple | Any local user can connect; needs auth on every connection. Rejected |
| D. AF_UNIX on Windows (since 10 1803) | `uds_windows` + a custom async layer | Same addressing as Unix | No tokio or mio support; stream only. Rejected |

The stale-socket and 0600 logic in `server.rs` `bind` stays Unix-only. D4's auto-start is unchanged: the client spawns `jidr.exe daemon` detached. Peer checks aren't used today, so nothing else depends on Unix credentials.

## 5. Recording off macOS (D13)

`media.record` writes MP4/H.264 through VideoToolbox from the gRPC frame stream, plus AAC audio (#28). Off macOS it fails with a typed `sdk` error (D49). Options:

| Option | Format | Notes |
|---|---|---|
| **The emulator's own recorder** (console `screenrecord start <file>.webm`, gRPC `incubating.ScreenRecording`) | WebM (VP8/VP9) | No new dependency, no patents, same on every host ([console docs](https://developer.android.com/studio/run/emulator-console)). Not MP4, so `docs/parity.md` and D13 would differ by OS. Audio, quality and frame rate need checking |
| `openh264` crate | H.264 in MP4 (needs a muxer) | Cisco covers the H.264 patent licence only when the user downloads Cisco's own binary separately, can turn it off, and the app credits Cisco ([licence](https://www.openh264.org/BINARY_LICENSE.txt)). A source build gets no coverage. A download step fits D17's "nothing in the background" only if the user asks for it |
| Media Foundation (Windows) | H.264 MP4 | OS encoder, hardware-backed where available ([docs](https://learn.microsoft.com/en-us/windows/win32/medfound/h-264-video-encoder)); Windows N needs the Media Feature Pack. Windows only, and the bindings are `unsafe` COM |
| ffmpeg if installed | anything | Jidr doesn't bundle it; behaviour depends on the user's build |

Recommendation: the emulator's WebM recorder on Linux and Windows first, MP4 stays on macOS. Revisit H.264 if users ask for MP4 specifically. This is a maintainer decision (open question 2).

## 6. Packaging, signing and updates

**Linux.**

- **Tarball:** keep it (D49) and add `jidr-gui` to it.
- **AppImage:** for the app. Build on the oldest base you support (Ubuntu 22.04 like the tarball), since AppImages run on newer systems only ([best practices](https://docs.appimage.org/reference/best-practices.html)). `appimagetool --sign` embeds a gpg signature that nothing checks at run time ([docs](https://docs.appimage.org/packaging-guide/optional/signatures.html)), so publish `.sha256` files as today.
- **`.deb` / `.rpm`:** `cargo-deb` and `cargo-generate-rpm` (no `rpmbuild` needed) make them from Cargo metadata. A signed apt repository is a separate, ongoing job; GitHub release assets alone don't need one.
- **Flathub:** later, after a spike.
  - `--device=kvm` exists ([permissions](https://docs.flatpak.org/en/latest/sandbox-permissions.html)).
  - Jidr downloads the emulator into its data folder at run time, and the emulator then runs inside the sandbox. Its bundled Qt and X/Wayland libraries, `/dev/kvm`, `--device=dri`, and USB for phones all need checking.
  - `flatpak-spawn --host` would escape the sandbox, which defeats its purpose (only a linter warning on Flathub, [linter](https://docs.flathub.org/docs/for-app-authors/linter)).
  - Flathub's [requirements](https://docs.flathub.org/docs/for-app-authors/requirements) say nothing about apps that download SDKs (unconfirmed either way).
- **Desktop integration:** a `.desktop` file, icons in hicolor sizes, the `x-scheme-handler` only if a deep link is ever added.
- **Signing:** none required on Linux.
- **USB phones:** need `plugdev` and udev rules (`android-sdk-platform-tools-common`), per the [Android docs](https://developer.android.com/studio/run/device).

**Windows.**

- **MSI:** `cargo-wix` (WiX v3.14 by default, v4+ supported; `windows-latest` has v3.14.1, [cargo-wix](https://github.com/volks73/cargo-wix)). The MSI installs `jidr.exe` and the GUI (`jidr-gui.exe`, see §3) under `%ProgramFiles%\Jidr` and puts `jidr.exe` on `PATH`. A per-user MSI under `%LOCALAPPDATA%\Programs` avoids an admin prompt.
- **winget:** a pull request to `microsoft/winget-pkgs` with a manifest that points at the GitHub release asset. Installers are scanned by Defender, need HTTPS and must install silently ([docs](https://learn.microsoft.com/en-us/windows/package-manager/package/repository)). Scoop's main bucket takes non-GUI tools; the app would go to Extras ([criteria](https://github.com/ScoopInstaller/Scoop/wiki/Criteria-for-including-apps-in-the-main-bucket)).
- **MSIX / Microsoft Store:** the Store re-signs MSIX for free ([signing options](https://learn.microsoft.com/en-us/windows/apps/package-and-deploy/code-signing-options)). It's a fourth channel; leave it out at first.
- **Authenticode signing:** without it, SmartScreen warns on download.
  - **Azure Artifact Signing** (formerly Trusted Signing): Basic plan $9.99 a month for 5,000 signatures ([pricing](https://azure.microsoft.com/en-us/products/artifact-signing)).
    - Individuals must be in the **US or Canada**.
    - Organisations come from a longer list, and Microsoft's pages disagree on it ([quickstart](https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart)).
    - It needs a paid Azure subscription, and validation takes 1–30 business days ([FAQ](https://learn.microsoft.com/en-us/azure/artifact-signing/faq)).
  - An **OV certificate** costs about $150–300 a year, with the key on a hardware token or HSM since June 2023.
  - **SignPath Foundation** signs qualifying open-source projects for free.
  - EV no longer skips SmartScreen reputation. The `jidr-dev` org (D26) and the maintainer's location decide which route is open.
- **USB phones:** need the Google USB Driver or the phone maker's driver ([docs](https://developer.android.com/studio/run/win-usb)). Jidr can't bundle either; it can only say so.

**Updates (D17).** No auto-updater on any OS. Settings › About › Check for updates already asks GitHub's API on click and links the release; on Linux and Windows the link would go to the right asset. Package-manager upgrades (`winget upgrade`, `apt`) come for free. AppImage's zsync update info would be a background updater only if Jidr ran it, so leave it out.

**`xtask release` and `.github/workflows/release.yml`.**

- Linux job (`ubuntu-22.04`): extend `run_linux` to build `jidr-gui`, then make an AppImage and a `.deb` from the same folder. Scan them like the tarball (`scan_linux`: no Google SDK, images or Magisk). Add them to `SHA256SUMS.txt`.
- New Windows job (`windows-latest`):
  - `cargo build --release` with MSVC.
  - The x86_64 helper comes from the Linux job as an artifact (it's a musl ELF, the only ELF allowed, D44).
  - `cargo wix`, then sign (Artifact Signing action or `signtool`).
  - A scan for forbidden files, then `gh release upload`.
  - `xtask release` gets a `run_windows` or the job runs the steps in YAML.
- `.mcpb`: add `linux` and `win32` to `platforms` in `packaging/mcp/manifest.json` with per-platform binaries, or keep separate bundles per OS. D49 left Linux out of the `.mcpb`; revisit.
- Homebrew stays macOS. The site's download page and `/vs/genymotion` gain Linux and Windows.

## 7. CI

| Runner | Builds and unit tests | Emulator tests |
|---|---|---|
| `ubuntu-latest` (x64) | ✅ today | ✅ today: KVM through the udev rule ([2023](https://github.blog/changelog/2023-02-23-hardware-accelerated-android-virtualization-on-actions-windows-and-linux-larger-hosted-runners/), [2024](https://github.blog/changelog/2024-04-02-github-actions-hardware-accelerated-android-virtualization-now-available/)). Watch [runner-images#15441](https://github.com/actions/runner-images/issues/15441) (KVM guest failures on some AWS-placed runners) |
| `ubuntu-24.04-arm` | ✅ could build an arm64 tarball | ❌ no `/dev/kvm` ([runner-images#14062](https://github.com/actions/runner-images/issues/14062)), and no Linux arm64 emulator anyway |
| `windows-2025` / `windows-latest` | ✅ compile, clippy, unit tests | 🟡 unproven. The image turns on Hyper-V and `HypervisorPlatform` with a comment about the Android emulator ([toolset](https://github.com/actions/runner-images/blob/main/images/windows/toolsets/toolset-2025.json)) and ships emulator 37.3.10, but GitHub documents acceleration only for Linux ([runner docs](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)). Spike: boot one x86_64 API 35 image there |
| `windows-11-arm` | 🟡 compile only | ❌ Android isn't on the image ([image](https://github.com/actions/partner-runner-images/blob/main/images/arm-windows-11-image.md)) |
| macOS | ✅ clippy today | ❌ (unchanged, D28) |

**The test suite on Windows is the larger job.**

- About 13 source files write fake `adb`, `emulator`, `simctl`, `pidof` or `sh` programs as `#!/bin/sh` scripts, several guarded by `#[cfg(unix)]`. `jidr-backend::testing` and `jidr-helper::testing` spawn `sh`.
- On Windows these need another fake mechanism: one small Rust "fake tool" binary driven by an environment variable, or `.cmd` files. Until then, `cargo nextest` on Windows runs a subset.
- `TestDaemon` will need the named-pipe transport.
- If the emulator boots on `windows-2025`, add a sharded Windows emulator job like Linux. If it doesn't, add a manual `cargo xtask e2e-windows` release gate on a real Windows PC, like `e2e-mac` (D28).

## 8. Clean room and licensing

- **Clean room:** unchanged. Sources are Google's public emulator and SDK docs, the public SDK manifest, Microsoft's public Win32 and packaging docs, and crate docs. No Google binaries, images, USB drivers or Magisk are bundled on any OS. The Windows and Linux packages get the same forbidden-file scan as the DMG and tarball. The sources this research used are logged in [`docs/clean-room.md`](../clean-room.md).
- **D18 holds:**
  - New GUI dependencies (`rfd`, `arboard`, `open`) go into the GPL crates.
  - New daemon and client dependencies (`sysinfo`, `windows-sys`, maybe `interprocess`) are MIT/Apache and Slint-free.
  - Windows-only GUI code stays in `jidr-ui`. `cargo xtask license-check` needs no change.
  - Slint's GPLv3 option covers open-source distribution in AppImage, Flathub and MSI as it covers the DMG ([licence](https://github.com/slint-ui/slint/blob/master/LICENSE.md)).
  - The WiX toolset's own licence covers the tool, not the MSI it builds.
- **Codec licences:** H.264 through `openh264` brings Cisco's binary-licence conditions (§5). The WebM recorder avoids them.

## 9. Recommended plan

| Phase | Scope | Size |
|---|---|---|
| 0. Decision and spikes | The D52 row below; ADR-0001 per-OS section from a GPU spike (host / auto / swiftshader under `-no-window` on a Linux desktop and a Windows PC); boot an x86_64 image on GitHub's `windows-2025`; confirm the Windows discovery-file folder and `adb push` file modes. **Do first, independent of #50:** replace the deprecated `swiftshader_indirect` in `default_gpu()` and CI with `swiftshader` (or `host` on desktops) | S |
| 1. Linux desktop (x86_64) | `rfd`, `arboard`, `open` in `jidr-ui`; terminal launcher; system theme and reduce motion; window chrome without fake traffic lights; Ctrl in shortcut labels; Simulators section hidden; `gilrs` game controllers enabled on Linux; recording through the emulator's WebM recorder (or the chosen option); AppImage + `.deb` from `xtask release`; `.desktop` file and icons; README, `docs/cli.md`, parity table, site. Strings through `tr!` and translated (D47) | M |
| 2. Windows headless (x86_64) | Named-pipe transport (option A); detached daemon spawn; `.exe` names in `jidr-sdk` and `jidr-client`; `%LOCALAPPDATA%` for data; process control through `sysinfo` instead of `kill`, `pgrep`, `ps`, `top`, `lsof`; WHPX check through `emulator -accel-check`; Windows CI job (build, clippy, the tests that don't need `sh`), then a fake-tool binary so the rest run; `jidr.exe` zip on the release | M |
| 3. Windows app and installer | GUI pieces from phase 1 on Windows (caption buttons, `windows_subsystem`); `jidr-gui.exe` next to `jidr.exe`; MSI via `cargo-wix`, Authenticode signing, winget manifest; Windows emulator tests on CI or `cargo xtask e2e-windows` | M |
| Later | Flathub (sandbox spike); arm64 Linux and Windows when Google ships stable emulator builds (an arm64 Linux tarball builds today on `ubuntu-24.04-arm` but has nothing to run); MP4 off macOS; `.rpm` and package repositories | — |

**Why Linux first.** It's Unix like macOS, so the transport, process control and tests already work. CI already boots emulators there, Full root included. The remaining work is the GUI's desktop glue and packaging, which Windows needs as well, so phase 1 pays for part of phase 3. Windows needs the only change to the daemon's design (the transport), and its end-to-end testing is unproven on hosted runners. Doing it second keeps the risky part apart.

**Why not arm64 hosts.** Linux arm64 has no emulator build from Google at all. Windows arm64 has only a preview package, and Android Studio supports neither. D23's arm64 images would boot natively there, which is attractive (Snapdragon laptops), but nothing can be tested or supported until Google ships a stable build.

## 10. Open questions for the maintainer

1. **Order:** Linux desktop first, then Windows, as recommended? Or Windows headless first because more Android developers use Windows?
2. **Recording off macOS:** the emulator's WebM recorder, H.264 via Cisco's downloaded OpenH264, Media Foundation on Windows, or stay macOS-only?
3. **Windows signing route:** Azure Artifact Signing (individuals only in the US or Canada; organisations in more countries), an OV certificate, SignPath's free OSS signing, or unsigned at first with a SmartScreen note?
4. **Linux formats:** AppImage + `.deb` + tarball enough for the first release? Flathub now, later or never? An apt repository?
5. **Window chrome:** native title bars on Linux and Windows (simplest), or frameless with Jidr-drawn controls per OS (closer to the macOS design, D41)?
6. **GPU default off macOS:** `host` with an automatic `swiftshader` retry, or `auto`, pending the spike?
7. **The `.mcpb`:** one bundle with per-platform binaries, or keep Claude Desktop bundles macOS-only (D49)?
8. **Windows minimum:** Windows 10 22H2 and 11 (what WHPX and Slint support), or 11 only?
9. **Windows arm64:** track Google's preview and add it when stable, or rule it out like Intel Macs?

## 11. Proposed decision row

> Not added to the log. For the maintainer to edit and add once the open questions are settled.

| # | Decision |
|---|---|
| D52 | Linux and Windows (2026-12-xx, #50, amends D15 and D49, research in `docs/research/linux-windows.md`): Jidr supports Apple Silicon macOS, x86_64 Linux and x86_64 Windows. Linux gets the desktop app first: `jidr-gui` in the tarball plus an AppImage and a `.deb`, built on Ubuntu 22.04. Windows follows: the CLI, daemon and MCP first, then the app in an MSI signed with Authenticode, published to winget. On Windows the daemon listens on a per-user named pipe derived from the data directory instead of a Unix socket; the NDJSON protocol doesn't change. Jidr's data lives in `%LOCALAPPDATA%\Jidr` on Windows and the XDG directories on Linux. Windows needs the Windows Hypervisor Platform (AEHD ends 2026-12-31, HAXM is gone). Off macOS the emulator starts with `-gpu host` on desktops and falls back to `swiftshader` when the GPU fails (ADR-0001 gets a section per OS); `swiftshader_indirect` is no longer used. Screen recording off macOS uses <the chosen option>. iOS simulators (D50, D51) stay macOS-only and answer with a typed `sdk` error elsewhere. Linux and Windows on arm64 wait for a stable arm64 emulator from Google; Intel Macs aren't included. Linux emulator tests stay on CI's KVM runners; Windows runs build, clippy and unit tests in CI and either a Windows emulator job or a manual `cargo xtask e2e-windows` gate before release (like D28). |
