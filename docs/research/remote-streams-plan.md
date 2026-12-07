# Plan: remote hosts phase 3, better streams and the dev loop (D53, #136)

- **Status:** approved by the maintainer on 2026-12-07 (Q1–Q8 below; Q7 changed after the plan review). Nothing is built yet.
- **Builds on:** [`remote-devices-plan.md`](remote-devices-plan.md) § 5, phase 3 ("VideoToolbox H.264 on Mac servers and an adaptive frame rate; `stream.open {kind: "pipe"}` for `jidr remote adb <host/device>` and interactive shells; synced folders through a client-side watcher"), its decisions 5, 7 and 14, and the research in [`remote-devices.md`](remote-devices.md) §§ 4 and 5. Everything here sits inside **D53**; no new decision row.
- **Gate:** the phase 3 gate was "demand". The maintainer asked for the pipe and sync parts now, before phase 2 (the desktop app, #140). H.264 waits for phase 2's screen stream.

## Decisions (settled)

| # | Decision |
|---|---|
| Q1 | **Order.** Two parts are built now, before phase 2: pipes (`jidr remote adb`, interactive shells) and synced folders. The pipe part fixes the `stream.open` handshake and the binary frame header (decision 14's outline), and phase 2 adds `kind: "screen"` on top of it; screen frames still get the spike's numbers (gate 0b) in phase 2. H.264 and the adaptive frame rate wait until phase 2's screen stream is merged. This amends decision 14's "pinned in phase 2's first PR" for the header only. |
| Q2 | **The H.264 part is an outline** (§ 5 below) until phase 2's plan exists; it is planned in detail then. |
| Q3 | **Who decodes H.264.** `stream.open {kind: "screen"}` carries the codecs the client can decode. The Mac app decodes H.264 with VideoToolbox (a system framework); Linux and Windows clients ask for JPEG only. A Mac server encodes H.264 only when asked; a Linux server never does (decision 5). No openh264. |
| Q4 | **Synced folders on a remote host.** The client watches the laptop's folder and mirrors it into a staging folder under the server's transfers folder; the daemon's existing sync engine (`file.sync`, `crates/jidr-daemon/src/sync`) watches that staging folder and pushes to the device in batches. New: `transfer.put` (a path-addressed upload into a staging folder), and `file.sync.start` without `local` on a remote connection, which creates the staging folder. The staging folder never expires while its sync runs and is deleted when it stops. The watcher lives in `jidr-client`, so the app can use it later. |
| Q5 | **Foreground commands.** `jidr remote adb <host/device>` and `jidr sync start` on a remote host stay in the foreground until Ctrl-C, like `kubectl port-forward`. `remote adb` runs `adb connect 127.0.0.1:<port>` when it finds a local adb, prints the port either way, and runs `adb disconnect` on exit. A remote sync also ends when its connection closes. Local `jidr sync` is unchanged. |
| Q6 | **Shells.** A new `jidr device shell <device> [command…]` for emulators, matching `jidr phone shell`: locally it runs adb directly (as `phone shell` does), on a remote host it uses a pipe. `jidr phone shell` without a command works on remote hosts. `jidr remote adb` is for emulators only; a USB phone has no adb TCP port, so it is `usage`. |
| Q7 | **Dependencies.** No crossterm: the CLI uses `rustix` termios for raw mode and the terminal size on macOS and Linux clients, and resizes come from `SIGWINCH`; an interactive remote shell is `usage` on a Windows client for now (crossterm's Windows raw mode yields key events, not the VT bytes a remote shell needs), while a shell with a command works there. The server-side PTY through `rustix`'s `pty` and `termios` features (already in `Cargo.lock` through `tempfile`). `objc2-video-toolbox` in `jidr-widgets` for the H.264 part. A daemon on Windows answers shell pipes with `usage` (remote servers are Linux or macOS, D53). |
| Q8 | **The adb key.** The laptop's adb has its own RSA key, which an emulator may not trust. The pipe part's emulator test runs `adb connect` through the pipe with a fresh key (a temporary `HOME`), once on the maintainer's Mac right after it is written and then on CI's Linux KVM matrix. If the emulator refuses it, a planned fallback lands in the same part: `stream.open` takes the client's public key and the daemon adds it to the device's `adb_keys` on images that allow `adb root`; Play Store images show the prompt on the device screen. |

## Design notes

**`stream.open`.** A client opens a fresh connection (locally the socket or pipe; remotely one more `ssh … jidr daemon dial`, a new channel on the shared `ControlMaster`), says `hello`, then sends `stream.open {kind, …}` as its only request. The answer is an ordinary JSON-RPC result; after its newline the connection carries only binary frames, both ways, until either side sends `close` or hangs up. `stream.open` after any other request, or a second one, is `usage`. It is connection-scoped, like `events.subscribe`, and allowed on local connections too (tests, and the app later).

Frame: a 4-byte big-endian length of what follows, a 1-byte type, then the payload. Types: `1` data (both ways), `2` input (client to server; screen streams, phase 2), `3` resize (client to server: `{rows, cols}` as JSON for a pipe; phase 2 defines it for screens), `4` close (either way; payload JSON `{exit_code?, error?}`, may be empty). A payload is at most 1 MiB; a longer frame or an unknown type closes the stream. Pipes never drop bytes (TCP's backpressure applies); dropping the newest frame is a screen-stream rule (decision 14).

Pipe targets:

| `target` | Other params | The daemon connects the stream to |
|---|---|---|
| `adb` | `device` (a running emulator) | `127.0.0.1:<the instance's adb port>` (normally the console port + 1, per Android's emulator networking docs; an adopted emulator may differ) |
| `shell` | `device`, `command?`, `tty?`, `rows?`, `cols?` | `adb -s <serial> shell [command]`; under a PTY of `rows`×`cols` when there's no command or `tty: true` |
| `physical.shell` | `device` (a phone's serial), as `shell` | the same for a USB phone (D46) |

The result is `{stream, kind, target}`. A shell's `close` carries the remote command's exit code.

**`jidr remote adb host/device`.** Listens on `127.0.0.1:<port>` (`--port`, or a free one). Each TCP connection adb makes opens its own `adb` pipe, so adb can reconnect. It looks for adb in Jidr's SDK, then Android Studio's SDK, then `PATH`; without one it prints the port and the `adb connect` line to run.

**Interactive shells.** The CLI puts the terminal in raw mode (`rustix` termios; macOS and Linux clients), sends stdin as data frames and a resize frame on start and on every size change, writes data frames to stdout, restores the terminal on exit, and exits with the shell's code. The daemon runs adb in a PTY it opens (`rustix`), so a resize reaches the device as a window-size change.

**Remote syncs.** `file.sync.start {device, remote, ignore?, replace?, …}` with no `local` on a remote connection (then `remote`, the device folder, is required; the client computes the usual default from its folder's name) creates `<transfers>/sync/<id>/`, returns it as `staging`, and watches it like any synced folder. The client walks its folder (the same ignore rules and limits, now shared in `jidr-core`), uploads every file with `transfer.put {sync, path, size, sha256}` (`path` relative to the staging folder; content the server already has is linked, not sent), deletes with `transfer.delete`, and keeps doing so from a `notify` watcher with the same debouncer. The sync belongs to its connection: when the connection closes it stops with `file.sync.stopped {reason: "client_gone"}` and the staging folder is deleted. After a reconnect the old connection can stay open for a while, so the new one may pass `replace: <old sync id>` to stop it first. `file.sync.start` with a `local` folder stays `usage` on a remote connection. Staging folders don't expire, don't show in `transfer.list`, and can't be named as an output path.

## Phases

| Part | Phases | What it lands |
|---|---|---|
| `remote-streams-1` (pipes) | S1a–S6b | `stream.open` with `adb` and shell pipes in the daemon; one emulator test (Q8); streams in `jidr-client`; `jidr remote adb`; `jidr device shell` and remote interactive shells |
| `remote-streams-2` (synced folders) | S7–S11 | shared sync rules in `jidr-core`; staging folders and `transfer.put` in the daemon; the client's watcher; `jidr sync` on remote hosts |
| `remote-streams-3` (H.264, outline) | S12–S16 | after phase 2's screen stream: see § 5 |

Every phase updates the docs it changes (`docs/control-protocol.md` with a changelog row, `docs/cli.md`, `docs/remote.md`, `skills/` when a command an agent uses changes) and regenerates the command reference when it adds a command.

## 5. The H.264 part (outline)

Starts after phase 2 has merged `stream.open {kind: "screen"}` and the remote player; planned in detail then.

- **Encoder:** a live `VTCompressionSession` in `jidr-widgets` (`AVAssetWriter`, used for recording since D13, only writes files): real time, no frame reordering, a keyframe when a viewer joins or asks, Annex B output with the parameter sets in front of each keyframe, the bit rate changeable while it runs. `objc2-video-toolbox`. macOS servers only.
- **Negotiation:** `stream.open {kind: "screen", codecs: ["h264", "jpeg"]}` → the result's `codec`. A Linux server, or a client that lists only `jpeg`, gets JPEG.
- **Adaptive frame rate:** on the sender only. From how long each frame takes to drain, the producer lowers the frame rate cap and the JPEG quality or the H.264 bit rate, and raises them again when the link keeps up. No new frame type.
- **Decoder:** `VTDecompressionSession` in the Mac app's remote player.
- **Tests:** CI runs no tests on macOS (clippy only), so encoder and decoder tests run in `cargo xtask e2e-mac` and by hand; the negotiation is tested offline on every OS.

## Risks

- **adb trust (Q8).** An emulator may prompt for the laptop's key; the emulator test answers it before the CLI phases build on it.
- **Two adb servers on one emulator.** The server's own adb server and the laptop's both reach the emulator's adb port. Expected to work (an emulator also accepts `adb connect localhost:<port>` next to its `emulator-<n>` serial); the same emulator test proves it.
- **Head-of-line blocking.** Each pipe is its own SSH channel, but they share one TCP connection with screen streams and uploads (as in decision 14).
- **Sync over a slow link.** The first mirror of a large folder uploads every file once; content the server already has is linked by hash, and the folder limit (`max_files`, 10000) still applies.
- **macOS-only code untested in CI** (the H.264 part): the release gate covers it.

## Sources

- Android emulator networking (console port N, adb port N+1): <https://developer.android.com/studio/run/emulator-networking>
- adb (`connect`, `disconnect`, keys and authorization): <https://developer.android.com/tools/adb>
- VideoToolbox `VTCompressionSession` and `VTDecompressionSession`: <https://developer.apple.com/documentation/videotoolbox>
- `kubectl port-forward` (a foreground forwarder as prior art): <https://kubernetes.io/docs/reference/kubectl/generated/kubectl_port-forward/>
- rustix (Apache-2.0 WITH LLVM-exception, Apache-2.0 or MIT), `openpty` and `tcsetwinsize`: <https://docs.rs/rustix>
