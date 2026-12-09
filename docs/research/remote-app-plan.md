# Plan: remote hosts in the desktop app (phase 2 of D53, #140)

- **Status:** approved by the maintainer on 2026-12-09 (Q1–Q8 below). Nothing is built yet.
- **Builds on:** [`remote-devices-plan.md`](remote-devices-plan.md): phase 2 in § 5, the issue text in § 6, decision 14 (the `stream.open` outline) and gate 0b in § 3. Also the research in [`remote-devices.md`](remote-devices.md) §§ 4 and 6, the merged phases 1, 3 (parts 1 and 2), 4 and 5, and the H.264 outline in [`remote-streams-plan.md`](remote-streams-plan.md) § 5.
- **Decision:** everything here sits inside **D53**, so there is no new decision row. Q3 changes where phone and simulator previews are captured. D46 and D50 don't change: the screen still comes from `adb exec-out screencap` and `simctl io screenshot`, but the daemon now runs those loops instead of the app.
- **Issue:** #140. Commits cite `(#140, D53)`.

## Decisions (settled)

| # | Decision |
|---|---|
| Q1 | **Three parts, in order.** `remote-app-1`: the screen stream in the daemon and `jidr-client`, no app changes. `remote-app-2`: hosts in the app (one connection per host, a sidebar section per host, Settings › Hosts, remote devices driven through commands, no remote screens yet). `remote-app-3`: the remote player, phone and simulator previews over the stream, and drops that upload first. Part 2 doesn't need the stream. It is built while gate 0b runs. Part 3 starts once parts 1 and 2 are merged and gate 0b has passed. |
| Q2 | **Gate 0b runs against part 1's merged code**, as gate 0a ran against phase 1's code. It runs on this MacBook over `ssh localhost`, on the AWS `m8i.2xlarge` again, and optionally with the Windows 11 PC as a client of the Mac on a real LAN (§ Gate 0b). It gates part 3 only. |
| Q3 | **Phone and simulator previews come from the daemon, locally too.** The app stops running `adb screencap` and `simctl screenshot` loops itself. Every preview, local or remote, opens `stream.open {kind: "screen"}`. The local emulator player keeps its direct gRPC path (ADR-0001); only a remote emulator uses the stream. |
| Q4 | **Simulator previews take taps and swipes**, locally and remotely, through the XCTest runner (`simulator.tap` and `simulator.swipe`). A press and release becomes a tap or a swipe, as phones do today. The runner is built on its first use, which took 95 s in gate 0a; the preview says so while it builds. |
| Q5 | **The screen stream's wire format** (decision 14, pinned here) is in § Screen streams below; the plan review on 2026-12-09 refined it before any code (frame acks, forward-compatible input, W3C key names, a stream-relative capture time, even sizes, a reserved flag). JPEG is encoded with `jpeg-encoder` in `jidr-daemon` and decoded with `zune-jpeg` in `jidr-ui`. The default fps cap and quality are settled by gate 0b. `codecs` is in the request from the start, so H.264 (remote-streams-3) is an additional value, not a new field. |
| Q6 | **What a remote device can do in the app.** Every daemon command works through the host's connection: start, stop, hibernate, snapshots, the sensor and network panels, root, logcat. Commands with path params upload or download through `run_with_files`. Hidden on remote devices, with a tooltip: creating devices and bases, installing images (the CLI's `--host` does it, and the SDK licence prompt stays out of the app), clipboard sharing (direct gRPC), and "Open in terminal". |
| Q7 | **Settings › Hosts** adds a host as `ssh://user@host` or as `jidr://host:port` with a pasted pairing token (D57's `pair_host`), tests it (version, protocol, devices, budget) and removes it. `jidr remote test`'s probe moves from the CLI into `jidr-client` so the CLI and the app share it. The app connects to every saved host in the background at launch. Each host shows one of four states: connecting; connected; unreachable, with a retry; or needs attention, with the fix (an unknown SSH host key, `not_paired`, a pin mismatch). A server that is asleep never blocks the window. |
| Q8 | **This file** records the plan. No new decision row (above). Commits cite `(#140, D53)`. |

## Design notes

**Hosts in the app.** One connection per host, as in D53's "hosts in the clients". `Bridge` (`crates/jidr-ui/src/bridge.rs`) today holds one client slot and one `Data`. It becomes one bridge per host:
- the local bridge keeps `connect_or_spawn` and its health check;
- a remote bridge uses `Client::connect_host`, which reconnects by itself, and follows `subscribe_reconnects`.

Updates carry the host, and the app keeps one `Data` per host. View models carry a host index, and the sidebar repeats its sections under one header per host, local first. Each header shows the host's name, state and budget: "Mac mini · connected · 3 of 12 GB". Selection and tabs are keyed by host and device. A host added or removed in Settings starts or stops its bridge at once.

**Screen streams.** A client opens a fresh connection, says `hello`, then sends `stream.open`, exactly as for pipes (remote-streams-1). The frame header is unchanged: a 4-byte big-endian length, a 1-byte type, and at most 1 MiB of payload.

| Param | Meaning |
|---|---|
| `kind` | `"screen"` |
| `target` | `"emulator"` (a Jidr device), `"physical"` (an adb serial, D46) or `"simulator"` (a UDID, D50; macOS hosts only) |
| `device` | the device, as for pipes |
| `codecs` | what the client decodes, in order of preference. `["jpeg"]` for now; a codec the daemon doesn't produce is skipped, and none left is `usage` |
| `max_width`, `max_height` | the largest frame the client wants, in physical pixels. The daemon keeps the aspect ratio and never goes above the device's size (ADR-0001 rules 3 and 4). Default: the device's size |
| `fps` | the client's frame-rate cap, at most the daemon's |

The result is `{stream, kind, target, codec, width, height}`, where `width` and `height` are the device's own size. The new params and result fields are optional, so pipes don't change.

Frames:

| Type | Direction | Payload on a screen stream |
|---|---|---|
| `1` data | daemon to client | a 16-byte prefix, then the encoded image (a whole JPEG; at most 1 MiB with the prefix, the daemon lowers the quality of a frame that would be larger) |
| `2` input | client to daemon | one JSON input event |
| `3` resize | client to daemon | JSON `{width, height}`: a new `max_width` and `max_height`; unknown fields are ignored |
| `4` close | either way | as for pipes |

The data prefix, all big-endian:

| Bytes | Field |
|---|---|
| 0 | `version` (1) |
| 1 | `flags`: bit 0 keyframe (always set for JPEG); bit 1 reserved for a frame split over several data frames, used only by a codec the client asked for (H.264 later); clients ignore other bits |
| 2 | rotation in quarter turns, 0–3, the way the frame is shown |
| 3 | reserved, 0 |
| 4–5, 6–7 | width and height of this image (even numbers) |
| 8–11 | a sequence number, +1 per frame sent |
| 12–15 | capture time in milliseconds since the stream opened (the daemon's clock), for fps and jitter figures |

Input events (`type` decides the rest). Unknown types and unknown fields are ignored, so later clients can add events; malformed JSON and values out of range close the stream as invalid:

| Event | Fields |
|---|---|
| `touch` | `action`: `down`, `move` or `up`; `pointer` (0–9); `x`, `y` as fractions (0–1) of the frame as shown |
| `key` | `key`: a W3C `KeyboardEvent.key` value (`Enter`, `ArrowLeft`, `a`), as the local player sends over gRPC; `action`: `down`, `up` or `press`. Android's hardware buttons stay the `key.press` command |
| `text` | `text` (Unicode) |
| `ack` | `seq`: the last frame the client has shown |
| `wheel` | `dx`, `dy` |
| `keyframe` | reserved for H.264; ignored on JPEG |

**Producers.** One producer per stream, keeping only the newest raw frame and encoding it only when it is sent. The daemon sends a frame only while fewer than two frames are unacknowledged: a client acks each frame once it has shown it. Socket buffers can't tell the daemon the link is slow (an SSH channel buffers about 2 MB), the acks can; so a slow link lowers the frame rate instead of adding latency (decision 14), and the same acks give the H.264 part its drain time.
- **Emulator:** the backend's gRPC `streamScreenshot` in RGBA at the requested size, encoded as JPEG. Input goes to gRPC `streamInputEvent`: touches with pressure, W3C keys and Unicode text as keyboard events (as the local player sends them), the wheel. The daemon maps a fraction of the frame shown to device pixels through the frame's rotation, so clients don't need to know the rotation rules. This mapping is written new in an Apache crate; the player's mapping in `jidr-ui` (GPL) isn't copied into it.
- **Phone:** the `adb exec-out screencap` loop (at most 4 fps), re-encoded as JPEG. A `down` followed by an `up` becomes `physical.tap`, or `physical.swipe` past a small movement. W3C keys with an Android equivalent (Enter, Backspace, arrows, Escape as back) go to `physical.key`, text to `physical.text` (adb's `input text`: ASCII only).
- **Simulator:** the `simctl io screenshot` loop (at most 2–3 fps), re-encoded as JPEG. Gestures become `simulator.tap` or `simulator.swipe`, keys `simulator.key`, text `simulator.text`.

The fake backend produces a test pattern and records input events, so every rule above is tested offline with `TestDaemon`.

**Players in the app.** The player gets a second frame source next to `Session` (gRPC): a stream session. It decodes JPEG off the UI thread, keeps one frame in flight to the UI (ADR-0001 rule 5), acks each frame once shown, and sends a resize frame when the view changes by more than 4%. Pointer, key and wheel events become input frames. The phone and simulator views use the same stream session. The decoder is an enum, so remote-streams-3 adds an H.264 decoder for macOS beside it.

**Drops.** On a remote device, a drop uses `run_with_files`, which uploads the file first, with a progress line, and then runs the same command as locally: `file.install`, `file.flash`, `file.push`, `physical.install`, `physical.push`. Simulators gain drops: a zipped `.app` (or an `.app` folder) runs `simulator.install`, and images and videos run `simulator.add_media`.

## Gate 0b

It runs once part 1 is merged, with a session and the maintainer, and its results go into `docs/research/remote-devices-spike.md` (a new section). Part 1 ships a small probe (an example in `jidr-client`, not installed). The probe opens a screen stream through `--host`, holds it for 30 s while an app scrolls, and reports fps, Mbit/s, frame sizes and the latency from capture to arrival.

| Check | Where | Pass |
|---|---|---|
| JPEG at 400 and 800 px, emulator | this Mac over `ssh localhost` (`-gpu host`); the AWS box over loopback (software rendering, the slow case) | 20 fps or more at 400 px within 15 Mbit/s |
| The same over a real link | the Mac to the AWS box (about 60 ms, in place of `tc netem`); optionally the Windows PC to the Mac on the LAN | recorded |
| Simulator screens from the daemon | this Mac | works |
| Phone screens from the daemon | a USB phone, if one is at hand | works, or recorded as untested (offline tests cover the loop) |
| `simctl io recordVideo` into a pipe | this Mac | recorded only |
| EC2 Mac (no display, automatic login) and `-gpu host` on a Linux GPU box | when the maintainer chooses (unchanged) | gate the macOS `server install` docs only |

If the 400 px check fails, part 1's defaults change (quality, fps cap) before part 3. If that isn't enough, the H.264 part (remote-streams-3) comes before part 3, for Mac servers.

## Phases

| Part | Phases | What it lands |
|---|---|---|
| `remote-app-1` (screen streams) | RA1–RA8 | screen types in `jidr-core`; the backend's frame source and input sink; `stream.open {kind: "screen"}` for emulators, phones and simulators; screen streams in `jidr-client` and the gate 0b probe; one emulator test |
| `remote-app-2` (hosts in the app) | RB1–RB6 | the shared host probe; one bridge per host; a sidebar section per host; Settings › Hosts; remote devices driven through commands |
| `remote-app-3` (remote screens) | RC1–RC6 | the stream session and JPEG decoder; the remote emulator player; phone and simulator previews over the stream (with simulator taps); drops that upload first; one emulator test |

Every phase updates the docs it changes: `docs/control-protocol.md` with a changelog row, `docs/remote.md`, `docs/parity.md`, and `skills/` when a command an agent uses changes. It also regenerates the command reference when it adds a command, and carries its app strings in all five languages (D47).

## How the H.264 part fits (remote-streams-3)

- **S13 (negotiation)** becomes adding `"h264"` to `codecs` on Mac servers. The param, the result's `codec`, the keyframe flag and the reserved `keyframe` input exist from part 1.
- **S12 (the encoder)** feeds the emulator producer, which lives in `jidr-daemon` and the backend, not in `jidr-widgets`. S12 is placed there when the part is planned in detail.
- **S14 (adaptive frame rate)** works on part 1's sender, whose frame acks already measure drain time. Encoding happens at send time from the newest raw frame, so P-frames never need dropping after encoding.
- **S15 (the decoder)** is a second variant of part 3's decoder enum, macOS only.

Remote-streams-3 is planned in detail after part 3 merges.

## Risks

- **Head-of-line blocking:** a screen stream, a large drop and other pipes share one SSH or TLS connection. Newest-frame dropping keeps the screen current. QUIC stays the fallback named in the research.
- **Software rendering on Linux servers** (the AWS box, CI) is slow to produce frames. Gate 0b measures it, and the fps cap keeps an idle stream cheap.
- **Changing local previews** (Q3) can regress phones and simulators on this machine. Part 3 keeps their states and labels and tests them offline against the fake backend.
- **macOS-only code:** simulator streams, and later H.264. CI runs no tests on macOS, only clippy, so those paths are tested offline with a fake `simctl` and by hand.

## Sources

- Android emulator gRPC `streamScreenshot` and `streamInputEvent`: the emulator's public `emulator_controller.proto` (already in `crates/jidr-proto`).
- `simctl io <device> screenshot`: `xcrun simctl io help` on the maintainer's Mac (Xcode 27.1).
- `jpeg-encoder` (MIT or Apache-2.0): <https://crates.io/crates/jpeg-encoder>
- `zune-jpeg` (MIT, Apache-2.0 or Zlib): <https://crates.io/crates/zune-jpeg>
