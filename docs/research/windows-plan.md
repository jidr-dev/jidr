# Plan: Jidr on Windows x86_64 (#50, phases 2 and 3)

- **Status:** approved plan for D54. Nothing is built yet. The decisions below were settled with the maintainer on 2026-12-05 in two rounds (Q1–Q21).
- **Builds on:** `docs/research/linux-windows.md` (PR #134), sections 2–4, 6, 7, 9 and 10, plus the Linux desktop work, which takes **D55**. The remote-devices research took **D53**. Windows gets **D54**.
- **Evidence:** `cargo check --target x86_64-pc-windows-msvc` on the Mac, 2026-12-05:
  - `jidr-core` and `jidr-adb` compile.
  - `jidr-client` fails with exactly 3 errors, all from the Unix socket: `crates/jidr-client/src/lib.rs:25` (`UnixStream`), `:26` (`tokio::net::unix`) and `:325` (`unix::OwnedReadHalf`).
  - Every other crate stops at C dependencies (`aws-lc-sys`, `libz-sys`, `lz4-sys`, `liblzma-sys`) because there are no MSVC headers on the Mac. Their own code has never been compiled for Windows; the first `windows-latest` job (W7) is where that happens.

## Decisions (settled)

| # | Decision |
|---|---|
| Q1 | Transport: tokio named pipes behind a small transport module (research option A). An `Endpoint` type in `jidr-core`; connect in `jidr-client`, listen in `jidr-daemon`. Unix code is unchanged. |
| Q2 | Pipe security: an owner-only DACL built from SDDL through `windows-sys`, in one small module with a commented local `#[allow(unsafe_code)]`, plus `first_pipe_instance(true)` and `reject_remote_clients(true)`. Reason: the default pipe DACL gives read access to Everyone and the anonymous account; tokio's only hook is `unsafe fn create_with_security_attributes_raw`; `interprocess` parses SDDL safely, but the current user's SID still needs token calls that are `unsafe`, so it wouldn't remove the `unsafe` module (ADR-0005). |
| Q3 | Signing: apply to the SignPath Foundation now. The phase-2 CLI zip ships unsigned and marked preview. The MSI waits for signing, or ships unsigned with a SmartScreen note if SignPath hasn't accepted Jidr by then. |
| Q4 | MSI scope: per-user, in `%LOCALAPPDATA%\Programs\Jidr`, on the user `PATH`, with no admin prompt. |
| Q5 | Minimum OS: Windows 11 x64 is supported and tested. Windows 10 22H2 isn't blocked but is documented as "untested, best effort". |
| Q6 | Windows arm64 is out of scope, with no compile job. Revisit when Google ships a stable arm64 emulator. |
| Q7 | Recording: the same choice as Linux (D55). If Linux uses the emulator's WebM recorder, Windows gets it unchanged. No Media Foundation. |
| Q8 | Process control on Windows only (`cfg(windows)`): `sysinfo` for alive checks, the process tree, RSS and terminate; `netstat -ano -p TCP` parsing for `has_clients`; the emulator console's `kill` before `TerminateProcess`. The Unix code stays as it is. |
| Q9 | Test fakes: a dev-only Rust fake-tool binary driven by a JSON rule file, switched over on every OS (the `#!/bin/sh` fakes go away). `simctl` tests stay `cfg(target_os = "macos")`. |
| Q10 | Windows emulator tests: a spike boots an x86_64 API 35 image on `windows-2025`. If it boots, add a small non-required Windows emulator CI job. If not, add a manual `cargo xtask e2e-windows` release gate (like D28). |
| Q11 | The GUI executable is `jidr-gui.exe`, the same as on Linux. NTFS is case-insensitive, so `Jidr.exe` would be `jidr.exe`. |
| Q12 | Phase 2 ships `jidr-<version>-x86_64-pc-windows-msvc.zip` (preview). Phase 3 adds the MSI and winget and drops "preview". |
| Q13 | Claude Desktop on Windows: `%APPDATA%\Claude\claude_desktop_config.json` and a `jidr.exe` command are handled. The `.mcpb` stays macOS-only for now. |
| Q14 | Folders: `%LOCALAPPDATA%\Jidr\{data,cache,logs}`. On Windows, `dirs::data_local_dir()` and `dirs::cache_dir()` are the same folder, so the research's `%LOCALAPPDATA%\Jidr` would mix data and cache, and cleaning caches would delete the SDK. |
| Q15 | Host setup is advice only: WHPX ("Windows Hypervisor Platform" plus BIOS virtualization) and a Defender exclusion tip, shown in `jidr doctor`, `sdk.status` and the wizard. Jidr never runs `Enable-WindowsOptionalFeature` or `Add-MpPreference`. |
| Q16 | Order: W0–W7 start now, alongside Linux desktop. W8–W9 (the app and installer) start after the Linux desktop PR merges. The only shared file is `jidr-backend/src/lib.rs` (`default_gpu`); whichever PR lands second rebases. |
| Q17 | The decision row is its own: **D54**, amending D15, D28, D32, D49 and D55. |
| Q18 | The `windows` CI job lands non-required, then becomes required in the PR that makes the full suite pass on Windows. A Windows emulator job (if any) stays non-required. |
| Q19 | MSI uninstall runs `jidr.exe daemon stop` (which stops the daemon's emulators) and keeps `%LOCALAPPDATA%\Jidr`. `jidr uninstall --purge` deletes the data. |
| Q20 | winget: the first manifest is a manual PR to `microsoft/winget-pkgs`; after that `komac` in `release.yml` opens the update PR, with a fine-grained token scoped to a fork. No Scoop, no Store. |
| Q21 | Game controllers: `gilrs` on Windows in phase 3, if Linux turns it on. Otherwise it stays macOS-only on both. |

**Settled by the Linux session, reused here:** the GPU default off macOS (replacing the deprecated `swiftshader_indirect`), window chrome, the desktop glue crates (`rfd`, `arboard`, `open`), Ctrl in shortcut labels, hiding the Simulators section off macOS, and recording. When this plan was written those questions had been asked there but not yet answered. W8 follows whatever D55 says.

## Phase overview

| Phase | Scope | Size | Depends on | Mergeable alone |
|---|---|---|---|---|
| W0 | D54, ADR-0005, Windows spikes | S | — | ✅ (docs; the spike branch isn't merged) |
| W1 | `jidr-fake-tool` + `jidr-testkit`; replace every `#!/bin/sh` fake | M | — | ✅ (all OSes, proven on Linux and macOS CI) |
| W2 | `JidrPaths` on Windows, `Endpoint`, Windows-safe capture names | S | — | ✅ |
| W3 | Named-pipe transport, pipe DACL, detached daemon spawn | M | W2 | ✅ |
| W4 | One process-control module; SDK `.exe` paths, WHPX check, Studio SDK path | M | — | ✅ |
| W5 | Backend on Windows: stop, `has_clients`, discovery, hidden consoles, test reaper | M | W4 (W1 for the reaper) | ✅ |
| W6 | `apps/jidr` on Windows: uninstall, Claude Desktop config, doctor | S | W4 | ✅ |
| W7 | `windows` CI job, release zip (preview), docs | M | W1–W6 | ✅ |
| W8 | The app on Windows (reusing Linux's glue) | M | W7, Linux desktop merged | ✅ |
| W9 | MSI, SignPath signing, winget | M | W8, SignPath acceptance (or an unsigned note) | ✅ |
| W10 | Windows emulator tests: CI job or `cargo xtask e2e-windows` | S–M | W0 spike, W7 | ✅ |

W1, W2 and W4 don't depend on each other and can land in any order. W3 needs W2. W5 and W6 need W4. W7 is the first point where Windows CI can go green.

**Total:** about 2 M for headless (W1–W7, as the research estimated) plus 2 M for the app and installer (W8–W9), plus the spikes and W10.

---

## W0 — Decision, ADR and spikes (S)

**Commits**
- `docs: record D54, Jidr on Windows x86_64`: `docs/decisions/log.md` (the row below), and a pointer from D55.
- `docs: ADR-0005, the daemon transport on Windows`: `docs/decisions/0005-windows-transport.md`. It covers the named pipe, the pipe name, the DACL, why not `interprocess`, AF_UNIX or TCP, and why the `unsafe` module is allowed.
- The spike runs on a throwaway branch (`spike/windows-emulator`), using a `workflow_dispatch` workflow on `windows-2025`. It isn't merged; its results go in ADR-0005 and the W10 PR.

**Spikes** (each records a result in ADR-0005 or the D54 PR description)
1. **Boot on `windows-2025`**: `sdkmanager "platform-tools" "emulator" "system-images;android-35;google_apis;x86_64"`, then `emulator -accel-check` (expect `WHPX(...) is installed and usable`), then boot with `-no-window -gpu swiftshader -no-snapshot`, wait for `sys.boot_completed`, then `adb shell getprop`. Record the time to boot and whether it's stable over 3 runs. This decides W10.
2. **The discovery-file folder**: where `pid_<pid>.ini` lands on Windows (expected `%TEMP%\avd\running`, which `std::env::temp_dir()` covers). Also check `%LOCALAPPDATA%\Temp` with a non-default `TEMP`.
3. **`adb push` file modes from Windows**: push a file, then `stat -c %a`. Reading the code shows this isn't a blocker: `crates/jidr-root/src/magisk/env.rs` already runs `chmod -R 755` on the device after `cp -af`, `jidr-helper/src/host.rs` runs `chmod 755` after its push, and `cacerts` sets 755/644. The spike confirms nothing depends on the host mode (the `cfg(unix)` `set_permissions` in `env.rs` becomes dead on Windows, which is fine).
4. **Stopping**: gRPC `setVmState(SHUTDOWN)`, then the console `kill`, then `TerminateProcess` on the tree. Check that each stops `emulator.exe` and its `qemu-system-x86_64.exe` child, and that the console auth token is in `%USERPROFILE%\.emulator_console_auth_token`.
5. **Awkward paths**: `JIDR_HOME` with a space and with non-ASCII characters (as in `C:\Users\Zoë Ali`). The emulator has a history of failing on non-ASCII AVD paths. If it still fails, D54 documents the `JIDR_HOME` workaround and the daemon gives a typed `sdk` error naming it.
6. **C dependencies on `windows-latest`**: `cargo build -p jidr-root -p jidr-daemon` (`aws-lc-sys`, `libz-sys`, `lz4-sys`, `liblzma-sys` with MSVC). Note whether `aws-lc-sys` needs NASM or CMake on the runner, or uses its prebuilt objects.
7. **The fake tool's build cost** (feeds W1): the time for `escargot` to build `jidr-fake-tool` from a test, cold and warm.

**Protocol:** none. **Tests:** none (spike only). **Docs:** the decisions log, ADR-0005, and `docs/clean-room.md` (Microsoft's public named-pipe, security-descriptor, process-creation and WiX docs, the SignPath docs).

**Draft D54 row**

> | D54 | Windows x86_64 (2026-12-xx, #50, amends D15, D28, D32, D49 and D55, plan in `docs/research/windows-plan.md`, ADR-0005): Jidr supports x86_64 Windows 11 (Windows 10 22H2 isn't blocked but is untested). The CLI, daemon and MCP ship first as `jidr-<version>-x86_64-pc-windows-msvc.zip` (preview), then the app (`jidr-gui.exe`) in a per-user MSI under `%LOCALAPPDATA%\Programs\Jidr`, Authenticode-signed through the SignPath Foundation and published to winget; Scoop, the Microsoft Store and the `.mcpb` are left out. On Windows the daemon listens on the named pipe `\\.\pipe\jidr-<16 hex digits of the SHA-256 of its data directory>`, readable and writable only by the current user and refusing remote clients; the NDJSON protocol doesn't change. Jidr's folders are `%LOCALAPPDATA%\Jidr\data`, `cache` and `logs`; Android Studio's SDK is read from `%LOCALAPPDATA%\Android\Sdk` (read-only, D3). The emulator needs the Windows Hypervisor Platform (AEHD ends 2026-12-31, HAXM is gone); Jidr says how to turn it on and never changes Windows settings itself. Process control uses `sysinfo` on Windows only. GPU mode, window chrome and screen recording follow D55. iOS simulators stay macOS-only, USB phones need the maker's USB driver, and Windows arm64 waits for a stable arm64 emulator from Google. CI builds and tests on `windows-latest`; emulator tests run <on `windows-2025` / through `cargo xtask e2e-windows` on a Windows 11 PC before release>. |

---

## W1 — A Rust fake tool for tests, on every OS (M)

There are 13 files with `#!/bin/sh` fakes: `jidr-backend/src/aosp.rs`, `jidr-client/tests/client.rs`, `jidr-daemon/src/{simulator,testing}.rs`, `jidr-daemon/tests/{file_sync,stop_sync}.rs`, `jidr-helper/src/testing.rs`, `jidr-root/src/{adb_ready,cacerts/mod,magisk/grant}.rs`, `jidr-root/tests/common/mod.rs`, `jidr-sdk/src/install.rs` and `jidr-simctl/tests/slim.rs`. There are also two `Command::new("sh")` calls (`jidr-backend/src/testing.rs` and its test). The fakes are small `case "$1"` tables: skip the `-s <serial>` pairs, then print to stdout or stderr, exit with a code, or touch or check a file.

**Commits**
1. `test: add jidr-fake-tool and jidr-testkit`
   - `crates/jidr-fake-tool` is a bin crate (`publish = false`, Apache-2.0, std plus `serde_json` only). When it runs as `<dir>/<name>[.exe]`, it reads `<dir>/<name>.fake.json`, an ordered list of rules: `{ "args": ["shell", "*"], "skip_serial": true, "if_exists": "<path>", "stdout": "...", "stderr": "...", "exit": 0, "touch": "<path>", "sleep_ms": 0, "log_args_to": "<path>" }`. The first matching rule wins, with a default rule at the end. It also has a `reap <list-file>` mode, which replaces the `sh` reaper in `jidr-backend::testing` (W5).
   - `crates/jidr-testkit` is a dev-only lib (`publish = false`). `install_fake(dir, name, rules) -> PathBuf` copies the fake-tool executable as `name` plus `EXE_SUFFIX` and writes the rule file. It finds the executable through `$JIDR_FAKE_TOOL` (CI and `xtask ci` build it once and set it), else builds it once per process with `escargot` (MIT/Apache) into the workspace target dir. Unit tests cover rule matching.
2. `test(sdk,backend,daemon,client,root,helper): replace the sh fakes with jidr-fake-tool`. One mechanical commit, or one per crate if review prefers. The `#[cfg(unix)]` guards that exist only for the fakes go. `jidr-simctl/tests/slim.rs` and the `simulator.rs` fakes keep `cfg(target_os = "macos")` but use the fake tool too, so there's one mechanism.
3. `ci: build jidr-fake-tool once and export JIDR_FAKE_TOOL`: `.github/workflows/ci.yml` and `xtask` `ci`.

**New dependencies:** `escargot` (MIT/Apache-2.0), dev-only in `jidr-testkit`. No Slint (D18 holds).
**Protocol:** none.
**Tests:** they're the tests. Linux and macOS CI prove the fakes before Windows exists. This is the regression proof that the switch-over changed no behaviour.
**Docs:** `CONTRIBUTING.md` (how to write a fake), `AGENTS.md` (repo map: the two new crates).
**Risks:** `escargot`'s runtime build under `nextest`'s process-per-test model (spike 7; `JIDR_FAKE_TOOL` avoids it in CI). Fakes that rely on shell features beyond the rule set: there are none in the files read, but the port may turn up one (for example `while` loops reading stdin). Add a rule field rather than bring `sh` back.

---

## W2 — Paths and endpoint (S)

**Commits**
1. `feat(core): Windows folders under %LOCALAPPDATA%\Jidr`: in `crates/jidr-core/src/paths.rs`, `JidrPaths::discover` uses `JidrPaths::under(dirs::data_local_dir()/Jidr)` on `cfg(windows)`, giving `data`, `cache` and `logs`. macOS and Linux don't change. Doc comments on the fields name all three OSes.
2. `feat(core): Endpoint, the daemon's address on each OS`:
   - `pub enum Endpoint { Unix(PathBuf), Pipe(String) }` with `Display`.
   - `JidrPaths::endpoint()` replaces `JidrPaths::socket()`. On Unix it's `data/daemon.sock`. On Windows it's `\\.\pipe\jidr-` plus the first 16 hex digits of the SHA-256 of the lowercased data-dir path. Because the name comes from the data dir, `JIDR_HOME` still keeps tests apart.
   - The name derivation is a plain function, compiled and unit-tested on every OS.
   - `socket()` stays one release as a deprecated alias if anything outside the workspace uses it (nothing found).
3. `fix(core): capture names safe on Windows`: `capture_path` also replaces `< > | ? *` and avoids reserved device names (`CON`, `NUL`, `COM1` and so on), on every OS, so files stay portable. Regression test.

**New dependencies:** `sha2` and `hex` move into `jidr-core` (already workspace deps, MIT/Apache).
**Protocol:** none yet (W3).
**Tests:** unit tests for the layout (`data`, `cache` and `logs` differ: Q14), the pipe name (stable, 16 hex digits, different for different `JIDR_HOME`), and capture names.
**Docs:** `docs/cli.md` (where Jidr keeps files, a Windows row).
**Risks:** none notable.

---

## W3 — Named-pipe transport (M)

**Commits**
1. `refactor(client,daemon): speak NDJSON over any AsyncRead/AsyncWrite`. No behaviour change.
   - `jidr-client`: `Client.writer` holds `Box<dyn AsyncWrite + Send + Unpin>`; `handshake` and `read_loop` take generic halves.
   - `jidr-daemon/src/server.rs`: `handle_connection` takes generic halves.
   - Every `paths.socket().exists()` readiness check (about 15 sites, in tests, `jidr-daemon/src/testing.rs`, `apps/jidr/src/main.rs` `before_connect`, `apps/jidr/src/uninstall.rs` and `jidr-ui/src/player/mod.rs` `follow_logcat`) becomes `jidr_client::is_listening(&endpoint)`.
2. `feat(client): connect over a named pipe on Windows`: a new `crates/jidr-client/src/transport.rs`.
   - `connect(&Endpoint) -> (Reader, Writer)`. On Unix this is `UnixStream::connect` + `into_split` as today. On Windows it's `ClientOptions::new().open(name)`, retried while `ERROR_PIPE_BUSY` (231) until a short deadline, then `tokio::io::split`.
   - `is_listening`: `NotFound` means no daemon; busy or opened means listening.
   - `is_unavailable` maps `ERROR_FILE_NOT_FOUND`.
   - `shutdown_daemon` waits until the endpoint stops listening instead of waiting for the socket file to vanish.
3. `feat(daemon): listen on an owner-only named pipe on Windows`: a new `crates/jidr-daemon/src/transport.rs` with a `Listener` enum and `accept()`.
   - On Windows the first instance uses `ServerOptions::new().first_pipe_instance(true).reject_remote_clients(true)`. Failure with `PermissionDenied` becomes `JidrError::busy("another Jidr daemon is listening on …")`, the same message as Unix.
   - The accept loop creates the next instance before handing off the connected one (tokio's documented pattern), so there's always a listening instance.
   - The stale-socket removal, the 104-byte path limit and mode 0600 stay `cfg(unix)` in `server.rs` `bind`.
4. `feat(daemon): pipe DACL for the current user only`: `crates/jidr-daemon/src/transport/pipe_security.rs`, `cfg(windows)`, with a module-level `#![allow(unsafe_code)]` and a comment on why (Q2).
   - It reads the user SID (`OpenProcessToken`, `GetTokenInformation(TokenUser)` and `ConvertSidToStringSidW`).
   - It builds `D:P(A;;GA;;;<sid>)` with `ConvertStringSecurityDescriptorToSecurityDescriptorW`, wraps it in `SECURITY_ATTRIBUTES` for `create_with_security_attributes_raw`, and frees it with `LocalFree` in a `Drop` guard.
   - A `describe(handle) -> String` (via `GetSecurityInfo`) exists for the test.
5. `feat(client): start the daemon detached on Windows`: in `spawn_daemon`, `creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)` on `cfg(windows)` (`process_group(0)` stays on Unix). `bundled_jidr` looks for `jidr` plus `EXE_SUFFIX` next to the exe. `same_file` on Windows keeps `canonicalize`. A new test covers `jidr-gui.exe` next to `jidr.exe`.

**New dependencies:** `windows-sys` (MIT/Apache-2.0), `cfg(windows)` only, in `jidr-daemon`. Features: `Win32_Security`, `Win32_Security_Authorization`, `Win32_System_Threading`, `Win32_Foundation`. No Slint. tokio already has `net`.
**Protocol:** the wire format doesn't change. The changelog gets this row:

> | 0.1 (transport) | On Windows the daemon listens on the named pipe `\\.\pipe\jidr-<16 hex>` (SHA-256 of the data directory), readable and writable only by the current user, remote clients refused; framing, methods and errors are unchanged. `daemon.status.socket` holds the pipe name there. |

The Transport section's "Socket" bullet gets a Windows sentence.

**Tests**
- Existing: the client, daemon and MCP suites run unchanged on Unix through the generic halves. The conformance test's 0600 check stays `cfg(unix)`.
- New, cross-platform: a second daemon on the same endpoint fails with `busy`; `shutdown_daemon` ends with `is_listening == false`.
- New, `cfg(windows)` (they run on `windows-latest` from W7):
  - The DACL `describe()` contains exactly one ACE, for the current user's SID.
  - Two `JIDR_HOME`s get two pipes.
  - Regression: a client connecting while the daemon is between instances is retried, not refused.

**Docs:** `docs/control-protocol.md` (Transport, changelog), ADR-0005 (from W0), and the regenerated protocol doc, only if the `daemon.status` schema text names a socket path (`JIDR_UPDATE_DOCS=1` in CI, not locally).
**Risks**
- Named-pipe instance churn under many concurrent clients: the MCP server, the GUI and its logcat follower each open connections. Test with 32 parallel connects.
- If the CLI runs inside a job object that kills children (some CI shells, Windows Terminal profiles), the detached daemon dies with the parent. `CREATE_BREAKAWAY_FROM_JOB` only works where the job allows breakaway. Spike in W7 CI; the daemon's idle exit (D4) means a lost daemon is restarted on the next call anyway.

---

## W4 — One process-control module and the SDK on Windows (M)

Today there are three copies of "is this pid alive / kill it": `jidr-sdk/src/avd.rs` `process_alive` (`kill -0`), `jidr-backend/src/aosp.rs` `process_alive`, `kill` and `kill_tree`, and `apps/jidr/src/uninstall.rs` `alive` and `kill`.

**Commits**
1. `refactor(sdk): one process module for alive, tree, kill and footprint`: `crates/jidr-sdk/src/host/process.rs` (or `host.rs` split) with `alive(pid)`, `tree(pid)`, `terminate(pid, Hard|Soft)` and `footprint_mb(pid)`.
   - The Unix bodies are moved verbatim (`kill`, `pgrep`, `top` and `/proc`).
   - `avd::process_alive`, `aosp::{process_alive, kill, kill_tree}` and `uninstall::{alive, kill}` call it.
   - No behaviour change on Unix.
2. `feat(sdk): process control on Windows with sysinfo`: the `cfg(windows)` bodies.
   - `sysinfo::System::refresh_processes_specifics` for `alive` and for `tree` (children by `parent()`).
   - `Process::kill_with(Signal::Kill)`, which is `TerminateProcess`, for `terminate`; `Soft` has no Windows meaning and falls back to hard after the console kill in W5.
   - `memory()` (working set) for `footprint_mb`. Document that WHPX guest RAM may not show in the working set, so `host.budget` can under-measure. Spike 1 records the numbers next to Task Manager's.
3. `feat(sdk): find the SDK's tools and Android Studio's SDK on Windows`: in `crates/jidr-sdk/src/sdk.rs`:
   - `Sdk::emulator()` returns `emulator/emulator` plus `EXE_SUFFIX`; `Sdk::adb()` returns `platform-tools/adb` plus `EXE_SUFFIX`.
   - `Sdk::studio()` defaults to `dirs::data_local_dir()/Android/Sdk` on Windows, after `ANDROID_HOME` and `ANDROID_SDK_ROOT`.
   - `install.rs`: check that the extracted Windows archives contain `emulator.exe` and `adb.exe` (a `has_emulator` test with a fake zip that has `.exe` names).
4. `feat(sdk): check WHPX on Windows and say how to turn it on`: in `crates/jidr-sdk/src/host.rs`:
   - `hypervisor_available()` on Windows runs `emulator -accel-check` once per process (cached) and looks for `WHPX(` … `is installed and usable`.
   - `whpx_problem()` and `whpx_advice()` mirror `kvm_problem` and `kvm_advice`. The advice is to turn on "Windows Hypervisor Platform" in Windows Features, turn on virtualization in the BIOS/UEFI, and restart. Plus a one-line tip about a Defender exclusion for `%LOCALAPPDATA%\Jidr` (Q15; Defender's exclusions can't be read without admin, so it's a tip, not a check).
   - `sdk.status` and the wizard show it the way they show KVM advice.

**New dependencies:** `sysinfo` (MIT), `cfg(windows)` only, in `jidr-sdk`. No Slint.
**Protocol:** none. `sdk.status` already carries hypervisor advice text; if the field is named for KVM (`kvm_problem` or similar), add a neutral `hypervisor_problem` additively and changelog it, keeping the old field.
**Tests**
- Unit tests for `parse_accel_check` with the documented sample lines (`WHPX(10.0.22631) is installed and usable.`, an AEHD line, a failure line) on every OS.
- `whpx_advice` text.
- The process module on every OS: spawn the fake tool in a `sleep_ms` rule, check `alive`, `tree` and `terminate`. This covers Windows from W7.
**Docs:** `docs/cli.md` (`jidr doctor` on Windows), the README's requirements.
**Risks:** `emulator -accel-check` takes about a second; keep it off hot paths (cache it, never call it per `device.list`).

---

## W5 — The backend on Windows (M)

**Commits**
1. `feat(backend): hide console windows for every child process on Windows`.
   - A small extension trait, `jidr_core::process::NoConsole::no_console(&mut self) -> &mut Self`, for `std::process::Command` and `tokio::process::Command`. It sets `CREATE_NO_WINDOW` (0x08000000) on `cfg(windows)` and does nothing elsewhere.
   - It's applied in `jidr-adb` (every `adb` call), `jidr-sdk` (`sdkmanager`-free installs, `-accel-check`, PowerShell memory query), `jidr-backend` (`emulator`), `jidr-daemon` and `apps/jidr`.
   - Without it, a windowless daemon or GUI pops a console window for each `adb.exe` call.
   - `jidr-core` gains no dependency: `creation_flags` takes a `u32`.
2. `feat(backend): stop the emulator on Windows`: `aosp.rs` `stop` keeps gRPC `setVmState(SHUTDOWN)` first, then tries the console `kill` (`console.rs` `kill`, already there), then `host::process::terminate` on the tree. The order is the same on Unix, where the console step is new but harmless; it can stay Windows-only if review prefers.
3. `feat(backend): has_clients on Windows`: `aosp.rs` `has_clients` on `cfg(windows)` runs `netstat -ano -p TCP` (hidden console). It parses lines with `ESTABLISHED` whose local or remote endpoint is `127.0.0.1:<grpc_port>` and excludes our pid and the emulator's tree. The parser is a pure function, tested on every OS with captured `netstat` output.
4. `feat(backend): emulator discovery on Windows`: `discovery.rs` `discovery_dirs` gets a `cfg(windows)` branch with the folder confirmed by spike 2 (expected `temp_dir()/avd/running`), and stops looking at `/tmp/android-$USER` and `XDG_RUNTIME_DIR` there.
5. `test(backend): Windows-safe orphan reaper`: `testing.rs` `kill_avd` and `kill_orphans` use `host::process` and `sysinfo`'s command line instead of `ps`/`kill`. The reaper spawns `jidr-fake-tool reap <list>` instead of `sh` (from W1).

**GPU:** `lib.rs` `default_gpu` follows D55. If D55 says `host` with a `swiftshader` retry, Windows uses the same code. On CI (`windows-2025`, no GPU), `JIDR_TEST_GPU=swiftshader` or the retry covers it.
**New dependencies:** none beyond W4.
**Protocol:** none.
**Tests:**
- Unit tests for the `netstat` parser and `discovery_dirs` (Windows branch, through a pure helper taking `temp_dir`).
- The `args` tests, unchanged.
- The stop order with a fake gRPC/console, where tests already exist; otherwise the emulator tests (W10) cover it.
**Docs:** none beyond W7.
**Risks**
- `netstat` output is localized on non-English Windows ("HERGESTELLT"). Match the state column by position and the numeric pid, not the English word, or call `netstat -ano -p TCP` and match only lines containing `:<port>` on both ends with the pid column. If that proves fragile, fall back to `GetExtendedTcpTable` through `windows-sys` in the same commented `unsafe` pattern. That needs a second maintainer OK, so ask before doing it.
- Open-file locks: Windows can't delete or rename files another process holds. `device.delete` and `device.clone` of a running device are already refused. Watch `devices.json` atomic writes (`rename` over a file someone has open) and snapshot deletes in W10.

---

## W6 — `apps/jidr` on Windows (S)

**Commits**
1. `feat(cli): uninstall and Claude Desktop config on Windows`: in `apps/jidr/src/uninstall.rs`:
   - `mcp_config_paths` adds `dirs::config_dir()/Claude/claude_desktop_config.json` (`%APPDATA%\Claude\…`) on Windows.
   - `is_jidr_server` accepts `jidr.exe` and `jidr` (file stem compared case-insensitively on Windows).
   - `run` uses `host::process` (W4) instead of `kill`.
   - Before removing logs, it runs `adb kill-server`, so the adb server (which inherits handles) doesn't keep `daemon.log` open.
   - `safe_to_remove` tests use Windows-shaped paths.
2. `feat(cli): jidr doctor on Windows`: the WHPX check and advice, the Defender tip, the Windows version from `RtlGetVersion`-free sources (`cmd /c ver` with a hidden console, or the `sysinfo` OS version), and a note when the build is below Windows 11.

**Protocol:** none. **Dependencies:** none new.
**Tests:** unit tests for `mcp_config_paths`, `is_jidr_server` with `C:\…\jidr.exe`, and the Windows doctor text.
**Docs:** `docs/mcp.md` (Claude Desktop config path on Windows), `docs/cli.md` (`doctor`, `uninstall`).
**Risks:** none notable.

---

## W7 — Windows CI and the preview zip (M)

**Commits**
1. `ci: build, lint and test on windows-latest`: a new `windows` job in `.github/workflows/ci.yml`.
   - Rust toolchain from `rust-toolchain.toml`, then `cargo build --workspace`.
   - `cargo clippy --workspace --all-targets -- -D warnings`.
   - `cargo nextest run --workspace` with `JIDR_FAKE_TOOL` set.
   - fmt, the licence check, the skills check and the i18n check stay on Linux; they aren't OS-specific.
   - The job is non-required at first (Q18). The suite will show the remaining Unix assumptions (expect a short tail of `#[cfg(unix)]` test fixes in this PR).
2. `ci: make the windows job required`: in the PR where the suite is green. Branch protection is changed by the maintainer.
3. `feat(xtask): release zip for Windows`: in `xtask/src/release.rs`:
   - `run` gets a `cfg!(windows)` branch calling `run_windows`: release build of `jidr.exe`.
   - `assemble_windows` puts `jidr.exe`, `helpers/x86_64/jidr-helper` (the musl ELF, downloaded from the Linux job's artifact), `LICENSE`, `NOTICE` and `README.txt` into `jidr-<version>-x86_64-pc-windows-msvc.zip`, plus a `.sha256`.
   - `scan_windows` reuses `scan_tree` and `classify_name`/`classify_content`, adding the Windows names: `emulator.exe`, `adb.exe`, `AdbWinApi*.dll`, `qemu-system-*.exe`, `*.img`, Magisk. The only ELF allowed is the helper (D44); the only PE allowed is `jidr.exe`.
4. `ci(release): Windows job uploads the preview zip`: a `windows` job in `.github/workflows/release.yml` (`windows-latest`, `needs:` the Linux job for the helper artifact). It runs `cargo xtask release`, then `gh release upload`, and adds the files to `SHA256SUMS.txt`. Unsigned (Q3).
5. `docs: Windows preview`, covering:
   - README (install, requirements: Windows 11, WHPX, the USB driver note for phones);
   - `docs/cli.md`;
   - `docs/parity.md` (a Windows column: iOS simulators ❌, recording per D55, everything else ✅);
   - `CONTRIBUTING.md` (Windows dev setup: Visual Studio Build Tools, what spike 6 says about NASM/CMake);
   - `AGENTS.md` (Windows CI, the new crates);
   - `skills/jidr/SKILL.md` (installing on Windows, `jidr.exe` on `PATH`), then run `cargo xtask skills-check`;
   - the site's download page.

**Dependencies:** none new. **Protocol:** none.
**Tests:** this phase is the Windows test run. Everything that doesn't need an emulator runs on `windows-latest`. What can't run: `jidr-simctl` and `simulator.*` (macOS-only), and the emulator-feature tests (W10).
**Risks:** C dependencies on MSVC (spike 6). Path-length issues in tests' temp dirs (`tempfile` under `%TEMP%` plus deep AVD trees under 260 characters; enable long paths in CI with `git config core.longpaths true` if needed). Line endings in golden files: add a `.gitattributes` `* text=auto eol=lf` for fixtures if any test compares bytes.

---

## W8 — The app on Windows (M, after the Linux desktop PR)

**Reused from Linux unchanged:** `rfd` pickers (`widgets/gps.rs` `choose_file`, `widgets/sync.rs` `choose_folder`, `root/cacerts/mod.rs` `choose_file`, `phones.rs` `choose`), `arboard` clipboard (`settings/mod.rs` `copy_text`, `recording.rs` `copy_image`, `player/session.rs`), `open` for URLs and reveal, the native-chrome or frameless decision, Ctrl shortcut labels, the hidden Simulators section, recording, and the gamepad `cfg`.

**Commits**
1. `feat(gui): Windows executable, icon and version info`: in `apps/jidr-gui`:
   - `#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]`.
   - `build.rs` with `embed-resource` (MIT/Apache) or `winresource` (MIT), for `assets/windows/jidr.ico` (made from the existing design assets) and the file version.
   - The binary is `jidr-gui.exe`.
2. `feat(ui): Windows desktop glue`: in `crates/jidr-ui`:
   - `phones.rs` `in_terminal` uses `wt.exe -- adb -s <serial> shell` when Windows Terminal exists, else `cmd /c start "" adb …`.
   - `app.rs` `system_dark` and `system_reduce_motion` read `HKCU\…\Themes\Personalize\AppsUseLightTheme` and `HKCU\Control Panel\Desktop\WindowMetrics\MinAnimate` through `winreg` (MIT), unless the Linux work already moved to Slint's color-scheme for every non-macOS OS. If so, only reduce motion is new.
   - All strings go through `tr!` and `@tr`; run `cargo xtask i18n`, then add translations (the Arabic rules in `crates/jidr-ui/i18n/README.md`).
3. `feat(widgets): game controllers on Windows`: `jidr-widgets/src/gamepad/host.rs` adds `windows` to the `cfg` list (Q21, if Linux enabled it), plus a test with `gilrs`'s dummy backend if one exists.

**New dependencies:** `embed-resource`/`winresource` (build-dep of `jidr-gui`, GPL crate) and `winreg` (`cfg(windows)` in `jidr-ui`, GPL crate). D18 is fine: GUI-only crates. `cargo xtask license-check` doesn't change.
**Protocol:** none.
**Tests:** `jidr-ui` unit tests on `windows-latest`. `player_emulator` runs only with W10. UI checks by hand on a Windows 11 PC (the W10 gate).
**Docs:** README screenshots, `docs/parity.md`.
**Risks:** Slint's renderer on Windows (Skia/FemtoVG D3D/GL) under RDP or VMs: fall back to `SLINT_BACKEND=winit-software` and document it. High-DPI scaling of the player's pixel-exact frames (ADR-0001 sizes): check at 150% scaling.

---

## W9 — MSI, signing and winget (M)

**Commits**
1. `feat(packaging): per-user MSI with cargo-wix`: `packaging/windows/main.wxs` (WiX v3.14, which is on `windows-latest`). It has:
   - `InstallScope="perUser"`, installing to `LocalAppDataFolder\Programs\Jidr`, with HKCU registry key paths (ICE38/ICE64 for per-user components);
   - `jidr.exe` and `jidr-gui.exe`;
   - an `Environment` element adding the folder to the user `PATH`;
   - a Start-menu shortcut "Jidr" to `jidr-gui.exe`;
   - `MajorUpgrade` with a fixed `UpgradeCode`;
   - an uninstall custom action running `jidr.exe daemon stop` (no elevation; Q19);
   - no data removal.
   - `xtask` `run_windows` builds the MSI after the zip. `scan_windows` scans an administrative extract (`msiexec /a … TARGETDIR=…`).
2. `ci(release): sign Windows binaries and the MSI with SignPath`: `release.yml` uploads `jidr.exe` and `jidr-gui.exe` to SignPath (`signpath/github-action-submit-signing-request`), builds the MSI from the signed files, then signs the MSI. Without the SignPath secrets, the job ships unsigned with a warning in the summary, the same pattern as D32's unsigned DMG.
3. `ci(release): winget update with komac`: after the first manual `microsoft/winget-pkgs` PR (`Jidr.Jidr`, `Scope: user`, `InstallerType: wix`), a step runs `komac update Jidr.Jidr --version … --urls …msi --submit` with a fine-grained token scoped to the fork (Q20). `komac` is GPL-3.0, run as a CI tool, not linked.
4. `docs: Windows installer`, covering the README (MSI, winget, "preview" removed), `docs/parity.md`, the site, `SECURITY.md` (the signing identity), `skills/jidr`, and D54 updated with the signing result.

**Dependencies:** tools only: `cargo-wix` (MIT/Apache), WiX v3 (MS-RL; it covers the tool, not the MSI), `komac`.
**Protocol:** none.
**Tests:** install, upgrade and uninstall the MSI in CI (`msiexec /i … /qn`, check `jidr.exe --version` on a new shell's `PATH`, `msiexec /x … /qn`, check `%LOCALAPPDATA%\Jidr` remains). This is a release-job smoke test.
**Risks**
- SignPath's acceptance and lead time.
- Whether SignPath shows "SignPath Foundation" as the publisher (expected), which SmartScreen reputation then builds on.
- WiX per-user ICE validation warnings.
- Defender false positives on an unsigned or new-reputation `jidr.exe`, which spawns processes and opens pipes. Submit to Microsoft's false-positive portal if hit.

---

## W10 — Windows emulator tests (S–M)

The shape depends on spike 1:
- **If `windows-2025` boots the emulator:** add an `emulator-windows` job in `ci.yml`, API 35 only, with the daemon and root shards (`-E` filters like the Linux matrix), `JIDR_TEST_IMAGE=system-images;android-35;google_apis;x86_64`, GPU `swiftshader`, `--retries 1`. It's non-required (Q18).
- **If it doesn't:** `feat(xtask): e2e-windows release gate`: `xtask/src/main.rs` gets `e2e-windows`, mirroring `e2e_mac`. On a Windows 11 PC it runs every crate's `--features emulator` tests with an x86_64 image, plus a scripted check of the MSI install and the GUI launch. D28 and the release checklist name it.

**Tests that matter most here:** Full root (Magisk) end to end (it confirms spike 3), stop and hibernate (spike 4, file locks), `device.clone` copy-on-write (full copies on NTFS: `cow::reflink_tree` stays `false`), `physical_device` with a USB phone and an OEM driver (manual), and `player_emulator`.
**Docs:** `AGENTS.md` (Tests section), `CONTRIBUTING.md`.

---

## Cross-cutting

**D18 / licences.** New Apache-side dependencies: `windows-sys` (MIT/Apache, daemon), `sysinfo` (MIT, sdk), `escargot` (MIT/Apache, dev-only), and `sha2`/`hex` moved into `jidr-core`. GPL side: `winreg` and `embed-resource`/`winresource`. No Apache crate gains Slint. `cargo xtask license-check` is unchanged.

**Never-crash rule.** No `unwrap` in the new code. The one `unsafe` module (`pipe_security.rs`) is small, commented and Windows-only, as AGENTS.md allows. Every Win32 error becomes a typed `JidrError`.

**Clean room.** Sources: Microsoft's public named-pipe, security-descriptor, process-creation, WiX and winget docs; Google's emulator docs (accel-check, console `kill`, discovery behaviour observed in spikes); crate docs. No Google binaries, USB drivers or images in any Windows artifact (`scan_windows`). Log the sources in `docs/clean-room.md` (W0).

**Protocol.** One changelog row (W3). Possibly an additive `hypervisor_problem` (W4). Nothing else changes on the wire.

**What stays macOS-only.** iOS simulators (`simulator.*`, typed `sdk` error), VideoToolbox MP4 (D13), Homebrew, the `.mcpb`.

**Out of scope.** Windows arm64, the Microsoft Store/MSIX, Scoop, Media Foundation recording, Dev Drive/ReFS block cloning for copy-on-write (a later spike), and an auto-updater (D17).

## Open risks to watch (ranked)

1. **The emulator doesn't boot on `windows-2025`.** Then W10 is a manual gate and Windows emulator regressions surface only at release time.
2. **SignPath acceptance.** It may delay the signed MSI; the fallback is unsigned with a note.
3. **Detached daemon and job objects** (W3).
4. **`netstat` localization** (W5).
5. **Non-ASCII user folders** (spike 5).
6. **Working-set RSS under-counting WHPX guest RAM** (W4), which makes the RAM budget (D42) optimistic on Windows.
7. **The fake-tool switch-over is a large mechanical diff** (W1). Keep it behaviour-neutral and land it before the Windows work so Linux and macOS CI vouch for it.
