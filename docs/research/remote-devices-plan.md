# Plan: remote hosts (D53)

- **Status:** approved plan for D53. Nothing is built yet.
- **Date:** 2026-12-05
- **Inputs:** the research in [`remote-devices.md`](remote-devices.md) (PR #135), the public summary in issue #136, and the maintainer's answers to 22 questions (recorded below).
- **Scope:** phase 0 (the spike) and phase 1 (CLI and MCP over SSH) in PR-sized steps. Phase 2 (the desktop app) is a follow-up feature issue, drafted at the end. Phases 3–5 are listed as follow-ups.

## 1. Decisions taken

| # | Question | Decision |
|---|---|---|
| 1 | First release | Phase 1 ships on its own: CLI and MCP over SSH. The app's hosts, the remote player and the phone and simulator previews are phase 2, tracked in a follow-up feature issue (§6). |
| 2 | Version rule | Remote connections need an equal `protocol` (`"0.1"`), not an equal release. The client checks `commands.list` before it uses a command the server may lack, and says which server version is needed. A protocol mismatch reuses `daemon_stale` with `details.remote: true`; no new error code. Local connections keep strict equality and `--restart-stale`. |
| 3 | Paths over SSH | Remote connections are confined to the server's transfers folder by default; a server setting lifts it for trusted single-user setups. The daemon decides what is remote from the transport (`dial`), never from a client-set `hello` flag. The docs show an `authorized_keys` line limited to `command="jidr daemon dial",restrict`, which is what makes confinement a real boundary over SSH (a full login can run `jidr` on the server anyway). |
| 4 | Shared servers | One daemon per server under one service account; everyone who can SSH in as that account is equal. The audit log records `hello.client` and the SSH source `dial` sees. Per-user daemons and a shared budget wait for demand. |
| 5 | H.264 on Linux | Linux servers stay JPEG only. Mac servers get VideoToolbox H.264 in phase 3. openh264 stays out until someone asks. |
| 6 | Naming | `host/device` in every client, plus `--host <name>` and `JIDR_HOST`. A name is remote only when the part before the first `/` is a host in `hosts.json`; otherwise it stays a local name, so no existing name changes meaning. `host:device` is rejected (adb serials use `:`). |
| 7 | USB phones on servers | In phase 1. `physical.*` paths go through transfers and `physical.shell {command}` works; the interactive `jidr phone shell` (needs pipes, phase 3) and the phone preview (needs streams, phase 2) come later. |
| 8 | Windows clients | Not in this plan, but not ruled out: the system `ssh` (Windows ships OpenSSH), `hosts.json` in Jidr's data directory, no Unix-only code on the client's remote path. A Windows client comes with the Windows app (#50). |
| 9 | Server mode and D4 | D4 is amended for servers only. `jidr server install` writes a systemd user unit (with `loginctl enable-linger`) or a LaunchAgent, both running `jidr daemon --server`: a flag, not a stored setting, that turns off the idle exit. `jidr daemon dial` works on any machine: with no daemon running it starts one as local clients do, except on a Mac with Jidr's LaunchAgent installed, where it runs `launchctl kickstart`, because a daemon started from an SSH session can't drive simulators. |
| 10 | MCP's emulator tools | New daemon commands `input.tap`, `input.swipe`, `input.text`, `ui.dump` and `media.screenshot {inline: true}` (`key.press` exists). MCP and the CLI use them locally too, so MCP no longer reads the emulator's gRPC or runs adb. The local GUI player keeps its direct gRPC path (ADR-0001). First PR of phase 1. |
| 11 | Spike hardware | No Linux server or Mac mini today. Linux: an AWS instance (Q19). Mac: this MacBook over `ssh localhost`, plus one EC2 Mac rental later for what only a headless Mac proves (Q20). |
| 12 | `transfer.*` | `transfer.upload {name, size, sha256}` → `{id, path, chunk_size, offset}` (a known hash answers `offset == size`; an interrupted upload resumes); `transfer.write {id, offset, data}` (base64, 1 MiB chunks); `transfer.finish {id}` checks the hash → `{path}`; `transfer.read {path, offset, len}` → `{data, eof}`, inside the folder only; `transfer.list`; `transfer.delete {path}`. Uploads expire after 24 hours; server settings cap the folder (default 8 GB) and the open uploads per connection. On a confined connection an omitted output `path` lands in the folder and an explicit path outside it is `usage`. No `transfer:<id>` path form. |
| 13 | Marking `dial` connections | Before pumping bytes, `dial` sends one line: a connection-scoped `dial` notification `{ssh_client, ssh_connection}`, allowed before `hello`. It marks the connection remote and confined and feeds the audit log. A second `dial` line on a connection is refused, so a key limited to `dial` can't unmark itself. |
| 14 | `stream.open` | The outline is fixed now: `stream.open {kind: "screen" \| "pipe", device, …}` on a fresh connection after `hello` → `{stream, codec, width, height}`; then only length-prefixed binary frames (4-byte length, 1-byte type: frame, input, resize, close), input going back on the same connection; one SSH channel per stream on a shared `ControlMaster`; newest frame only, dropped when the previous one hasn't drained. The byte layout is pinned in phase 2's first PR, with the spike's numbers. |
| 15 | Leases after reconnects | Moved into phase 1. `pool.renew {lease}` from another connection re-binds a connection-tied lease to the caller when its connection has closed and it's in grace, and is `busy` otherwise. New `simulator.renew {lease, ttl_s?}` does the same. `jidr-client` reconnects remote connections with backoff, and MCP renews its leases. |
| 16 | Spike gates | 0a gates phase 1, 0b gates phase 2 (§3). |
| 17 | CLI and MCP names | `jidr remote add\|ls\|rm\|test`; `jidr server install\|uninstall\|status`; global `--host` and `JIDR_HOST`; `jidr device ls` stays local, `--all-hosts` adds a host column; `jidr mcp --host mini` serves one host. |
| 18 | Follow-ups | The phase 2 feature issue is drafted in §6 and posted (label `upcoming feature`, linked to #136) once this plan is approved. Phases 3–5 are follow-ups here and in #136. |
| 19 | Linux spike box | AWS `m8i.2xlarge` (8 vCPU, 32 GB), nested virtualization on, Ubuntu 24.04, SSH only (port 22 from one IP, or Tailscale), stopped when idle. Check `/dev/kvm` first. fps and CPU figures there are pessimistic and are reported as such; a `.metal` instance is the fallback. |
| 20 | Mac spike | Functional checks on this MacBook over `ssh localhost`. "After a reboot with automatic login" and "no display attached" run on one EC2 Mac rental (billed for at least 24 hours) when the maintainer chooses; they gate only what the macOS `server install` docs promise. Until then the docs call them untested. Automatic login needs FileVault off; `jidr server status` warns when the daemon has no GUI session. |
| 21 | Remote in CI | Offline tests use `TestDaemon` and a fake `ssh`. The Linux KVM emulator job gains one remote test through the same fake `ssh` (install, tap, inline screenshot, pull through `--host`), with no real `sshd`. |
| 22 | Where this lands | This file, the decided D53 text in §11 of the research note, and the D53 row in `docs/decisions/log.md`, in one commit on top of #135. PR and issue when the maintainer says so. |

### Changes from the research note

- `hello` params don't gain `remote: true` (decision 13 replaces it with the `dial` line). `hello`'s result still gains `host: {id, name, os, arch, version}`; `id` is a UUID the daemon stores in its data directory on first start.
- Lease re-binding moves from phase 5 to phase 1 (decision 15).
- H.264 on Linux is dropped from phase 3 (decision 5).
- `server_mode` is a daemon flag, `--server`, not a stored setting (decision 9). The existing `idle_timeout: Option<Duration>` in the daemon's config (`crates/jidr-daemon/src/lib.rs`) is what it sets to `None`.

## 2. Design notes the steps rely on

**Path params are declared, not guessed.** `CommandSpec` gains an optional list of path params with a direction (`in`: the daemon reads it; `out`: the daemon writes it), for example `file.install` → `{apk: in}`, `media.screenshot` → `{path: out}`. The daemon enforces confinement once, in dispatch, for every command that declares paths, rather than in each provider. `commands.list` shows the list (additive), so `jidr-client` can upload `in` paths and download `out` paths for any command, and the CLI and MCP share one helper instead of one wrapper per command. A unit test fails when a command has a param named like a path (`path`, `local`, `output`, `apk`, `app`, `file`, `zip`, `cert`) and no declaration.

**The SSH transport.** `jidr-client` runs the system `ssh` (overridable with `JIDR_SSH` for tests) as `ssh -o BatchMode=yes -o ControlMaster=auto -o ControlPath=<dir>/%C -o ControlPersist=60 <target> jidr daemon dial`, and speaks NDJSON over its stdin and stdout. `ssh`'s exit status and stderr become typed errors: unknown host key ("run `ssh mini` once in a terminal"), refused key, `jidr: command not found` (with the install hint). A Unix socket path is limited to 104 bytes on macOS, and `~/Library/Application Support/Jidr/ssh/` plus the 40-character `%C` is about 103 for a long user name, so the control socket directory is `/tmp/jidr-<uid>/` (mode `0700`) when the data directory is too long.

**`dial`.** `jidr daemon dial` connects to the daemon socket (starting the daemon as in decision 9), writes the `dial` line with `SSH_CLIENT` and `SSH_CONNECTION` from its environment, then copies bytes both ways until either side closes. No parsing after the first line. Locally (no `SSH_CLIENT`) it still marks the connection remote, which is what the tests use.

**Reconnects.** A remote `Client` keeps its host, re-runs `ssh` on a broken pipe with backoff (1, 2, 4… up to 30 s), re-sends `hello` and re-subscribes its events. Requests in flight fail with `unexpected` and a "connection to mini was lost" message; long-running jobs keep running on the server and are followed again with `jobs.wait`.

## 3. Phase 0: the spike

Results go in `docs/research/remote-devices-spike.md`, in the style of ADR-0001: setup, numbers, what passed, what wasn't verified. The spike uses throwaway code on a branch that isn't merged (as ADR-0001's `spike-display`), or, where it can, the phase 1 PRs as they land.

**Hardware (decisions 19 and 20):** an AWS `m8i.2xlarge` with nested virtualization (Ubuntu 24.04, `kvm` group, Jidr's Linux tarball, `swiftshader` rendering); this MacBook as the Mac server over `ssh localhost`; one EC2 Mac rental later for the headless checks. One emulator at a time on this Mac.

**Gate 0a (before phase 1 starts):**

| Check | Pass |
|---|---|
| `/dev/kvm` on the AWS instance; an emulator boots under `jidr` there | boots |
| `dial` over SSH with `ControlMaster`, per-call overhead against a local socket | under 10 ms on a LAN (laptop to AWS is reported, not gated) |
| 100 MB upload with base64 chunks | 10 MB/s or more on a LAN |
| On this MacBook: daemon from a LaunchAgent in the logged-in session, reached over `ssh localhost`; a simulator boots and the XCTest runner answers taps | works |
| A daemon started from a bare SSH session (no LaunchAgent) tries the same | recorded (expected to fail; it's why `dial` kickstarts the agent) |
| End to end with throwaway code: install an APK, tap, screenshot, pull a file on both servers | works |

**Gate 0b (before phase 2 starts):**

| Check | Pass |
|---|---|
| JPEG at 400 and 800 px: fps and Mbit/s on a LAN and over a 50 ms link (`tc netem` on the Linux box) | 20 fps or more at 400 px within 15 Mbit/s on a LAN |
| Simulator and phone screenshot loops run inside the daemon | works |
| `simctl io recordVideo` into a pipe | recorded only |
| EC2 Mac: `-gpu host` with no display attached; simulators and the runner after a reboot with automatic login | gates the macOS `server install` docs only |
| `-gpu host` on a headless Linux box with a GPU | only if one is available |

## 4. Phase 1: CLI and MCP over SSH

Ten PRs, one conventional commit each. Every PR updates the docs it changes (AGENTS.md's checklist) and regenerates the command reference with `JIDR_UPDATE_DOCS=1` where it adds commands. The numbers are the suggested order.

Dependencies: 1 and 6 stand alone; 3, 4 and 8 need 2; 5 needs 3 and 4; 7 needs 1, 5 and 6; 9 needs 5 and 7; 10 comes last.

### 1. `feat(widgets): emulator input and UI dump through the daemon`

- **What:** `input.tap {device, x, y}`, `input.swipe {device, x1, y1, x2, y2, duration_ms?}`, `input.text {device, text}` (gRPC `streamInputEvent` in the daemon), `ui.dump {device}` → `{xml}` (`uiautomator dump` through `jidr-adb`), and `media.screenshot` gains `inline` (`{png}` as base64, no file written). MCP's `crates/jidr-mcp/src/device.rs` uses them for emulators (the phone and simulator paths already go through the daemon), and drops its gRPC client and its use of `physical.connect_info`'s `adb_path` where `physical.*` commands cover it. MCP's simulator screenshot uses an inline result too (`simulator.screenshot` gains `inline`), removing its `std::fs::read`.
- **Crates:** `jidr-widgets` (`src/devtools.rs`, `src/media/`), `jidr-daemon` (simulator provider, `inline`), `jidr-mcp`, `apps/jidr`: `jidr input tap|swipe|text <device>` and `jidr ui <device>` for emulators, matching `jidr phone tap` and `jidr sim tap` (the CLI has no emulator tap today).
- **Protocol row:** `input.tap`, `input.swipe`, `input.text`, `ui.dump` added; `media.screenshot` and `simulator.screenshot` gain `inline` and, with it, return `png` instead of writing `path`. No existing field changed meaning.
- **Docs:** `docs/mcp.md` (tools now go through the daemon), `docs/cli.md` (the new `input` and `ui` commands), `skills/jidr` and `skills/jidr-app-testing` if they mention direct gRPC.
- **Tests:** `TestDaemon` with the fake backend for params and errors (`not_found` for a stopped device); MCP unit tests against `TestDaemon` instead of a gRPC stub; the existing widgets emulator tests gain tap, text and `ui.dump` cases.

### 2. `feat(daemon): jidr daemon dial, remote connections and server mode`

- **What:** the `dial` subcommand (§2); the connection-scoped `dial` line, which marks a connection remote and records `ssh_client`; on remote connections `hello` compares `protocol` instead of `version` (mismatch: `daemon_stale` with `details.remote: true`); `hello`'s result gains `host: {id, name, os, arch, version}`; `jidr daemon --server` sets no idle timeout; audit log lines for remote connections (client name, SSH source) and for each destructive command they run. On macOS, `dial` uses `launchctl kickstart gui/<uid>/ly.jidr.daemon` when the agent is installed.
- **Crates:** `jidr-core` (`HelloResult.host`, the `dial` params type), `jidr-daemon` (`server.rs`: the pre-`hello` line, the per-connection remote flag, `hello`; `lib.rs`: the server flag), `apps/jidr` (`cli.rs`: `DaemonCmd::Dial`, `--server`).
- **Protocol row:** "Transport" gains the SSH bridge paragraph; new connection-scoped `dial`, allowed before `hello`, at most once; `hello` on a remote connection matches `protocol`, not `version`; `hello` result gains optional `host`; `daemon_stale` gains `details.remote`. The "Lifetime (D4)" paragraph mentions `--server`.
- **Docs:** `docs/control-protocol.md` (Transport, Handshake, connection-scoped methods), `docs/cli.md` (`jidr daemon dial`, `--server`).
- **Tests:** a test spawns `dial` against a `TestDaemon` socket and checks that the connection is marked remote, that a second `dial` line is refused, that a release mismatch with an equal protocol passes remotely and fails locally, and that `host.id` is stable across restarts.

### 3. `feat(daemon): transfers folder and path confinement`

- **What:** `<data>/transfers/`; `transfer.upload`, `write`, `finish`, `read`, `list`, `delete` as in decision 12; hourly expiry of uploads older than 24 hours; the path declarations on `CommandSpec` (§2) for every command with a path param; confinement in dispatch for remote connections; output defaults into the folder on remote connections; settings `remote_paths: "confined" | "trusted"` (default `confined`), `transfers_max_mb` (default 8192) and a per-connection cap on open uploads (4).
- **Crates:** `jidr-core` (`CommandSpec` path declarations, `Settings`), `jidr-daemon` (new `transfers.rs`, dispatch check, every core command's declarations), `jidr-widgets`, `jidr-root` (their declarations).
- **Protocol row:** `transfer.*` added; `commands.list` entries gain optional `paths: {<param>: "in" | "out"}`; on remote connections with `remote_paths: confined`, a path outside the transfers folder is `usage` with `details: {param, reason: "outside_transfers"}`, and omitted output paths default into it; `settings` gains `remote_paths` and `transfers_max_mb`. Local connections are unchanged.
- **Docs:** `docs/control-protocol.md` (a "Transfers" section), `docs/cli.md` (`jidr settings`).
- **Tests:** a chunked upload with a hash check, resume after a dropped connection, dedup by hash, `..` and symlink escapes refused, expiry, the size cap, an output default on a remote connection, the declaration lint, and a local connection still taking any path.

### 4. `feat(client): hosts and the SSH transport`

- **What:** `hosts.json` (`{name, url: "ssh://user@host[:port]", added_at}`) in Jidr's data directory, read and written by `jidr-client`; `Client::connect_host(name)` running `ssh … jidr daemon dial` (§2); typed `ssh` errors; the remote version rule on the client side (`commands.list` check helper `require_command`); the `host/device` resolver (decision 6); reconnect with backoff (§2). The `ControlPath` length fallback.
- **Crates:** `jidr-client` (new `hosts.rs`, `ssh.rs`, `resolve.rs`).
- **Protocol row:** none (client only).
- **Tests:** a fake `ssh` script in `crates/jidr-client/tests/fixtures/` that drops `ssh`'s options and runs `jidr daemon dial` against a `TestDaemon` home; `hosts.json` round trips; name resolution (`mini/Pixel` with and without `mini` in the file); `ssh` failures mapped to typed errors (the fake exits 255 with OpenSSH's messages); a reconnect after the fake is killed.

### 5. `feat(cli): remote hosts in the CLI`

- **What:** `jidr remote add <name> ssh://user@host` (runs `test`: ssh, `dial`, the server's version, devices and budget), `remote ls`, `remote rm`, `remote test`; global `--host` and `JIDR_HOST`; `host/device` names on every device argument; `jidr device ls --all-hosts`; transparent upload of `in` paths and download of `out` paths through a shared helper in `jidr-client` (`Client::run_with_files`), used for `install`, `push`, `pull`, `flash`, `record`, `screenshot`, `logs`, `cache import`, `root` module and certificate installs, `audio inject`, `gps route`, `phone install/push/pull/screenshot/record` and the `sim` equivalents. `jidr phone shell` with no command, and `jidr sync`, answer `usage` on a remote host ("not available on remote hosts yet").
- **Crates:** `jidr-client` (the files helper), `apps/jidr` (`cli.rs`, `main.rs`, `phone.rs`, `sim.rs`, `output.rs` for the host column), and the interactive shell's completion (`shell/complete.rs`) for host names.
- **Protocol row:** none.
- **Docs:** `docs/cli.md` (a "Remote hosts" section, `--host`, `JIDR_HOST`, `remote`), `skills/jidr` (remote basics), `cargo xtask skills-check` passing.
- **Tests:** CLI integration tests through the fake `ssh` against a `TestDaemon` with the fake backend: `remote add/ls/rm/test`, `--host` and `JIDR_HOST`, `mini/Pixel` naming, an install that uploads and cleans up, a pull that downloads, `--all-hosts` with one host down (listed as unreachable, exit 0).

### 6. `feat(daemon): re-bind leases after a reconnect`

- **What:** `pool.renew {lease}` from another connection re-binds a connection-tied lease in grace to the caller (`busy` when its connection is still open); `simulator.renew {lease, ttl_s?}` with the same rules; `Leases::rebind` in `leases.rs` shared by both.
- **Crates:** `jidr-daemon` (`leases.rs`, `pool.rs`, `simulator.rs`).
- **Protocol row:** `pool.renew` re-binds a lease in its grace period to the calling connection; `simulator.renew` added. Results unchanged.
- **Docs:** `docs/control-protocol.md`, `docs/mcp.md` (leases survive reconnects), `skills/jidr-agent-devices`.
- **Tests:** unit tests on `Leases` (re-bind in grace, `busy` while held, expiry after re-bind); `TestDaemon` tests across two connections.

### 7. `feat(mcp): jidr mcp --host`

- **What:** `jidr mcp --host <name>` (and `JIDR_HOST`) serves one remote host; device tools resolve through the remote connection; screenshots and UI dumps come inline (PR 1); APK and `.app` installs upload first (PR 5's helper); after a reconnect MCP renews every lease it holds (PR 6). D5 is unchanged.
- **Crates:** `jidr-mcp`, `apps/jidr` (the flag).
- **Protocol row:** none.
- **Docs:** `docs/mcp.md` ("Remote hosts": the Claude config with `--host`, the restricted SSH key), `skills/jidr-agent-devices`.
- **Tests:** MCP over the fake `ssh` against a `TestDaemon`: `command_list`, `screenshot`, `tap`, a lease that survives a killed `ssh`.

### 8. `feat(cli): jidr server install, uninstall and status`

- **What:** Linux: `~/.config/systemd/user/jidr.service` running `jidr daemon --server`, `systemctl --user enable --now`, `loginctl enable-linger`; checks the `kvm` group. macOS: `~/Library/LaunchAgents/ly.jidr.daemon.plist` (`RunAtLoad`, `KeepAlive`), `launchctl bootstrap gui/<uid>`; warns when FileVault is on or automatic login is off. `uninstall` reverses it. `status`: daemon, server mode, KVM or Xcode, SDK, images, budget, remote connections, transfers folder use. Never asks for root.
- **Crates:** `apps/jidr` (new `server.rs`); unit files and plists rendered from templates in the binary.
- **Protocol row:** none (`daemon.status` gains `server: bool` if `status` needs it: an additive row).
- **Docs:** `docs/cli.md`; a new `docs/remote.md` page started here (server setup for Linux and macOS, the restricted key, Tailscale rather than open ports, FileVault and automatic login, what is untested until the EC2 Mac check).
- **Tests:** template rendering (golden strings in the test file, not regenerated goldens); `status` against a `TestDaemon`; install and uninstall against a temporary home with `systemctl` and `launchctl` replaced by fake programs on `PATH`.

### 9. `test(ci): remote emulator test on Linux KVM`

- **What:** one `*_emulator` test that starts a server `TestDaemon` home, reaches it through the fake `ssh`, and runs install, `input.tap`, an inline screenshot and a pull through `--host`. Added to an existing shard's filter.
- **Crates:** `apps/jidr/tests/` (new `remote_emulator.rs`), `.github/workflows/ci.yml` (shard filter).
- **Tests:** itself.

### 10. `docs: remote hosts guide`

- **What:** finish `docs/remote.md` (laptop setup, `jidr remote add`, CLI and MCP examples, limits: no app, no interactive shells, no synced folders, no adb forwarding yet), link it from `README.md` and `docs/cli.md`, update #136's text with what shipped. Site pages wait for the app (phase 2).
- **Tests:** `cargo xtask skills-check` in CI.

### What phase 1 leaves out

The desktop app (phase 2); `stream.open`; H.264; `jidr remote adb` and interactive shells; synced folders on remote hosts; the TLS listener and pairing; multi-host MCP and `host: "any"` placement; Windows clients; per-user daemons on shared servers; openh264.

## 5. Later phases (follow-ups)

| Phase | Scope | Gate |
|---|---|---|
| 2. Desktop app | Settings › Hosts; a sidebar section per host with connection state and budget; `stream.open {kind: "screen", codec: "jpeg"}` for the remote emulator player and the phone and simulator previews (screens produced in the daemon); input over the stream; drops upload first; translated strings (D47). Feature issue drafted in §6 (#140). Planned in [`remote-app-plan.md`](remote-app-plan.md). | 0b (against the plan's part 1) |
| 3. Better streams and the dev loop | VideoToolbox H.264 on Mac servers and an adaptive frame rate; `stream.open {kind: "pipe"}` for `jidr remote adb <host/device>` and interactive shells; synced folders through a client-side watcher. Planned in [`remote-streams-plan.md`](remote-streams-plan.md). | demand (pipes and synced folders started 2026-12-07; H.264 after phase 2) |
| 4. Native TLS listener | `jidr server listen`, one-time pairing codes, pinned certificates, `jidr server clients` and revocation. | demand for a path without SSH |
| 5. Agents across hosts | Multi-host MCP (`host/device` in every tool, `command_run {host}`), `host: "any"` placement by `host.budget`. | phase 1 in use |

## 6. Follow-up issue draft (phase 2)

> Not posted. Posted with `gh issue create --label "upcoming feature"` once this plan is approved.

**Title:** Remote hosts in the desktop app

**Body:**

Phase 2 of remote hosts (#136, D53, plan in `docs/research/remote-devices-plan.md`). Phase 1 gives the CLI and MCP access to devices on a Linux server or a Mac over SSH; this brings them into Jidr.app.

- **Settings › Hosts:** add (`user@host`), test, remove; the same `hosts.json` as the CLI.
- **Sidebar:** a section per host, local first, with its connection state and RAM budget ("Mac mini · connected · 3 of 12 GB"), and the host's emulators, phones and simulators.
- **Remote player:** the emulator screen as a JPEG stream encoded on the server (`stream.open {kind: "screen"}`), input sent back on the same stream. The local player keeps its direct gRPC path.
- **Previews:** phone and simulator previews come from the server daemon's screenshot loops over the same stream.
- **Drops:** dropping an APK, a zipped `.app`, a flashable zip or a media file on a remote screen uploads it first.
- Every string through `@tr` / `tr!` (D47).

Needs the spike's gate 0b (JPEG fps and bandwidth, screens produced in the daemon).

## 7. Risks

- **Nested virtualization on AWS** may be slower than a real server and could hide or invent timing problems; the spike reports it as such and `.metal` is the fallback.
- **Head-of-line blocking** on one SSH connection when a screen stream and a large upload share it (phase 2): each stream is its own SSH channel, but they share one TCP connection. QUIC stays the fallback named in the research.
- **Mac servers** depend on automatic login and FileVault being off; that's a real security trade-off for the user, and the docs say so plainly.
- **`ssh` differences** (OpenSSH versions, Windows' OpenSSH later): the fake `ssh` covers the protocol, not every real `ssh`; `jidr remote test` is the user's check.
