# ADR-0005: The daemon transport on Windows

- **Status:** Accepted (2026-12-05, D54). Spike results are below.
- **Issue:** #50. Plan: [`docs/research/windows-plan.md`](../research/windows-plan.md), decisions Q1 and Q2, phases W2 and W3. Research: [`docs/research/linux-windows.md`](../research/linux-windows.md) §4.
- **Built in:** W2 (the `Endpoint` type and the pipe name, in `jidr-core`) and W3 (the client and daemon transport, the pipe's DACL).

## Context

The GUI, the CLI and the MCP server talk to `jidr daemon` over JSON-RPC 2.0 as NDJSON ([control-protocol.md](../control-protocol.md)). On macOS and Linux the byte stream is a Unix domain socket at `<data>/daemon.sock`. `crates/jidr-daemon/src/server.rs` `bind` makes the socket private (mode `0600` in the user's own data directory), refuses to start when another daemon already answers on it (`busy`), and removes a stale socket file.

None of that exists on Windows:

- tokio's `UnixStream` and `UnixListener` are Unix-only. Windows AF_UNIX support never landed in tokio, mio or std.
- `cargo check --target x86_64-pc-windows-msvc` shows the socket as the only thing `jidr-client` can't compile on Windows (three errors, all `UnixStream` and `tokio::net::unix`).
- Windows has no file mode. Access to a pipe is decided by its security descriptor, and the default one is too open: Microsoft documents that it grants full control to LocalSystem, administrators and the creator owner, and **read access to the Everyone group and the anonymous account**. A daemon whose answers carry device state, file paths and logcat must not be readable by other accounts.

The protocol itself, its framing and its errors stay the same. Only the transport under it changes.

## Decision

### 1. A named pipe, behind a small transport module

- On Windows the daemon listens on a **named pipe** through `tokio::net::windows::named_pipe`. On Unix the socket code doesn't change.
- `jidr-core` gets `enum Endpoint { Unix(PathBuf), Pipe(String) }` and `JidrPaths::endpoint()` (replacing `socket()`). `jidr-client` connects to an `Endpoint` and `jidr-daemon` listens on one. Both speak NDJSON over generic `AsyncRead`/`AsyncWrite` halves, so the protocol code has no `cfg`.
- No new dependency on the transport path itself: tokio's `net` feature already has named pipes.

### 2. The pipe name

`\\.\pipe\jidr-<h>`, where `<h>` is the first 16 hex digits of the SHA-256 of the data directory's path, lowercased (UTF-8).

- **Derived from the data directory**, like the Unix socket path, so `JIDR_HOME` still keeps test daemons and users apart, and two data directories never share a daemon.
- **Hashed**, because a pipe name may contain any character but a backslash and the whole name is limited to 256 characters. A path has backslashes and can be long; the hash is neither.
- **Lowercased**, because both pipe names and NTFS paths are case-insensitive: `C:\Users\Zoë` and `c:\users\zoë` are the same folder and must reach the same daemon.
- **16 hex digits** (64 bits) is short enough to read in `daemon.status` and logs, and a collision between two data directories on one PC is negligible.
- The derivation is a plain function, compiled and unit-tested on every OS.

### 3. Only the current user can open it

Every pipe instance is created with an owner-only DACL:

```text
D:P(A;;GA;;;<the current user's SID>)
```

- `D:P` is a protected DACL (nothing inherited). The one ACE grants generic all to the user who runs the daemon. Nobody else gets an ACE, so nobody else gets access: not Everyone, not the anonymous account, and not other accounts on the PC.
- This is the Windows counterpart of mode `0600`. It is per user, like the Unix socket: the same account in a second session can connect, which matches Unix. (Microsoft's guidance for keeping other sessions out is the logon SID; per-user is what Jidr wants.)
- The same descriptor is passed to every instance the accept loop creates, not just the first.

### 4. One commented `unsafe` module builds it

AGENTS.md denies `unsafe` by default and lets a crate allow it locally with a comment explaining why. This is that case:

- tokio's only way to give a pipe a security descriptor is `ServerOptions::create_with_security_attributes_raw`, an `unsafe fn` taking a raw `SECURITY_ATTRIBUTES` pointer. `create()` uses the default descriptor from §Context.
- The descriptor needs the current user's SID, which comes from the process token: `OpenProcessToken`, `GetTokenInformation(TokenUser)` and `ConvertSidToStringSidW`. These are Win32 calls with no safe wrapper in std or tokio.
- The SDDL string becomes a descriptor through `ConvertStringSecurityDescriptorToSecurityDescriptorW` and is freed with `LocalFree`.

So all of it lives in one file, `crates/jidr-daemon/src/transport/pipe_security.rs`:

- `cfg(windows)` only, with a module-level `#![allow(unsafe_code)]` and a comment saying why (this section).
- It depends on `windows-sys` (MIT/Apache-2.0), `cfg(windows)` only, with the `Win32_Foundation`, `Win32_Security`, `Win32_Security_Authorization` and `Win32_System_Threading` features. No Slint, so D18 holds.
- Every handle and every `LocalAlloc`ed buffer is owned by a guard that frees it in `Drop`. Every failed call becomes a typed `JidrError` with the Win32 error code; nothing panics.
- It exposes safe functions only: one that returns the attributes for `create_with_security_attributes_raw`, and a `describe(handle) -> String` (through `GetSecurityInfo`) for the test that checks the DACL holds exactly one ACE, for the current user.
- No other file in the daemon, the client or the CLI uses `unsafe`.

### 5. A second daemon refuses to start

The first instance is created with `first_pipe_instance(true)` (`FILE_FLAG_FIRST_PIPE_INSTANCE`). If the name already exists, creation fails with `ERROR_ACCESS_DENIED`, which tokio reports as `PermissionDenied`. The daemon turns it into `JidrError::busy("another Jidr daemon is listening on …")`, the same message as on Unix. Later instances, created by the accept loop, leave the flag off.

There is no stale-pipe case: a pipe disappears when its last handle closes, so the Unix stale-socket removal, the 104-byte path limit and the `0600` step stay `cfg(unix)` in `bind`.

### 6. Remote clients are refused

Every instance sets `reject_remote_clients(true)` (`PIPE_REJECT_REMOTE_CLIENTS`). tokio already defaults to it; Jidr sets it explicitly so the intent is in the code. Without it, a pipe is reachable over SMB as `\\<host>\pipe\…`, with only the DACL in the way.

### 7. Accepting and connecting

- **Daemon:** the accept loop creates the next instance before handing off the connected one (tokio's documented pattern), so a client never finds the name without a listening instance.
- **Client:** `ClientOptions::new().open(name)`. `ERROR_PIPE_BUSY` (231) means the pipe exists but every instance is in use: retry briefly (tokio's example waits 50 ms) until a short deadline. `NotFound` means no daemon, so the client starts one (D4).
- **Impersonation:** tokio's `ClientOptions` defaults to `SECURITY_IDENTIFICATION`, so a server can identify the client but can't act as it. Jidr keeps that default and never raises it.
- **Auto-start:** the client spawns `jidr.exe daemon` with `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP`, the Windows counterpart of `process_group(0)`. Readiness checks ask whether the endpoint is listening instead of whether the socket file exists.

### 8. What the protocol shows

`daemon.status.socket` holds the pipe name on Windows. The control protocol's Transport section gets a Windows sentence and its changelog a `0.1 (transport)` row in W3. Framing, methods, errors and events don't change.

## Alternatives rejected

| Alternative | Why not |
|---|---|
| `interprocess` local sockets everywhere (Unix sockets on Unix, named pipes on Windows) | It would replace the proven Unix path too, for no gain there, and add a dependency to the core path of every client. Used only on Windows it would be a second transport stack beside tokio's own named pipes. It does parse SDDL safely (`SecurityDescriptor::deserialize`), but the SDDL still needs the current user's SID, which needs the same `unsafe` token calls; the owner-rights SID (`OW`) avoids them but follows the token's default owner, which for an elevated process can be the Administrators group. So it wouldn't remove the `unsafe` module, only move part of it. |
| tokio's `ServerOptions::create()` with the default descriptor | Everyone and the anonymous account can read the pipe. |
| AF_UNIX on Windows (Windows 10 1803 and later) | Same addressing as Unix, but no support in tokio, mio or std; it needs `uds_windows` plus a hand-written async layer. The socket file's protection would come from NTFS ACLs, which need the same `unsafe` calls to set. |
| TCP on loopback with a token file (like the emulator's gRPC) | Any local account can connect to a loopback port, so every connection needs authentication, and the token file needs its own ACL. More moving parts than a pipe that only its owner can open. |
| Microsoft's `windows` crate instead of `windows-sys` | Its bindings for these calls are `unsafe fn`s too, so it removes no `unsafe`, and it is a much larger dependency. |

## Consequences

- One `unsafe` module in the workspace, Windows-only and small. Reviewers check it against this ADR; nothing else may add `unsafe` for the transport.
- Unix behaviour and code don't change. The NDJSON code becomes generic over the stream, which the existing client, daemon and MCP suites cover on Unix.
- `JIDR_HOME` keeps working for tests on Windows: two data directories give two pipe names.
- **Name squatting.** The name is predictable from the data directory's path. Another local account could create the pipe before the user's daemon starts. The DACL can't prevent that, because the squatter owns that pipe. The daemon then fails with `busy` (a denial of service, not a takeover). A client that connects would talk to the squatter: `SECURITY_IDENTIFICATION` stops the squatter from acting as the user, but it could read the client's requests and answer falsely. On Unix this can't happen, because the socket sits in the user's own data directory. A fix is for the client to check, before `hello`, that the pipe's server process (`GetNamedPipeServerProcessId`) runs as the current user. That is more `unsafe` code, so it is a question for the maintainer, not part of W3.
- The detached daemon may die with its parent when the CLI runs inside a job object that kills children (some CI shells and terminals). D4's auto-start restarts it on the next call; W7's CI shows whether it matters.
- Under many concurrent clients (MCP, the GUI and its logcat follower), instance churn is the risk to watch. W3 tests 32 parallel connects.

## Spike results (W0)

The spike was a throwaway `workflow_dispatch` workflow on `windows-2025` (branch `spike/windows-emulator`, never merged), runs 47464236822, 47467571652 and 47469231681 on 2026-12-05. The host was Windows Server 2025 Datacenter 10.0.26100 with 4 vCPUs (AMD EPYC 7763) and 16 GB RAM, with the Windows Hypervisor Platform turned on. The packages were `emulator` and `platform-tools` from sdkmanager, plus `system-images;android-35;google_apis;x86_64` (kernel 6.6.50-android15).

| # | Question | Result |
|---|---|---|
| 1 | Does an x86_64 API 35 image boot on `windows-2025`, how long does it take, and is it stable? Decides W10. | **Yes.** `emulator -accel-check` gives `WHPX(10.0.26100) is installed and usable.` With `-no-window -gpu swiftshader -no-snapshot`, three runs on three runners reached `sys.boot_completed` in 203, 192 and 192 s, plus 205 s from the awkward path (5). None failed. So W10 is a non-required `windows-2025` CI job, not a manual gate. |
| 2 | Where does the emulator's `pid_<pid>.ini` discovery file land, including with a non-default `TEMP`? | **`%LOCALAPPDATA%\Temp\avd\running\pid_<pid>.ini`, and only when gRPC is on.** Booted with Jidr's flags (`-grpc <port> -grpc-use-token`, run 47469231681), emulator 37.3.10 logged `Advertising in: C:\Users\runneradmin\AppData\Local\Temp\avd\running\pid_3628.ini`. `<pid>` is the pid of the `qemu-system-x86_64-headless.exe` child, not of `emulator.exe`. The file holds `port.serial`, `port.adb`, `grpc.port`, `avd.id`, `avd.name`, `avd.dir` and `grpc.allowlist`; the gRPC token lines were redacted in the log. `%TEMP%` held the 8.3 short form (`C:\Users\RUNNER~1\…`) of the same folder, so W5 must compare paths after canonicalizing them. The earlier boots without `-grpc` wrote no discovery file anywhere on `C:` or `D:`, including the one with a non-default `TEMP`. So whether the folder follows a non-default `TEMP` or stays under `%LOCALAPPDATA%\Temp` is still untested; W5 should look in both `std::env::temp_dir()` and `%LOCALAPPDATA%\Temp`. |
| 3 | What mode does a file pushed with `adb push` from Windows get? | Files arrive as **666**, folders as **775**, owned by `shell:shell` in `/data/local/tmp`. Windows has no executable bit, so nothing pushed is executable. Jidr already runs `chmod` after every push it executes (the Magisk environment, `jidr-helper`, `cacerts`), so nothing breaks. Pushing to `/sdcard/Download` straight after `sys.boot_completed` failed in every run, because storage wasn't mounted yet. That isn't specific to Windows. |
| 4 | Does `adb emu kill` stop the emulator and its child? Does killing `emulator.exe` alone leave the child running? Where is the console token? | `adb emu kill` ended `emulator.exe` and every child in 20 s in all three runs, and the discovery folder was left clean. Killing `emulator.exe` alone with `TerminateProcess` **leaves its child running** (it was still there 10 s later), so W5 must end the whole tree. The child is `qemu-system-x86_64-headless.exe` under `-no-window`, not `qemu-system-x86_64.exe`; it has its own `crashpad_handler.exe` and `netsimd.exe` children. The token is `%USERPROFILE%\.emulator_console_auth_token` (16 bytes). For W4's RAM budget, the qemu process's working set was 2.86–2.93 GB and its private bytes 3.60–3.65 GB. |
| 5 | Does the emulator boot with `ANDROID_AVD_HOME` under a folder with a space and a non-ASCII character? | **Yes.** `avdmanager` created the AVD under `D:\a\_temp\Zoë Ali\avd`, and the emulator booted from it in 205 s. No `JIDR_HOME` workaround is needed for this case. |
| 6 | Do the C dependencies build with MSVC, and does `aws-lc-sys` need NASM or CMake? | **Yes, without either.** `aws-lc-sys` 0.46 uses its `cc` builder (no CMake), and its `prebuilt-nasm` feature is on in Jidr's dependency graph, so the runner needs no NASM (none is installed). `aws-lc-sys`, `libz-sys` (bundled zlib, no vcpkg), `lz4-sys` and `liblzma-sys` built in 88 s from cold. `cargo build -p jidr-root -p jidr-daemon` then compiled every Jidr crate it needs (`jidr-core`, `-proto`, `-sdk`, `-adb`, `-backend`, `-root`, `-helper`, `-cpio`, `-simctl`) and stopped only at `jidr-daemon/src/server.rs`: `tokio::net::UnixListener`/`UnixStream` and `std::os::unix` (2 errors). That is the code W3 replaces. Contributors need Visual Studio's C++ build tools and nothing more. |

## Sources

Microsoft's public docs on `CreateNamedPipe` (the default descriptor, name rules, `PIPE_REJECT_REMOTE_CLIENTS`, `FILE_FLAG_FIRST_PIPE_INSTANCE`), named-pipe security and access rights, pipe names, `GetNamedPipeServerProcessId`, security descriptor string format (SDDL) and process-creation flags; tokio's `named_pipe` docs (`ServerOptions`, `ClientOptions`); `interprocess`'s Windows security-descriptor docs. Logged in [clean-room.md](../clean-room.md).
